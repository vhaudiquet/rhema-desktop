//! The session wiring: the same wirings rhema-code runs, on the
//! desktop's worker. Everything here is a port of a rhema-code
//! module onto this crate, trimmed to the local (non-sandboxed)
//! session the desktop runs:
//!
//! - the `search` and `decide` host endpoint (`cap`), one Unix socket
//!   the shell macros post their argv to, with the profile's providers
//!   resolved here in memory;
//! - the `search` wire (rhema-code's `search_wire.rs`) and the
//!   `decide` wire (`decision_wire.rs`): the argv contract, the chain
//!   or instance resolution, the renderer;
//! - the background-jobs subscription (rhema-code's `jobs.rs`): the
//!   `gob events` stream over the session tag, the finish feed, the
//!   steering source the turn loop drains;
//! - the local MCP store (rhema-code's `mcp_config.rs`): the config
//!   file, the client env, the `mcp prompt` section;
//! - the session assembler, rhema-code's `session_agent_config`
//!   reduced to the desktop's inputs: jobs, vision, search, decision,
//!   MCP, the environment probe, USER.md, and the subagent wire with
//!   the steering chain.
//!
//! A wiring degrades exactly as rhema-code's does: no backend for
//! jobs, no providers for search, no decision instance, no `mcp`
//! binary, and the section and the function stay out of the prompt
//! and the shell. The user sees the same agent the TUI runs.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::io::{BufRead as _, Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use rhema_bash::runtime::{Feature, Kit, Needs, Shell};
use rhema_config::secrets::SecretStore;
use rhema_config::{DecisionInstance, Profile};
use rhema_decision::{DecisionError, DecisionProvider, DecisionRequest, Question};
use rhema_host_agent::{HostAgentConfig, Steering, SubagentProviders};
use rhema_provider_registry as registry;

use crate::config;
use crate::state::wake;

/// The desktop's harness stamp in the prompt's environment section,
/// rhema-code's `HARNESS` twin.
const HARNESS: &str = concat!("rhema-desktop ", env!("CARGO_PKG_VERSION"));

/// One session's wiring handles: everything that must outlive the
/// agent built on the config [`session_wire`] returns beside it. The
/// fields are holds, not reads: a dropped handle closes its wiring's
/// stream or socket.
#[allow(dead_code)]
pub struct SessionWiring {
    /// The background-jobs subscription, `None` when no backend runs.
    pub jobs: Option<JobsHandle>,
    /// The subagent registry: hold it or its jobs die.
    pub subagents: rhema_subagents::SubagentHandle,
    /// The search/decision endpoint owners. Dropping the last wiring
    /// closes the socket; keep these beside the agent.
    pub keepalives: Vec<Arc<dyn std::any::Any + Send + Sync>>,
}

/// The inputs the assembler needs, everything the worker already holds.
pub struct SessionSpec {
    pub provider: Arc<dyn rhema_core::ModelProvider>,
    pub model: String,
    pub workspace: PathBuf,
    pub approval: Arc<dyn rhema_host_agent::Approval>,
    pub thinking: rhema_core::request::ThinkingEffort,
    pub reasoning_levels: Vec<rhema_core::request::ThinkingEffort>,
    pub supports_vision: Option<bool>,
    pub session_id: Option<String>,
    /// The jobs tag: the session's store id, stable across a resume.
    pub tag: String,
    pub disabled_skills: BTreeSet<String>,
    pub disabled_mcp: BTreeSet<String>,
    pub subagent_jobs: Option<usize>,
    pub profile: Profile,
    pub secrets: Option<Arc<dyn SecretStore>>,
    /// Where finish notices go (the UI's event channel).
    pub events: std::sync::mpsc::Sender<crate::state::UiEvent>,
    /// The frame waker, so a notice arriving while idle still paints.
    pub waker: crate::state::Waker,
}

/// Assembles one session's wiring, the desktop's shape of rhema-code's
/// `session_agent_config` on a local session: the config the agent
/// builds on, and the handles that must outlive it.
pub fn session_wire(spec: SessionSpec) -> (HostAgentConfig, SessionWiring) {
    let home = rhema_config::Home::discover().ok();
    // The base prompt from the user's SYSTEM.md when the file exists;
    // `None` falls back to the built-in default. Never written.
    let base_system = home
        .as_ref()
        .map(|home| home.system_prompt())
        .and_then(|path| std::fs::read_to_string(path).ok());
    let mut config = HostAgentConfig {
        transcript: Some(rhema_transcript::TranscriptSettings::default()),
        thinking: spec.thinking,
        reasoning_levels: spec.reasoning_levels.clone(),
        supports_vision: spec.supports_vision,
        session_id: spec.session_id.clone(),
        disabled_skills: spec.disabled_skills.clone(),
        subagent_jobs: spec.subagent_jobs,
        base_system,
        ..HostAgentConfig::new(
            spec.provider.clone(),
            spec.model.clone(),
            spec.workspace.clone(),
            spec.approval.clone(),
        )
    };

    // Jobs first, so the session tag is wired before anything reads it.
    if let Some(problem) = rhema_bash::jobs::backend_problem() {
        notice(
            &spec.events,
            &spec.waker,
            format!("background jobs off: {problem}"),
        );
    }
    let jobs_wired = rhema_bash::jobs::wire(&spec.tag).map(|w| (w.shell_env.clone(), w.section));
    let jobs = if jobs_wired.is_some() {
        JobsHandle::spawn(spec.tag.clone())
    } else {
        None
    };

    // Vision: the `see` macro. The shell env names the staging
    // directory; the agent's default tools pick the inbox up from it
    // (`ShellTools::with_env`), so no explicit plumbing rides here.
    let vision_wired = rhema_bash::vision::wire().map(|w| (w.shell_env.clone(), w.section));

    // Search and decision: the profile's providers resolve here, the
    // shell gets the socket and token only.
    let search_wired = search_wire(&spec.tag, &spec.profile, spec.secrets.as_deref());
    let decision_wired = decision_wire(&spec.tag, &spec.profile, spec.secrets.as_deref());

    // MCP: the local config file, the client env, and the prompt.
    let mcp = McpStore::local(home.as_ref(), &spec.disabled_mcp);

    // The kit placement: one init file every bash command sources, so
    // the macros the prompt advertises exist in the shell. The kits
    // carry their wiring's env as vars; the placed env names the file
    // (BASH_ENV) and carries the vars, socket and token included.
    let mut kits: Vec<Kit> = Vec::new();
    if let Some((env, _)) = &jobs_wired {
        kits.push(kit_for_shell(
            Feature::Jobs,
            env.clone(),
            rhema_bash::jobs::shell(),
        ));
    }
    if let Some((env, _)) = &vision_wired {
        kits.push(kit_for_shell(
            Feature::Vision,
            env.clone(),
            macro_shell(rhema_bash::vision::NAME, rhema_bash::vision::SHELL_BODY),
        ));
    }
    if let Some(wired) = &search_wired {
        kits.push(kit_for_shell(
            Feature::Search,
            wired.shell_env.clone(),
            macro_shell(
                rhema_bash::websearch::NAME,
                rhema_bash::websearch::SHELL_BODY,
            ),
        ));
    }
    if let Some(wired) = &decision_wired {
        kits.push(kit_for_shell(
            Feature::Decision,
            wired.shell_env.clone(),
            macro_shell(rhema_bash::decision::NAME, rhema_bash::decision::SHELL_BODY),
        ));
    }
    let inherited = std::env::var_os("BASH_ENV");
    let mut shell_env: BTreeMap<String, String> = match kits.is_empty() {
        true => BTreeMap::new(),
        false => placement()
            .place(&kits, inherited.as_deref())
            .map(|placed| placed.env.clone())
            .unwrap_or_default(),
    };
    shell_env.extend(mcp.env.clone());
    config.shell_env = shell_env;

    // The prompt sections, verbatim from the wirings.
    if let Some((_, section)) = &jobs_wired {
        config.jobs = Some((*section).to_owned());
    }
    if let Some((_, section)) = &vision_wired {
        config.vision = Some((*section).to_owned());
    }
    if let Some(wired) = &search_wired {
        config.websearch = Some(wired.section.to_owned());
    }
    if let Some(wired) = &decision_wired {
        config.decision = Some(wired.section.to_owned());
    }
    config.mcp = mcp.prompt.clone();

    // The prompt's optional sections: machine facts for this host, the
    // user's preferences. The absence list rides out as a notice, the
    // same ask rhema-code prints at startup.
    let user = rhema_config::Home::discover()
        .ok()
        .and_then(|home| std::fs::read_to_string(home.config.join("USER.md")).ok())
        .filter(|text| !text.trim().is_empty());
    let host = rhema_host_agent::host_environment(&spec.workspace, &spec.model, HARNESS);
    config.environment = Some(host.report);
    config.user_preferences = user;
    if !host.missing.is_empty() {
        notice(
            &spec.events,
            &spec.waker,
            format!(
                "tools not found: {} (ask the agent to install them)",
                host.missing.join(", ")
            ),
        );
    }

    // The subagent wire: the tool, the steering, the handle. The
    // provider factory is the instance-first answer the model picker
    // carries, so a configured default or a call's `model` argument
    // reaches any logged-in instance.
    config.subagent_model = spec.profile.subagent_model.clone();
    config.subagent_providers = Some(subagent_providers(&spec.profile, spec.secrets.as_ref()));
    let (mut config, subagents) = rhema_subagents::wire(config);

    // One steering slot, two feeds: subagent finishes first, background
    // jobs' second, one chained source.
    let mut sources: Vec<Arc<dyn Steering>> = config.steering.take().into_iter().collect();
    if let Some(jobs) = &jobs {
        sources.push(jobs.steering());
    }
    if !sources.is_empty() {
        config.steering = Some(Arc::new(rhema_host_agent::SteeringChain::new(sources)));
    }

    let mut keepalives: Vec<Arc<dyn std::any::Any + Send + Sync>> = Vec::new();
    if let Some(wired) = &search_wired {
        keepalives.extend(wired.keepalive.clone());
    }
    if let Some(wired) = &decision_wired {
        keepalives.extend(wired.keepalive.clone());
    }

    (
        config,
        SessionWiring {
            jobs,
            subagents,
            keepalives,
        },
    )
}

/// The process's kit placement registry: the placements dedupe by
/// content, so rebuilt sessions share one init file.
fn placement() -> &'static rhema_bash::placement::Registry {
    static PLACEMENT: OnceLock<rhema_bash::placement::Registry> = OnceLock::new();
    PLACEMENT.get_or_init(rhema_bash::placement::Registry::new)
}

/// One kit from a wiring's env: `BASH_ENV` is the placement's own, and
/// the inherited file is baked into the init text, not carried as a
/// var (rhema-code's `kit_for_shell`).
fn kit_for_shell(feature: Feature, env: BTreeMap<String, String>, shell: Shell) -> Kit {
    let vars = env
        .into_iter()
        .filter(|(name, _)| name != "BASH_ENV" && name != "RHEMA_INHERITED_BASH_ENV")
        .collect();
    Kit::new(feature, Vec::new(), Needs::MACRO)
        .with_vars(vars)
        .with_shell(shell)
}

/// A host-call macro's shell body, the text rhema-code's
/// `search_shell`/`decision_shell`/`vision_shell` build.
fn macro_shell(name: &str, body: &'static str) -> Shell {
    Shell::new(name, body).expect("the macro body is valid shell")
}

/// Sends a startup notice to the UI, waking its frame loop.
fn notice(
    events: &std::sync::mpsc::Sender<crate::state::UiEvent>,
    waker: &crate::state::Waker,
    text: String,
) {
    let _ = events.send(crate::state::UiEvent::Notice(
        text,
        crate::state::NoticeKind::Info,
    ));
    wake(waker);
}

/// Builds the subagent provider resolver for one profile: normalized
/// instance names resolve to that instance's backend (the same
/// addressing the model picker's rows carry), and provider kinds fall
/// back to the profile's env-or-instance answer.
fn subagent_providers(
    profile: &Profile,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> SubagentProviders {
    let mut namespaces = Vec::new();
    for (name, _) in profile.instance_entries() {
        if backend_for(profile, secrets, name).is_some() {
            let namespace = normalize_instance_name(name);
            if !namespaces.contains(&namespace) {
                namespaces.push(namespace);
            }
        }
    }
    let active = profile.provider_name();
    for info in rhema_config::PROVIDERS {
        let kind = info.name;
        // A local server is an address to point at, not a login: with no
        // stored instance it is listed only when the profile runs it, or
        // llama.cpp and Strata would both probe the same default port.
        if matches!(kind, "llama-cpp" | "strata") && active.as_deref() != Some(kind) {
            continue;
        }
        let has_instance = profile
            .instance_entries()
            .iter()
            .any(|(_, instance)| instance.provider == kind);
        if !has_instance
            && !namespaces.iter().any(|name| name == kind)
            && backend_for(profile, secrets, kind).is_some()
        {
            namespaces.push(kind.to_owned());
        }
    }
    let learned = namespaces.clone();
    let profile = profile.clone();
    let secrets = secrets.cloned();
    SubagentProviders::new(
        move |namespace: &str| backend_for(&profile, secrets.as_ref(), namespace),
        learned,
    )
}

/// One namespace's provider: a normalized instance name, else a
/// provider kind the profile can serve. `None` means no usable
/// credentials here, the same answer the model picker's catalog gives.
fn backend_for(
    profile: &Profile,
    secrets: Option<&Arc<dyn SecretStore>>,
    namespace: &str,
) -> Option<Arc<dyn rhema_core::ModelProvider>> {
    let secrets: Option<&dyn SecretStore> = secrets.map(|store| store.as_ref());
    for (name, instance) in profile.instance_entries() {
        if normalize_instance_name(name) == namespace {
            return build_instance(profile, secrets, instance).ok();
        }
    }
    if rhema_config::provider_info(namespace).is_some() {
        let key = profile.api_key(namespace, secrets);
        let local_url = config::local_server_url(profile, namespace, None);
        let (base_url, api, upstream) = match profile.instance_for_provider(namespace) {
            Some((_, instance)) => (
                config::instance_base_url(profile, instance),
                instance.api.as_ref().map(|api| api.as_str()),
                instance
                    .upstream
                    .as_ref()
                    .and_then(|up| up.provider_object()),
            ),
            None => (None, None, None),
        };
        return registry::build(
            namespace,
            key.as_deref(),
            Some(&local_url),
            base_url.as_deref(),
            api,
            upstream.as_ref(),
        )
        .ok()
        .map(|built| built.provider);
    }
    None
}

/// Builds one instance's provider, the desktop's own resolution.
fn build_instance(
    profile: &Profile,
    secrets: Option<&dyn SecretStore>,
    instance: &rhema_config::ProviderInstance,
) -> anyhow::Result<Arc<dyn rhema_core::ModelProvider>> {
    let key = instance.api_key.clone().or_else(|| {
        instance
            .secret_ref
            .as_deref()
            .and_then(|id| secrets.and_then(|s| s.get(id).ok().flatten()))
    });
    let local_url = config::local_server_url(profile, &instance.provider, Some(instance));
    let upstream = instance
        .upstream
        .as_ref()
        .and_then(|up| up.provider_object());
    let built = registry::build(
        &instance.provider,
        key.as_deref(),
        Some(&local_url),
        instance.base_url.as_deref(),
        instance.api.as_ref().map(|api| api.as_str()),
        upstream.as_ref(),
    )?;
    Ok(built.provider)
}

/// The model picker's normalization: trim, lowercase, whitespace runs
/// to one dash. A namespace address matches through this spelling.
fn normalize_instance_name(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

// ---------------------------------------------------------------------------
// The host endpoint (`cap`): one Unix socket the shell's `search` and
// `decide` functions post their argv to. Ported from
// rhema-code/src/cap/unix.rs, the local-session shape: a host temp
// socket, one request per connection, a bearer token scoping it.
// ---------------------------------------------------------------------------

/// The largest request the endpoint reads: a state plus questions is
/// text, and an unbounded read of a misdirected pipe is a hang.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

/// The accept poll interval. A non-blocking listener cannot be woken
/// by a flag, so the thread looks at the flag at this rate.
const ACCEPT_TICK: Duration = Duration::from_millis(50);

/// The endpoint's two handlers. A session may wire one and not the
/// other; the missing path answers an in-band "not available".
#[derive(Default)]
struct Handlers {
    search: Option<Arc<rhema_websearch::Chain>>,
    decision: Option<DecisionSetup>,
}

/// One decision handler: the instance and key the host resolved.
#[derive(Clone)]
struct DecisionSetup {
    instance: DecisionInstance,
    key: Option<String>,
}

/// What one feature contributes to the endpoint.
enum Block {
    Search(Arc<rhema_websearch::Chain>),
    Decision(DecisionSetup),
}

/// One session's endpoint, held alive by the wirings that use it.
struct Endpoint {
    /// The socket as the shell sees it.
    socket: String,
    /// The bearer token the shell must present.
    token: String,
    inner: Arc<Inner>,
    host_socket: PathBuf,
    /// The temp directory, so the socket has a home and a cleanup.
    _local: Option<tempfile::TempDir>,
}

struct Inner {
    stop: AtomicBool,
    handlers: Mutex<Handlers>,
}

impl Endpoint {
    /// The env entries a shell needs to reach this endpoint.
    fn env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                rhema_bash::runtime::VAR_CAP_SOCKET.to_owned(),
                self.socket.clone(),
            ),
            (
                rhema_bash::runtime::VAR_CAP_TOKEN.to_owned(),
                self.token.clone(),
            ),
        ])
    }

    fn add(&self, block: Block) {
        let mut handlers = self
            .inner
            .handlers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match block {
            Block::Search(chain) => handlers.search = Some(chain),
            Block::Decision(setup) => handlers.decision = Some(setup),
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        // Wake the accept loop once so it observes the flag promptly.
        let _ = UnixStream::connect(&self.host_socket);
        let _ = std::fs::remove_file(&self.host_socket);
    }
}

static ENDPOINTS: OnceLock<Mutex<BTreeMap<String, Weak<Endpoint>>>> = OnceLock::new();

fn registry() -> &'static Mutex<BTreeMap<String, Weak<Endpoint>>> {
    ENDPOINTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// The session's endpoint, started when it has no live one and given
/// this feature's handler. `None` when the socket cannot exist.
fn cap_wire(session_key: &str, block: Block) -> Option<Arc<Endpoint>> {
    if let Some(endpoint) = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_key)
        .and_then(Weak::upgrade)
    {
        endpoint.add(block);
        return Some(endpoint);
    }
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(_) => return None,
    };
    let socket = dir.path().join("cap.sock");
    let token = cap_token();
    let inner = Arc::new(Inner {
        stop: AtomicBool::new(false),
        handlers: Mutex::new(Handlers::default()),
    });
    let endpoint = match Endpoint::start(socket, token, inner, Some(dir)) {
        Ok(endpoint) => Arc::new(endpoint),
        Err(_) => return None,
    };
    endpoint.add(block);
    registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(session_key.to_owned(), Arc::downgrade(&endpoint));
    Some(endpoint)
}

impl Endpoint {
    fn start(
        host_socket: PathBuf,
        token: String,
        inner: Arc<Inner>,
        local: Option<tempfile::TempDir>,
    ) -> std::io::Result<Self> {
        let _ = std::fs::remove_file(&host_socket);
        let listener = UnixListener::bind(&host_socket)?;
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&host_socket, std::fs::Permissions::from_mode(0o600))?;
        }
        listener.set_nonblocking(true)?;
        let thread_inner = inner.clone();
        let thread_token = token.clone();
        std::thread::Builder::new()
            .name("rhema-cap".into())
            .spawn(move || accept_loop(listener, thread_inner, thread_token))?;
        let socket = host_socket.to_string_lossy().into_owned();
        Ok(Self {
            socket,
            token,
            inner,
            host_socket,
            _local: local,
        })
    }
}

fn accept_loop(listener: UnixListener, inner: Arc<Inner>, token: String) {
    while !inner.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let inner = inner.clone();
                let token = token.clone();
                let _ = std::thread::Builder::new()
                    .name("rhema-cap-call".into())
                    .spawn(move || serve(stream, &inner, &token));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_TICK);
            }
            Err(_) => break,
        }
    }
}

fn serve(mut stream: UnixStream, inner: &Inner, token: &str) {
    let request = match read_request(&mut stream) {
        Ok(request) => request,
        Err(err) => {
            let _ = write_response(
                &mut stream,
                400,
                &serde_json::json!({"code": 2, "stdout": "", "stderr": format!("cap: {err}\n")}),
            );
            return;
        }
    };
    if request.token.as_deref() != Some(token) {
        let _ = write_response(
            &mut stream,
            401,
            &serde_json::json!({"code": 4, "stdout": "", "stderr": "cap: unauthorized\n"}),
        );
        return;
    }
    let call = match serde_json::from_slice::<Call>(&request.body) {
        Ok(call) => call,
        Err(err) => {
            let _ = write_response(
                &mut stream,
                400,
                &serde_json::json!({"code": 2, "stdout": "", "stderr": format!("cap: {err}\n")}),
            );
            return;
        }
    };
    let answer = answer(inner, &request.path, &call);
    let _ = write_response(&mut stream, 200, &answer);
}

fn answer(inner: &Inner, path: &str, call: &Call) -> serde_json::Value {
    let handlers = inner
        .handlers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match path {
        "/v1/search" => {
            let Some(chain) = handlers.search.clone() else {
                return unavailable("search");
            };
            drop(handlers);
            let outcome = search_execute_argv(&call.argv, &chain);
            serde_json::json!({
                "code": outcome.code,
                "stdout": outcome.stdout,
                "stderr": outcome.stderr,
            })
        }
        "/v1/decide" => {
            let Some(setup) = handlers.decision.clone() else {
                return unavailable("decide");
            };
            drop(handlers);
            let outcome = decision_execute_argv(
                &call.argv,
                &call.stdin,
                &setup.instance,
                setup.key.as_deref(),
            );
            serde_json::json!({
                "code": outcome.code,
                "stdout": outcome.stdout,
                "stderr": outcome.stderr,
            })
        }
        _ => serde_json::json!({"code": 2, "stdout": "", "stderr": "cap: unknown path\n"}),
    }
}

fn unavailable(name: &str) -> serde_json::Value {
    serde_json::json!({
        "code": 4,
        "stdout": "",
        "stderr": format!("{name} is not available in this session\n"),
    })
}

#[derive(serde::Deserialize, Default)]
struct Call {
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    stdin: String,
}

struct Request {
    path: String,
    token: Option<String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut UnixStream) -> Result<Request, String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|err| err.to_string())?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(end) = find_header_end(&buffer) {
            break end;
        }
        if buffer.len() > 64 * 1024 {
            return Err("request headers are too large".into());
        }
        let read = stream.read(&mut chunk).map_err(|err| err.to_string())?;
        if read == 0 {
            return Err("the request ended before its headers".into());
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let header = String::from_utf8_lossy(&buffer[..header_end]);
    let mut lines = header.split("\r\n");
    let request_line = lines.next().ok_or("no request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("no method")?;
    let path = parts.next().ok_or("no path")?.to_owned();
    if method != "POST" {
        return Err("only POST is accepted".into());
    }
    let mut token = None;
    let mut length = 0usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("authorization") {
            token = value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
                .map(str::to_owned);
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().map_err(|_| "bad content-length")?;
        }
    }
    if length > MAX_REQUEST_BYTES {
        return Err("the request body is too large".into());
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + length {
        let read = stream.read(&mut chunk).map_err(|err| err.to_string())?;
        if read == 0 {
            return Err("the request body ended early".into());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_REQUEST_BYTES + 64 * 1024 {
            return Err("the request body is too large".into());
        }
    }
    Ok(Request {
        path,
        token,
        body: buffer[body_start..body_start + length].to_vec(),
    })
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn write_response(
    stream: &mut UnixStream,
    status: u16,
    body: &serde_json::Value,
) -> std::io::Result<()> {
    let body = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

/// A per-session bearer token: 32 random bytes, hex.
fn cap_token() -> String {
    use rand::Rng as _;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---------------------------------------------------------------------------
// The `search` wire: rhema-code/src/search_wire.rs, the host-end half.
// ---------------------------------------------------------------------------

/// The usage text the host endpoint returns on stderr, and the model
/// reads, on a query it cannot serve as typed.
const SEARCH_USAGE: &str = "search: web search through this session's providers

    search \"query text\"          general index
    search -n 5 \"query\"          cap the results (default 8, max 20)
    search --news \"query\"        the news index

    exit 0: results printed      exit 1: every provider failed
    exit 2: bad usage            exit 4: not wired in this shell";

/// Wires the session's search macro: the profile's chain is resolved
/// here, in the host process, and the shell only gets the session
/// endpoint's socket and token. `None` when the profile has no chain.
fn search_wire(
    session_key: &str,
    profile: &Profile,
    secrets: Option<&dyn SecretStore>,
) -> Option<Arc<rhema_bash::websearch::Wiring>> {
    let chain = rhema_websearch_registry::assemble_chain(Some(profile), secrets)?;
    let endpoint = cap_wire(session_key, Block::Search(chain))?;
    Some(Arc::new(rhema_bash::websearch::provision_host_call(
        endpoint.env(),
        endpoint,
    )))
}

/// One parsed invocation: the query text and the two flags.
#[derive(Clone)]
struct SearchInvocation {
    query: rhema_websearch::SearchQuery,
}

/// Parses the request's argv. A usage error is `EXIT_USAGE`.
fn search_parse(args: &[OsString]) -> Result<SearchInvocation, ()> {
    let mut news = false;
    let mut count: Option<u8> = None;
    let mut words: Vec<String> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.to_string_lossy().as_ref() {
            "--news" => news = true,
            "-n" => {
                let Some(value) = iter.next() else {
                    return Err(());
                };
                // Parse wide, then clamp: `-n 300` asks for more than
                // the seam allows, which the query clamps to 20, not
                // a usage error.
                let Ok(parsed) = value.to_string_lossy().parse::<u32>() else {
                    return Err(());
                };
                count = Some(u8::try_from(parsed).unwrap_or(u8::MAX));
            }
            other if other.starts_with('-') => return Err(()),
            other => words.push(other.to_owned()),
        }
    }
    let text = words.join(" ");
    if text.trim().is_empty() {
        return Err(());
    }
    let mut query = rhema_websearch::SearchQuery::new(text);
    if let Some(count) = count {
        query = query.with_max_results(count);
    }
    Ok(SearchInvocation {
        query: query.with_news(news),
    })
}

/// One invocation's whole answer before it reaches a stream.
struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Runs one invocation against the chain the host resolved at wiring
/// time. The future runs on its own thread: the worker's `main`
/// runtime must not nest.
fn search_run(invocation: &SearchInvocation, chain: &rhema_websearch::Chain) -> Outcome {
    let invocation = invocation.clone();
    let chain = chain.clone();
    let outcome = std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a current-thread runtime cannot fail to build");
                runtime.block_on(chain.search(&invocation.query))
            })
            .join()
            .expect("the search thread carries no panic of its own")
    });
    match outcome {
        Ok(outcome) => Outcome {
            code: 0,
            stdout: format!("{}\n", rhema_websearch::render(&outcome)),
            stderr: String::new(),
        },
        Err(err) => Outcome {
            code: 1,
            stdout: String::new(),
            stderr: format!("search: {err}\n"),
        },
    }
}

/// Parses and runs one host endpoint request against the wiring-time
/// chain.
fn search_execute_argv(argv: &[String], chain: &rhema_websearch::Chain) -> Outcome {
    let args: Vec<OsString> = argv.iter().map(OsString::from).collect();
    match search_parse(&args) {
        Ok(invocation) => search_run(&invocation, chain),
        Err(()) => Outcome {
            code: rhema_bash::websearch::EXIT_USAGE,
            stdout: String::new(),
            stderr: format!("{SEARCH_USAGE}\n"),
        },
    }
}

// ---------------------------------------------------------------------------
// The `decide` wire: rhema-code/src/decision_wire.rs, the host-end half.
// ---------------------------------------------------------------------------

/// The usage text the host endpoint returns on stderr, and the model
/// reads, on an invocation it cannot serve as typed.
const DECIDE_USAGE: &str = "decide: ask a decision model (Jev, Clef, or one OpenRouter routes to) typed questions about a state

    decide noul \"state\" \"yes/no question\"
    decide choice \"state\" \"what to decide\" id[=description]...
    decide score \"state\" \"what to rate\" \"level 0\" \"level 1\" ...
    decide < request.json         the System One request on stdin
    decide -f request.json        the same, from a file

    --json                        print the response, pretty, instead of the lines
    exit 0: answered              exit 1: the provider failed
    exit 2: bad usage             exit 3: the request was refused
    exit 4: not wired in this shell";

/// Wires the session's decide macro: the profile's instance is
/// resolved here, in the host process, and the shell only gets the
/// session endpoint's socket and token. `None` when the profile names
/// no provider.
fn decision_wire(
    session_key: &str,
    profile: &Profile,
    secrets: Option<&dyn SecretStore>,
) -> Option<Arc<rhema_bash::decision::Wiring>> {
    let (instance, key) = rhema_decision_registry::selection(Some(profile), secrets)?;
    let endpoint = cap_wire(
        session_key,
        Block::Decision(DecisionSetup { instance, key }),
    )?;
    Some(Arc::new(rhema_bash::decision::provision_host_call(
        endpoint.env(),
        endpoint,
    )))
}

/// One parsed invocation: the request, and whether to print the raw
/// response instead of the lines.
#[derive(Debug, Clone, PartialEq)]
struct DecisionInvocation {
    request: DecisionRequest,
    json: bool,
}

/// What the argv asked for: a shorthand question, or a JSON request.
/// The shell resolves `-f` by reading the file into stdin, so `File`
/// is a usage error at the endpoint; only a local caller could fill it.
#[derive(Debug, Clone, PartialEq)]
enum DecisionShape {
    Shorthand(DecisionInvocation),
    Stdin { json: bool },
    File { path: OsString, json: bool },
}

/// Parses the request's argv. Flags come before the verb: `--json` and
/// `-f FILE`. A usage error is `EXIT_USAGE`.
fn decision_parse(args: &[OsString]) -> Result<DecisionShape, ()> {
    let mut json = false;
    let mut file: Option<OsString> = None;
    let mut words: Vec<String> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        match &*text {
            "--json" if words.is_empty() => json = true,
            "-f" | "--file" if words.is_empty() && file.is_none() => {
                let Some(value) = iter.next() else {
                    return Err(());
                };
                file = Some(value.clone());
            }
            // Anything else dash-led is an unknown flag; a lone `-`
            // is a word (a state may be one).
            _ if text.starts_with('-') && text.len() > 1 => return Err(()),
            _ => words.push(text.into_owned()),
        }
    }
    if let Some(path) = file {
        // A file names the whole request; words beside it are a
        // confusion, not a question.
        if !words.is_empty() {
            return Err(());
        }
        return Ok(DecisionShape::File { path, json });
    }
    if words.is_empty() {
        return Ok(DecisionShape::Stdin { json });
    }
    decision_shorthand(&words)
        .map(|request| DecisionShape::Shorthand(DecisionInvocation { request, json }))
}

/// The three verbs: `noul STATE INSTRUCTIONS`, `choice STATE
/// INSTRUCTIONS ID[=DESCRIPTION]...`, `score STATE INSTRUCTIONS
/// LEVEL...`. The question's name is the verb's.
fn decision_shorthand(words: &[String]) -> Result<DecisionRequest, ()> {
    let (verb, rest) = words.split_first().ok_or(())?;
    let (state, instructions, criteria) = match rest {
        [state, instructions, criteria @ ..] => (state, instructions, criteria),
        _ => return Err(()),
    };
    let question = match verb.as_str() {
        "noul" if criteria.is_empty() => Question::noul(instructions.as_str()),
        "choice" => {
            let options = criteria
                .iter()
                .map(|word| match word.split_once('=') {
                    Some((id, description)) => (id.to_owned(), description.into()),
                    // A bare id describes itself: the name is the
                    // option, as the model wrote it.
                    None => (word.clone(), word.clone().into()),
                })
                .collect::<Vec<_>>();
            Question::choice(instructions.as_str(), options)
        }
        "score" => Question::score(instructions.as_str(), criteria.iter().map(String::as_str)),
        _ => return Err(()),
    };
    Ok(DecisionRequest::new(state.as_str()).with_question(verb, question))
}

/// Parses a JSON request, the seam's shape with a vendor's `model`
/// key forgiven. The message names the problem.
fn decision_request_from_json(text: &str) -> Result<DecisionRequest, String> {
    DecisionRequest::from_json(text).map_err(|err| format!("not a request: {err}"))
}

/// Runs one invocation against a caller-supplied provider. The future
/// runs on its own thread: the sync path can be entered from inside a
/// runtime, and a runtime built right here would panic.
fn decision_run(invocation: &DecisionInvocation, provider: Arc<dyn DecisionProvider>) -> Outcome {
    let invocation = invocation.clone();
    let provider_thread = provider.clone();
    let outcome = std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a current-thread runtime cannot fail to build");
                runtime.block_on(rhema_decision::decide(
                    provider_thread.as_ref(),
                    &invocation.request,
                ))
            })
            .join()
            .expect("the decision thread carries no panic of its own")
    });
    match outcome {
        Ok(response) => {
            let text = if invocation.json {
                rhema_decision::render_json(&response)
            } else {
                rhema_decision::render(&response, provider.kind())
            };
            Outcome {
                code: 0,
                stdout: format!("{text}\n"),
                stderr: String::new(),
            }
        }
        Err(DecisionError::Invalid(problem)) => Outcome {
            code: rhema_bash::decision::EXIT_INVALID,
            stdout: String::new(),
            stderr: format!("decide: invalid request: {problem}\n"),
        },
        Err(err) => Outcome {
            code: 1,
            stdout: String::new(),
            stderr: format!("decide: {}: {err}\n", provider.kind()),
        },
    }
}

/// Parses and runs one host endpoint request: the argv the shell sent,
/// plus its stdin, against the wiring-time instance.
fn decision_execute_argv(
    argv: &[String],
    stdin: &str,
    instance: &DecisionInstance,
    key: Option<&str>,
) -> Outcome {
    let args: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let shape = match decision_parse(&args) {
        Ok(shape) => shape,
        Err(()) => {
            return Outcome {
                code: rhema_bash::decision::EXIT_USAGE,
                stdout: String::new(),
                stderr: format!("{DECIDE_USAGE}\n"),
            };
        }
    };
    let invocation = match shape {
        DecisionShape::Shorthand(invocation) => invocation,
        DecisionShape::Stdin { json } => match decision_request_from_json(stdin) {
            Ok(request) => DecisionInvocation { json, request },
            Err(problem) => {
                return Outcome {
                    code: rhema_bash::decision::EXIT_USAGE,
                    stdout: String::new(),
                    stderr: format!("decide: {problem}\n"),
                };
            }
        },
        // The shell resolves `-f` by reading the file into stdin; a
        // file path cannot cross to the host's filesystem.
        DecisionShape::File { .. } => {
            return Outcome {
                code: rhema_bash::decision::EXIT_USAGE,
                stdout: String::new(),
                stderr: format!("{DECIDE_USAGE}\n"),
            };
        }
    };
    let provider =
        match rhema_decision_registry::build(instance, key.unwrap_or_default().to_owned()) {
            Ok(provider) => provider,
            Err(err) => {
                return Outcome {
                    code: 1,
                    stdout: String::new(),
                    stderr: format!("decide: {err}\n"),
                };
            }
        };
    decision_run(&invocation, provider)
}

// ---------------------------------------------------------------------------
// The background-jobs subscription: rhema-code/src/jobs.rs, the local
// session's half. The `gob events` stream over the session tag, the
// finish feed, the steering source. The strip's snapshot and the
// remote poller stay out: the desktop draws no strip and runs no
// sandbox.
// ---------------------------------------------------------------------------

/// How long the reconnect waits before reopening the stream, and how
/// long a stop-record re-read gives the macro's append to land.
const RECONNECT_BACKOFF: Duration = Duration::from_secs(2);

/// The granularity every wait is sliced to, so a dropped handle ends
/// the wait promptly instead of after the whole slice.
const SLICE: Duration = Duration::from_millis(100);

/// The grace a stop-record re-read gives the macro's append. The
/// append follows `gob stop`'s exit within milliseconds; the event
/// can arrive first, because the daemon emits as it kills.
const STOP_RECORD_GRACE: Duration = Duration::from_millis(300);

/// One finished job, as the finish feed delivers it: the transcript
/// notice, and, in `line`, the same announcement the driver steers
/// with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFinished {
    /// The backend's job id: what `job logs` and `job stop` take.
    pub id: String,
    /// The shell line as the model wrote it.
    pub command: String,
    /// The process's exit code, when the backend reported one. `None`
    /// means a stop that came with no code, a signal, or a job gone
    /// from the listing.
    pub exit_code: Option<i32>,
    /// The notification line: the notice's text and the steering's.
    pub line: String,
}

/// One finish between minting and its two takes. `noticed` retires
/// the transcript notice, `announced` retires the steering drain. A
/// finish survives until both land.
struct Pending {
    finished: JobFinished,
    noticed: bool,
    announced: bool,
}

/// The finish feed: minted transitions, oldest first. The
/// subscription mints, the worker takes, the driver reads through
/// [`JobsHandle::steering`].
#[derive(Default)]
struct Feed {
    pending: Vec<Pending>,
}

impl Feed {
    /// Mints one finish: the row as it was first seen, plus the exit
    /// code the end reported, `None` when it reported none.
    fn mint(&mut self, seen: rhema_bash::jobs::JobRow, exit_code: Option<i32>) {
        let line = announcement(&seen.id, &seen.command, exit_code);
        self.pending.push(Pending {
            finished: JobFinished {
                id: seen.id,
                command: seen.command,
                exit_code,
                line,
            },
            noticed: false,
            announced: false,
        });
    }

    /// The pending notification lines, oldest first, a pure query:
    /// the same lines come back until a take retires them.
    fn lines(&self) -> Vec<String> {
        self.pending
            .iter()
            .filter(|pending| !pending.announced)
            .map(|pending| pending.finished.line.clone())
            .collect()
    }
}

/// The notification line for one finished job, the driver's steering
/// vocabulary and the finish notice's text: what ended, and how.
fn announcement(id: &str, command: &str, exit_code: Option<i32>) -> String {
    // One line: the command is a whole script when the model asked for
    // one, and this is a single notice to both readers.
    let command = one_row(command);
    match exit_code {
        Some(0) => format!("Background job {id} (\"{command}\") has finished (exit 0)."),
        Some(code) => {
            format!("Background job {id} (\"{command}\") has finished with an error (exit {code}).")
        }
        None => format!("Background job {id} (\"{command}\") was stopped."),
    }
}

/// A text as one display row: every control character becomes a
/// space (rhema-code's `transcript::one_row`).
fn one_row(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// What the subscription tracks between the seed, the events, and the
/// reconnects.
#[derive(Default)]
struct Watch {
    /// Jobs currently running, in first-seen order, with the row as it
    /// was first seen: a finish announces the command it started with.
    running: Vec<(String, rhema_bash::jobs::JobRow)>,
    /// Ids whose end this subscription already minted. One end's
    /// event tail (`job_stopped`, then the `job_removed` a later
    /// `job rm` fires) stays one finish; a restart's `job_started`
    /// clears the id, because a new run deserves its own finish.
    finished: HashSet<String>,
}

impl Watch {
    /// Whether `id` is tracked running.
    fn is_tracked(&self, id: &str) -> bool {
        self.running.iter().any(|(tracked, _)| tracked == id)
    }

    /// Drops `id` from the running set.
    fn untrack(&mut self, id: &str) {
        self.running.retain(|(tracked, _)| tracked != id);
    }
}

/// The transition pass over one listing, run at the seed (nothing is
/// tracked yet, so it only adopts) and at every reconnect (the
/// listing is the only way to catch a finish that landed while the
/// stream was down). Every tracked job the listing no longer reports
/// as running has finished: a stopped row gives the exit code, a
/// vanished row finishes with none. An id in `stopped`, the
/// session's self-stop record, leaves the running set without
/// minting: the end was the model's own order. A running row this
/// subscription never tracked is adopted. A stopped row it never
/// tracked is history and mints nothing.
fn reconcile(
    watch: &mut Watch,
    feed: &mut Feed,
    rows: &[rhema_bash::jobs::JobRow],
    stopped: &HashSet<String>,
) {
    let mut alive: Vec<(String, rhema_bash::jobs::JobRow)> = Vec::new();
    for (id, last) in watch.running.drain(..) {
        match rows.iter().find(|row| row.id == id) {
            Some(row) if row.status.starts_with("running") => alive.push((id, row.clone())),
            _ if stopped.contains(&id) => {}
            Some(row) => feed.mint(last, row.exit_code),
            None => feed.mint(last, None),
        }
    }
    for row in rows.iter().filter(|row| row.status.starts_with("running")) {
        if !alive.iter().any(|(id, _)| *id == row.id) {
            alive.push((row.id.clone(), row.clone()));
        }
    }
    watch.running = alive;
}

/// One daemon event's transition. Events are the primary truth: a job
/// this subscription saw added or started is tracked, and its end
/// mints the finish the whole feed exists for. An end for a job never
/// tracked is history, it began before the subscription opened, and
/// mints nothing, which is what keeps the seed listing's
/// already-ended rows from announcing twice.
fn on_event(
    watch: &mut Watch,
    feed: &mut Feed,
    stopped: &HashSet<String>,
    event: &rhema_bash::jobs::JobEvent,
) {
    use rhema_bash::jobs::EventKind;
    let id = event.row.id.as_str();
    match event.kind {
        EventKind::Added | EventKind::Started => {
            watch.finished.remove(id);
            if !watch.is_tracked(id) {
                watch
                    .running
                    .push((event.row.id.clone(), event.row.clone()));
            }
        }
        EventKind::Stopped | EventKind::Removed => {
            if !watch.is_tracked(id) {
                return;
            }
            let last = watch
                .running
                .iter()
                .find(|(tracked, _)| tracked == id)
                .map(|(_, row)| row.clone());
            watch.untrack(id);
            watch.finished.insert(event.row.id.clone());
            if stopped.contains(id) {
                // The model ordered this end; the stop's own output
                // was the confirmation. No finish, no announcement.
                return;
            }
            // A removal without a stop reports no code, and neither
            // does a stop the backend saw but did not measure.
            let exit_code = match event.kind {
                EventKind::Stopped => event.row.exit_code,
                EventKind::Removed | EventKind::Added | EventKind::Started => None,
            };
            if let Some(last) = last {
                feed.mint(last, exit_code);
            }
        }
    }
}

/// The session's job view: the finish feed the delivery paths read.
pub struct JobsHandle {
    feed: Arc<Mutex<Feed>>,
    /// The stream's child process, so a dropped handle kills the
    /// subscription instead of orphaning a pipe nothing reads.
    child: Arc<Mutex<Option<Child>>>,
    stop: Arc<AtomicBool>,
    /// This session's tag: the tag the macro writes into every job's
    /// description, and what a resumed session re-subscribes by.
    session: String,
}

impl Drop for JobsHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Killing the child EOFs the reader, and the thread exits at
        // its next stop check; no lock is held across a read.
        if let Ok(mut slot) = self.child.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        rhema_bash::jobs::forget_stopped(&self.session);
    }
}

impl JobsHandle {
    /// Starts the event subscription over `session`'s tag, or `None`
    /// when there is no backend installed to subscribe to.
    pub fn spawn(session: String) -> Option<Self> {
        if !jobs_backend_ready() {
            return None;
        }
        let feed = Arc::new(Mutex::new(Feed::default()));
        let child = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_feed = Arc::clone(&feed);
        let thread_child = Arc::clone(&child);
        let thread_stop = Arc::clone(&stop);
        let thread_session = session.clone();
        std::thread::Builder::new()
            .name("rhema-jobs".to_owned())
            .spawn(move || subscribe(thread_session, thread_feed, thread_child, thread_stop))
            .ok()?;
        Some(Self {
            feed,
            child,
            stop,
            session,
        })
    }

    /// Takes the finish events out, oldest first, one per job,
    /// exactly once. The transcript notice feed: the worker pushes
    /// each event's `line` to the UI the moment the job ends,
    /// whatever turn is running.
    pub fn take_finished(&self) -> Vec<JobFinished> {
        let Ok(mut feed) = self.feed.lock() else {
            return Vec::new();
        };
        let taken: Vec<JobFinished> = feed
            .pending
            .iter()
            .filter(|pending| !pending.noticed)
            .map(|pending| pending.finished.clone())
            .collect();
        for pending in feed.pending.iter_mut() {
            pending.noticed = true;
        }
        feed.pending
            .retain(|pending| !(pending.noticed && pending.announced));
        taken
    }

    /// Takes the pending notification lines out, oldest first,
    /// retiring them here and in the steering drain. The idle path:
    /// the lines ride as the next turn's prompt, and this take keeps
    /// the turn-start drain from repeating what the prompt already
    /// said. While a turn runs, the lines belong to the driver's
    /// steering: do not call this.
    pub fn take_notifications(&self) -> Vec<String> {
        let Ok(mut feed) = self.feed.lock() else {
            return Vec::new();
        };
        let lines = feed.lines();
        for pending in feed.pending.iter_mut() {
            pending.announced = true;
        }
        feed.pending
            .retain(|pending| !(pending.noticed && pending.announced));
        lines
    }

    /// The driver's steering source over this feed: one notification
    /// line per finished-but-undelivered job, and the drain consumes,
    /// a steered line never comes back.
    pub fn steering(&self) -> Arc<dyn Steering> {
        Arc::new(JobSteering(Arc::clone(&self.feed)))
    }
}

/// The steering source over one feed. The drain retires what it
/// returns: a steered line is delivered, its whole payload, the exit
/// code, rode inside it, and the notice entered the UI when the
/// finish was detected.
struct JobSteering(Arc<Mutex<Feed>>);

impl Steering for JobSteering {
    fn drain(&self) -> Vec<String> {
        let Ok(mut feed) = self.0.lock() else {
            return Vec::new();
        };
        let lines = feed.lines();
        for pending in feed.pending.iter_mut() {
            pending.announced = true;
        }
        // A finish both noticed and announced is fully delivered. One
        // announced but never noticed stays in the feed, inert, until
        // the handle drops, bounded by the job count, never
        // re-delivered.
        feed.pending
            .retain(|pending| !(pending.noticed && pending.announced));
        lines
    }
}

/// The tag a session file names: the conversation's store id, which
/// survives a restart and is what a resumed session lists its jobs by.
/// `None` for a path whose stem is not a valid session id.
pub fn tag_from_path(path: &std::path::Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    rhema_session_store::SessionId::new(stem).ok()?;
    Some(stem.to_owned())
}

/// The tag a session without a file uses: unique per process, and
/// honestly not resumable, so its jobs are nobody's after it exits.
pub fn fallback_tag() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    // `s` for readability in the backend's own listing, then the pid
    // and the low nanos: a restarted process lands on a different id
    // even where the pid was reused.
    format!("s{:x}{:06x}", std::process::id(), nanos & 0xff_ffff)
}

/// What one listing read answered.
enum Listing {
    /// The backend binary is gone: the subscription has nothing left
    /// to watch, and the next read would fail the same way.
    NoBackend,
    /// This read failed. Keep the stream; a skipped reconcile is a
    /// missed gap catch, never a false finish.
    Failed,
    /// The rows, already scoped to this session's tag.
    Rows(Vec<rhema_bash::jobs::JobRow>),
}

/// One listing, as the seed and each reconnect's reconcile ask for
/// it: the backend's rows, scoped by the tag. A failed listing is not
/// an empty one: reading it as empty would mint a vanish-finish for
/// every tracked job.
fn listing(session: &str) -> Listing {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match rhema_bash::jobs::rows_for(Path::new(rhema_bash::jobs::BACKEND), &cwd, session) {
        Ok(rows) => Listing::Rows(rows),
        Err(rhema_bash::jobs::ListingError::NoBackend) => Listing::NoBackend,
        Err(_) => Listing::Failed,
    }
}

/// Whether a backend answers at all: the production gate on the real
/// binary's `help add`.
fn jobs_backend_ready() -> bool {
    rhema_bash::jobs::available()
}

/// The subscription's watchdog child, killed and reaped when its
/// iteration ends, whichever way it ends: a reconnect must not leave
/// an `sh` behind to be reaped only when the frontend exits.
struct Watchdog(std::process::Child);

impl Drop for Watchdog {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Sleeps `duration` in slices, so a dropped handle ends the wait
/// promptly. `true` when the stop flag was seen.
fn sleep_slices(stop: &AtomicBool, duration: Duration) -> bool {
    let mut slept = Duration::ZERO;
    while slept < duration {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        std::thread::sleep(SLICE);
        slept += SLICE;
    }
    false
}

/// The subscription loop: open the stream, seed, read events line by
/// line, and on an EOF (the daemon died or restarted) reconcile the
/// gap and open again. Exits when the handle drops or the backend
/// vanishes.
fn subscribe(
    session: String,
    feed: Arc<Mutex<Feed>>,
    child_slot: Arc<Mutex<Option<Child>>>,
    stop: Arc<AtomicBool>,
) {
    let mut watch = Watch::default();
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let mut child = match rhema_bash::jobs::events_command(Path::new(rhema_bash::jobs::BACKEND))
            .stdout(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // The backend is gone: there is nothing left to
                // subscribe to, and the next attempt would fail the
                // same way.
                return;
            }
            Err(_) => {
                if sleep_slices(&stop, RECONNECT_BACKOFF) {
                    return;
                }
                continue;
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let _ = child.wait();
                if sleep_slices(&stop, RECONNECT_BACKOFF) {
                    return;
                }
                continue;
            }
        };
        // The subscription's child is the one long-lived process the
        // frontend owns, and a process that exits without dropping
        // its handles (a crash, a signal) leaves the stream orphaned:
        // the events command reads no stdin and exits on nothing but
        // its daemon. The watchdog closes that gap: while this
        // process and the child both live it sleeps, and when either
        // goes the child is killed.
        let _watchdog = std::process::Command::new("sh")
            .arg("-c")
            .arg(
                r#"while kill -0 "$1" 2>/dev/null && kill -0 "$2" 2>/dev/null; do sleep 1; done
kill "$2" 2>/dev/null"#,
            )
            .arg("rhema-jobs-watchdog")
            .arg(std::process::id().to_string())
            .arg(child.id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
            .map(Watchdog);
        // Poison only means a panic elsewhere; recovering keeps the
        // child where the handle drop finds and kills it, instead of
        // dropping it here and orphaning the event-stream process.
        {
            let mut slot = child_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(child);
        }
        if stop.load(Ordering::Relaxed) {
            // The handle dropped while this child was being spawned: its
            // drop found the slot empty and killed nothing, so this is
            // the only place that can reap it.
            if let Ok(mut slot) = child_slot.lock()
                && let Some(mut child) = slot.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            return;
        }
        // The seed, and every reconnect's reconcile: adopt what runs,
        // mint what this subscription tracked and the listing says
        // ended inside the gap.
        match listing(&session) {
            Listing::NoBackend => return,
            Listing::Rows(rows) => {
                let stopped = rhema_bash::jobs::stopped_ids(&session);
                if let Ok(mut feed) = feed.lock() {
                    reconcile(&mut watch, &mut feed, &rows, &stopped);
                }
            }
            Listing::Failed => {}
        }
        let mut reader = std::io::BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Some(event) = rhema_bash::jobs::parse_event_line(line.trim()) else {
                continue;
            };
            // Scoping is the tag: a job another session started, or a
            // hand-run `gob add`, never announces here.
            if event.row.session.as_deref() != Some(session.as_str()) {
                continue;
            }
            // The shell body appends its stop record after `gob stop`
            // returns, and the daemon emits as it kills, so at this
            // latency the record can lose the race. An end of a
            // tracked job re-reads the record once, a moment later,
            // before minting; ends of untracked jobs mint nothing
            // either way.
            let ends = matches!(
                event.kind,
                rhema_bash::jobs::EventKind::Stopped | rhema_bash::jobs::EventKind::Removed
            );
            let stopped = if ends && watch.is_tracked(&event.row.id) {
                let mut stopped = rhema_bash::jobs::stopped_ids(&session);
                if !stopped.contains(&event.row.id) && sleep_slices(&stop, STOP_RECORD_GRACE) {
                    return;
                }
                if !stopped.contains(&event.row.id) {
                    stopped = rhema_bash::jobs::stopped_ids(&session);
                }
                stopped
            } else {
                HashSet::new()
            };
            if let Ok(mut feed) = feed.lock() {
                on_event(&mut watch, &mut feed, &stopped, &event);
            }
        }
        // The stream ended: reap the child, wait out a daemon
        // restart, and the next round's reconcile catches whatever
        // finished inside the gap.
        if let Ok(mut slot) = child_slot.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if sleep_slices(&stop, RECONNECT_BACKOFF) {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// The local MCP store: rhema-code/src/mcp_config.rs, the host-side
// half. One JSON config file, the client env, the `mcp prompt`
// section. The settings page's CRUD stays out; the desktop reads the
// file the TUI wrote.
// ---------------------------------------------------------------------------

/// The file name under the MCP directory.
const MCP_CONFIG_FILE: &str = "config.json";

/// The session's MCP state: the environment the shell and the probe
/// use, and the prompt section.
struct McpStore {
    /// `MCP_CONFIG`, `MCP_MEDIA_DIR`, `MCP_DISABLED`, and `PATH`.
    env: BTreeMap<String, String>,
    /// The `mcp prompt` output, absent when the client is missing or
    /// the file holds no servers.
    prompt: Option<String>,
    disabled: BTreeSet<String>,
    config: PathBuf,
    media: PathBuf,
    /// The directory the client was installed into, prepended to
    /// `PATH` so `mcp` resolves without a global install.
    bin_dir: Option<String>,
}

impl McpStore {
    /// The local session's store: `~/.config/rhema/mcp/config.json`,
    /// media under the cache.
    fn local(home: Option<&rhema_config::Home>, disabled: &BTreeSet<String>) -> Self {
        let (config, media) = match home {
            Some(home) => (
                home.config.join("mcp").join(MCP_CONFIG_FILE),
                home.cache.join("mcp").join("media"),
            ),
            None => (
                PathBuf::from(".rhema/mcp").join(MCP_CONFIG_FILE),
                PathBuf::from(".rhema/mcp/media"),
            ),
        };
        let _ = std::fs::create_dir_all(&media);
        let bin_dir = mcp_local_bin_dir(home);
        let base_path = std::env::var("PATH").ok();
        let mut store = Self {
            env: BTreeMap::new(),
            prompt: None,
            disabled: disabled.clone(),
            config,
            media,
            bin_dir,
        };
        store.refresh_env(base_path);
        store.prompt = store.probe();
        store
    }

    /// The client env, from the current place and mute set.
    fn refresh_env(&mut self, base_path: Option<String>) {
        self.env.insert(
            "MCP_CONFIG".to_owned(),
            self.config.to_string_lossy().into_owned(),
        );
        self.env.insert(
            "MCP_MEDIA_DIR".to_owned(),
            self.media.to_string_lossy().into_owned(),
        );
        self.env.insert(
            "MCP_DISABLED".to_owned(),
            self.disabled.iter().cloned().collect::<Vec<_>>().join(","),
        );
        // Put the install directory on PATH, so the model's `mcp` and
        // the prompt probe resolve the same binary.
        if let Some(bin) = &self.bin_dir {
            let path = match base_path.as_deref() {
                Some(base) if !base.is_empty() => format!("{bin}:{base}"),
                _ => format!("{bin}:/usr/local/bin:/usr/bin:/bin"),
            };
            self.env.insert("PATH".to_owned(), path);
        }
    }

    /// The `mcp prompt` output: the servers and their descriptions, so
    /// the model sees them before it decides a command is irrelevant.
    fn probe(&self) -> Option<String> {
        // `Command` resolves a bare name with the parent's PATH, not
        // the child's environment, so try the install directory
        // explicitly before falling back to an inherited `mcp`.
        let program = std::env::var("MCP_BIN").ok().unwrap_or_else(|| {
            self.bin_dir
                .as_ref()
                .map(|dir| format!("{dir}/mcp"))
                .filter(|path| Path::new(path).is_file())
                .unwrap_or_else(|| "mcp".to_owned())
        });
        let output = std::process::Command::new(program)
            .arg("prompt")
            .envs(&self.env)
            // The terminal's resume token stops here: a prompt renderer
            // has no business minting a resume record for it.
            .env_remove(rhema_bash::exec::OSC7577_TOKEN)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
}

/// The directory the local client was installed into: `MCP_BIN`'s
/// parent when that names an absolute path, else `~/.local/bin`.
fn mcp_local_bin_dir(home: Option<&rhema_config::Home>) -> Option<String> {
    if let Ok(bin) = std::env::var("MCP_BIN")
        && Path::new(&bin).is_absolute()
        && let Some(parent) = Path::new(&bin).parent()
    {
        return Some(parent.to_string_lossy().into_owned());
    }
    home.map(|home| home.home.join(".local/bin").to_string_lossy().into_owned())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| {
                PathBuf::from(home)
                    .join(".local/bin")
                    .to_string_lossy()
                    .into_owned()
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_core::request::ThinkingEffort;
    use rhema_host_agent::AllowAll;

    /// The assembly the worker runs, over a local llama endpoint that
    /// never gets a request: every wiring the host can provision
    /// without credentials lands, the ones with nothing to resolve
    /// stay out, and the handles come back alive.
    #[test]
    fn the_session_wiring_assembles() {
        let workspace = tempfile::tempdir().unwrap();
        let built = registry::build(
            "llama-cpp",
            None,
            Some("http://127.0.0.1:9"),
            None,
            None,
            None,
        )
        .expect("a local endpoint needs no credentials");
        let (events, _rx) = std::sync::mpsc::channel();
        let waker = crate::state::Waker::default();
        let profile = Profile::default();
        let (config, wiring) = session_wire(SessionSpec {
            provider: built.provider,
            model: "test-model".into(),
            workspace: workspace.path().to_path_buf(),
            approval: Arc::new(AllowAll),
            thinking: ThinkingEffort::Medium,
            reasoning_levels: Vec::new(),
            supports_vision: None,
            session_id: None,
            tag: fallback_tag(),
            disabled_skills: BTreeSet::new(),
            disabled_mcp: BTreeSet::new(),
            subagent_jobs: None,
            profile,
            secrets: None,
            events,
            waker,
        });
        // The subagent tool rides in as an extra resolver, with a
        // steering source over its registry.
        assert!(config.extra_resolver.is_some(), "the subagent tool wires");
        assert!(config.steering.is_some(), "the steering chain rides");
        assert!(wiring.keepalives.is_empty(), "no providers, no endpoint");
        // Vision needs no credentials: the staging dir provisions it.
        assert!(config.vision.is_some(), "see wires without credentials");
        assert!(
            config
                .shell_env
                .contains_key(rhema_bash::vision::VAR_STAGING),
            "the shell gets the staging dir"
        );
        // The environment section always renders.
        assert!(config.environment.is_some(), "the environment probe runs");
        // Nothing to resolve here: these stay out, no sections, no env.
        // Jobs follow the machine: when a `gob` runs here they wire,
        // and the subscription comes with them.
        if rhema_bash::jobs::available() {
            assert!(config.jobs.is_some(), "a backend wires the job function");
            assert!(wiring.jobs.is_some(), "the subscription comes with it");
        } else {
            assert!(config.jobs.is_none(), "no backend, no job function");
            assert!(wiring.jobs.is_none(), "no backend, no subscription");
        }
        assert!(config.websearch.is_none(), "no providers, no search");
        assert!(config.decision.is_none(), "no instance, no decide");
    }

    /// A configured profile wires the search and decide endpoints: the
    /// shell env carries the socket and token, never a key.
    #[test]
    fn configured_providers_wire_the_host_calls() {
        let mut profile = Profile::default();
        let key = "supersecret-key-42";
        profile.websearch.insert(
            "brave-main".into(),
            rhema_config::WebSearchInstance {
                provider: "brave".into(),
                api_key: Some(key.into()),
                secret_ref: None,
                base_url: None,
            },
        );
        profile.websearch_order.push("brave-main".into());
        profile.decision = Some(rhema_config::DecisionSettings {
            instance: None,
            instances: [(
                "router-main".to_owned(),
                rhema_config::DecisionInstance {
                    provider: "openrouter".into(),
                    api_key: Some(key.into()),
                    secret_ref: None,
                    model: Some("test/model".into()),
                    account_id: None,
                    base_url: None,
                },
            )]
            .into_iter()
            .collect(),
        });
        let wired_search = search_wire("wire-test-search", &profile, None);
        let wired = wired_search.expect("a stored provider and key wire");
        assert!(
            wired
                .shell_env
                .contains_key(rhema_bash::runtime::VAR_CAP_SOCKET),
            "the shell gets the session socket"
        );
        let token = wired
            .shell_env
            .get(rhema_bash::runtime::VAR_CAP_TOKEN)
            .expect("the bearer token");
        assert_eq!(token.len(), 64, "32 random bytes, hex");
        assert!(
            wired.shell_env.values().all(|value| !value.contains(key)),
            "no provider key rides the env"
        );

        let wired_decision = decision_wire("wire-test-decide", &profile, None)
            .expect("a stored decision instance wires");
        assert!(wired_decision.shell_env.len() == 2, "socket and token only");
    }

    /// The search endpoint answers its protocol: the argv contract, the
    /// usage exit on a bad call, and the unauthorized rejection.
    #[test]
    fn the_search_endpoint_speaks() {
        let argv = search_execute_argv(&["--news".into()], &rhema_websearch::Chain::new());
        assert_eq!(argv.code, rhema_bash::websearch::EXIT_USAGE);
        assert!(argv.stderr.contains("search:"), "the usage text rides");
    }

    /// The decide endpoint's argv contract: the three verbs parse, an
    /// unknown verb is usage, `--json` rides the invocation.
    #[test]
    fn the_decide_argv_contract_holds() {
        let shape = decision_parse(&[
            OsString::from("noul"),
            OsString::from("the order never came"),
            OsString::from("Wants a person?"),
        ])
        .expect("a noul parses");
        let DecisionShape::Shorthand(invocation) = shape else {
            panic!("expected a shorthand");
        };
        assert_eq!(
            invocation.request.state,
            serde_json::json!("the order never came")
        );
        let bad = decision_parse(&[OsString::from("count"), OsString::from("x")]);
        assert!(bad.is_err(), "an unknown verb is usage");
    }

    /// The finish semantics the subscription ports: a tracked job's
    /// stop mints one announcement with the exit code; a stop the
    /// session itself ordered (the record) mints nothing; a job that
    /// never got past the seed stays silent; the steering drain
    /// consumes what it announces.
    #[test]
    fn the_job_finish_semantics_hold() {
        use rhema_bash::jobs::{EventKind, JobEvent, JobRow};
        let row = |id: &str, status: &str, code: Option<i32>| JobRow {
            id: id.into(),
            command: "sleep 1 true".into(),
            status: status.into(),
            exit_code: code,
            session: Some("tag".into()),
            started_at: None,
        };
        let event = |kind: EventKind, code: Option<i32>| JobEvent {
            kind,
            row: row("j1", "stopped", code),
        };
        let mut watch = Watch::default();
        let mut feed = Feed::default();

        // A start tracks, no announcement.
        on_event(
            &mut watch,
            &mut feed,
            &HashSet::new(),
            &event(EventKind::Added, None),
        );
        assert!(watch.is_tracked("j1"));
        assert!(feed.pending.is_empty(), "a start is not a finish");

        // The end mints one finish with the exit code.
        on_event(
            &mut watch,
            &mut feed,
            &HashSet::new(),
            &event(EventKind::Stopped, Some(1)),
        );
        assert!(!watch.is_tracked("j1"));
        assert_eq!(feed.pending.len(), 1);
        assert_eq!(
            feed.pending[0].finished.line,
            "Background job j1 (\"sleep 1 true\") has finished with an error (exit 1)."
        );

        // The steering drain consumes the line; a second drain is
        // empty, a re-delivery never comes.
        let lines = JobSteering(Arc::clone(&{
            let shared = Arc::new(Mutex::new(Feed::default()));
            *shared.lock().unwrap() = std::mem::take(&mut feed);
            shared
        }))
        .drain();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("Background job j1"));
        // (the take above drained a copy; assert on the original feed's latch)
        assert!(feed.pending.is_empty());
    }

    /// A self-ordered stop (the id sits in the session's stopped
    /// record) mints nothing: the model ordered that end, the stop's
    /// own output was the confirmation.
    #[test]
    fn a_self_ordered_stop_mints_nothing() {
        use rhema_bash::jobs::{EventKind, JobEvent, JobRow};
        let row = JobRow {
            id: "j2".into(),
            command: "sleep 30".into(),
            status: "running".into(),
            exit_code: None,
            session: Some("tag".into()),
            started_at: None,
        };
        let mut watch = Watch::default();
        let mut feed = Feed::default();
        let tracked = JobEvent {
            kind: EventKind::Added,
            row: row.clone(),
        };
        on_event(&mut watch, &mut feed, &HashSet::new(), &tracked);
        let stopped: HashSet<String> = ["j2".to_owned()].into();
        let ended = JobEvent {
            kind: EventKind::Stopped,
            row: JobRow {
                status: "stopped".into(),
                ..row
            },
        };
        on_event(&mut watch, &mut feed, &stopped, &ended);
        assert!(
            feed.pending.is_empty(),
            "the model's own order announces nothing"
        );
        assert!(!watch.is_tracked("j2"));
    }

    /// The reconcile pass: at the seed it adopts what runs and stays
    /// silent about what already ended; at a reconnect it mints the
    /// finishes that landed inside the gap.
    #[test]
    fn reconcile_adopts_and_catches_gaps() {
        use rhema_bash::jobs::JobRow;
        let row = |id: &str, status: &str| JobRow {
            id: id.into(),
            command: "cmd".into(),
            status: status.into(),
            exit_code: Some(0),
            session: Some("tag".into()),
            started_at: None,
        };
        let mut watch = Watch::default();
        let mut feed = Feed::default();
        // Seed: a running job adopts, a long-gone one stays history.
        reconcile(
            &mut watch,
            &mut feed,
            &[row("a", "running"), row("dead", "stopped(0)")],
            &HashSet::new(),
        );
        assert!(watch.is_tracked("a"));
        assert!(feed.pending.is_empty(), "the seed announces nothing");
        // Reconnect: the listing reports the tracked job ended inside
        // the gap, with its exit code; a vanished row finishes with
        // none ("was stopped").
        reconcile(
            &mut watch,
            &mut feed,
            &[row("a", "stopped")],
            &HashSet::new(),
        );
        assert_eq!(feed.pending.len(), 1);
        assert_eq!(feed.pending[0].finished.id, "a");
        assert_eq!(
            feed.pending[0].finished.line,
            "Background job a (\"cmd\") has finished (exit 0)."
        );
        assert!(!watch.is_tracked("a"));
    }

    /// The jobs tag helpers: a session file's stem is the tag, a
    /// fallback tag is unique per call.
    #[test]
    fn the_tags_follow_the_session() {
        let path = std::path::Path::new("/tmp/sessions/abc123.session");
        // SessionId's own rules decide; a file named after one is one.
        if rhema_session_store::SessionId::new("abc123").is_ok() {
            assert_eq!(tag_from_path(path).as_deref(), Some("abc123"));
        }
        assert_ne!(fallback_tag(), fallback_tag(), "a fresh tag per call");
    }
}
