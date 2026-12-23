//! The worker thread: owns the `HostAgent` and its tokio runtime,
//! drains the command channel, streams `UiEvent`s back over a plain
//! mpsc channel, and wakes the UI thread per event. The UI never
//! blocks on the worker and the worker never touches the UI's state.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::Sender;

#[cfg(feature = "embedded")]
use anyhow::{Context, Result};

use crate::config;
use crate::config::Cfg;
use crate::remote::RemoteEnvironment;
#[cfg(feature = "embedded")]
use crate::state::BackendInfo;
use crate::state::{Cmd, UiEvent, wake};

// The embedded agent's pieces: the crates behind the `embedded`
// feature. Without the feature the worker drives the ACP subprocess
// and carries none of them.
#[cfg(feature = "embedded")]
use crate::wire;
#[cfg(feature = "embedded")]
use rhema_core::EventSink;
#[cfg(feature = "embedded")]
use rhema_core::output::Usage;
#[cfg(feature = "embedded")]
use rhema_core::request::ThinkingEffort;
#[cfg(feature = "embedded")]
use rhema_core::{Event, ModelProvider, Session};
#[cfg(feature = "embedded")]
use rhema_host_agent::{AllowAll, HostAgent};
#[cfg(feature = "embedded")]
use rhema_provider::Pricing;

/// The worker thread's whole state.
pub struct Worker {
    cfg: Cfg,
    prefs: config::Prefs,
    /// The workspace this desktop process started in. Remote workspaces never
    /// replace it for local config boot or a later local attachment.
    local_workspace: PathBuf,
    /// The broker socket learned for the current remote attachment.
    broker_socket_path: Option<String>,
    /// Prefs changed by a command or by live remote session metadata.
    prefs_dirty: bool,
    /// The prefs as this worker last wrote them, the base for merging a
    /// delta into another window's newer file.
    prefs_saved: config::Prefs,
    cmds: std::sync::mpsc::Receiver<Cmd>,
    events: Sender<UiEvent>,
    waker: crate::state::Waker,
    /// The ACP backend, when the spawn is enabled and survived the
    /// handshake. Local boot can fall back to the embedded agent when the
    /// build carries it; a remote target never does.
    acp: Option<Connection>,
    /// The local backend to use when This machine is selected. Remote
    /// attachments leave this unchanged so a local ACP fallback remains
    /// embedded after a round trip through a remote environment.
    #[cfg(feature = "embedded")]
    local_backend: LocalBackend,
    /// Monotonic id for ACP candidates; the UI accepts only the latest
    /// published generation.
    generation: u64,
    /// Bumped for each allowance fetch and environment change; a task
    /// whose epoch is stale drops its result.
    usage_epoch: Arc<AtomicU64>,
    /// A saved session restored by a newly started headless broker.
    resume_on_start: Option<String>,
    // The embedded backend's state: present only when the binary
    // carries the `embedded` feature.
    #[cfg(feature = "embedded")]
    home: rhema_config::Home,
    #[cfg(feature = "embedded")]
    checkpoint: Option<PathBuf>,
    #[cfg(feature = "embedded")]
    sessions_base: PathBuf,
    #[cfg(feature = "embedded")]
    agent: Option<HostAgent>,
    #[cfg(feature = "embedded")]
    provider: Option<Arc<dyn ModelProvider>>,
    #[cfg(feature = "embedded")]
    listing: Option<Arc<dyn rhema_provider::ModelListing>>,
    #[cfg(feature = "embedded")]
    pricing: Option<Pricing>,
    #[cfg(feature = "embedded")]
    context_window: Option<u64>,
    #[cfg(feature = "embedded")]
    reasoning_levels: Vec<ThinkingEffort>,
    #[cfg(feature = "embedded")]
    vision: Option<bool>,
    #[cfg(feature = "embedded")]
    catalog_cards: Vec<rhema_provider::ModelCard>,
    #[cfg(feature = "embedded")]
    model: String,
    #[cfg(feature = "embedded")]
    thinking: ThinkingEffort,
    /// Whether the user chose the effort explicitly, so a provider or
    /// capability rebuild preserves it instead of restoring the profile default.
    #[cfg(feature = "embedded")]
    thinking_explicit: bool,
    #[cfg(feature = "embedded")]
    cancel_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(feature = "embedded")]
    queued: Vec<(String, Vec<rhema_core::message::Image>)>,
    #[cfg(feature = "embedded")]
    busy: bool,
    /// The session wiring: the jobs subscription, the subagent
    /// registry, and the endpoint keepalives, held beside the agent.
    #[cfg(feature = "embedded")]
    wiring: Option<wire::SessionWiring>,
}

/// Channels for a headless scene capture. No subprocess or network worker
/// runs; the scene itself supplies the displayed state.
pub fn offline() -> (
    std::sync::mpsc::Sender<Cmd>,
    std::sync::mpsc::Receiver<UiEvent>,
) {
    let (cmd_tx, _cmd_rx) = std::sync::mpsc::channel();
    let (_event_tx, event_rx) = std::sync::mpsc::channel();
    (cmd_tx, event_rx)
}

/// The operating-system worker thread. Joining it after the window closes
/// guarantees the final prefs flush and ACP transport shutdown have finished.
pub struct WorkerHandle(std::thread::JoinHandle<()>);

impl WorkerHandle {
    pub fn join(self) {
        if self.0.join().is_err() {
            eprintln!("rhema-desktop: the agent worker panicked during shutdown");
        }
    }
}

/// Starts the worker thread; returns the UI-side ends and its join handle.
pub fn start(
    cfg: Cfg,
    prefs: config::Prefs,
    waker: crate::state::Waker,
    resume_on_start: Option<String>,
) -> (
    std::sync::mpsc::Sender<Cmd>,
    std::sync::mpsc::Receiver<UiEvent>,
    WorkerHandle,
) {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Cmd>();
    let (event_tx, event_rx) = std::sync::mpsc::channel::<UiEvent>();
    let local_workspace = cfg.workspace.clone();
    // The first save writes the worker's snapshot as a baseline; later saves
    // merge only fields that changed since the previous save so another
    // window's concurrent preferences survive.
    let prefs_saved = config::Prefs::default();
    #[cfg(feature = "embedded")]
    let worker = Worker {
        cmds: cmd_rx,
        events: event_tx.clone(),
        waker: waker.clone(),
        acp: None,
        local_backend: if crate::acp::enabled() {
            LocalBackend::Acp
        } else {
            LocalBackend::Embedded
        },
        generation: 0,
        usage_epoch: Arc::new(AtomicU64::new(0)),
        resume_on_start,
        prefs,
        local_workspace,
        broker_socket_path: None,
        prefs_dirty: false,
        prefs_saved,
        home: cfg.home.clone(),
        sessions_base: config::sessions_base(&cfg.home),
        cfg,
        checkpoint: None,
        agent: None,
        provider: None,
        listing: None,
        pricing: None,
        context_window: None,
        reasoning_levels: Vec::new(),
        vision: None,
        catalog_cards: Vec::new(),
        model: String::new(),
        thinking: ThinkingEffort::Medium,
        thinking_explicit: false,
        cancel_flag: None,
        queued: Vec::new(),
        busy: false,
        wiring: None,
    };
    #[cfg(not(feature = "embedded"))]
    let worker = Worker {
        cmds: cmd_rx,
        events: event_tx.clone(),
        waker: waker.clone(),
        acp: None,
        generation: 0,
        usage_epoch: Arc::new(AtomicU64::new(0)),
        resume_on_start,
        prefs,
        local_workspace,
        broker_socket_path: None,
        prefs_dirty: false,
        prefs_saved,
        cfg,
    };
    let handle = std::thread::Builder::new()
        .name("rhema-agent".into())
        .spawn(move || worker.run())
        .expect("spawn the agent worker");
    (cmd_tx, event_rx, WorkerHandle(handle))
}

/// Merges a settings edit by name. Empty metadata fields in the incoming
/// record must not erase a newer live session or socket held by the worker.
fn merge_environments(
    current: &[RemoteEnvironment],
    incoming: Vec<RemoteEnvironment>,
) -> Vec<RemoteEnvironment> {
    incoming
        .into_iter()
        .map(|mut environment| {
            if let Some(previous) = current
                .iter()
                .find(|previous| previous.name == environment.name)
            {
                if environment.session_id.is_none() {
                    environment.session_id = previous.session_id.clone();
                }
                if environment.socket_path.is_none() {
                    environment.socket_path = previous.socket_path.clone();
                }
            }
            environment
        })
        .collect()
}

/// The validated result of replacing one saved environment.
#[derive(Debug)]
struct EnvironmentEdit {
    environments: Vec<RemoteEnvironment>,
    environment: RemoteEnvironment,
    reconnect: bool,
}

/// Edits a record without letting stale UI metadata overwrite the worker's
/// live session. A different broker endpoint must not inherit the old session.
fn edit_environment(
    current: &[RemoteEnvironment],
    original_name: &str,
    mut incoming: RemoteEnvironment,
) -> Result<EnvironmentEdit, String> {
    let Some(index) = current
        .iter()
        .position(|environment| environment.name == original_name)
    else {
        return Err(format!(
            "environment {original_name:?} is not in the saved list"
        ));
    };
    incoming.validate().map_err(|error| error.to_string())?;
    let previous = current[index].clone();
    let same_broker = previous.name == incoming.name
        && previous.host == incoming.host
        && previous.port == incoming.port;
    if same_broker {
        incoming.session_id = previous.session_id.clone();
        incoming.socket_path = previous.socket_path.clone();
    } else {
        incoming.session_id = None;
        incoming.socket_path = None;
    }
    let reconnect = !same_broker || previous.identity_file != incoming.identity_file;
    let mut environments = current.to_vec();
    environments[index] = incoming.clone();
    if let Some(name) = duplicate_environment_name(&environments) {
        return Err(format!("an environment named {name:?} already exists"));
    }
    if let Some(name) = duplicate_environment_destination(&environments) {
        return Err(format!(
            "environment {name:?} repeats another SSH host and port"
        ));
    }
    Ok(EnvironmentEdit {
        environments,
        environment: incoming,
        reconnect,
    })
}

fn duplicate_environment_name(environments: &[RemoteEnvironment]) -> Option<&str> {
    let mut names = std::collections::HashSet::new();
    environments.iter().find_map(|environment| {
        if names.insert(environment.name.as_str()) {
            None
        } else {
            Some(environment.name.as_str())
        }
    })
}

fn duplicate_environment_destination(environments: &[RemoteEnvironment]) -> Option<&str> {
    let mut destinations = std::collections::HashSet::new();
    environments.iter().find_map(|environment| {
        if destinations.insert((environment.host.as_str(), environment.port)) {
            None
        } else {
            Some(environment.name.as_str())
        }
    })
}

#[cfg(feature = "embedded")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalBackend {
    Acp,
    Embedded,
}

enum Connection {
    Acp(crate::acp::Acp),
    Remote(crate::remote::RemoteConnection),
}

impl Connection {
    fn is_busy(&self) -> bool {
        match self {
            Self::Acp(connection) => connection.busy.load(std::sync::atomic::Ordering::Relaxed),
            Self::Remote(connection) => connection.busy.load(std::sync::atomic::Ordering::Relaxed),
        }
    }

    fn session_id(&self) -> Option<String> {
        match self {
            Self::Acp(connection) => connection.session_id(),
            Self::Remote(connection) => connection.session_id(),
        }
    }

    fn submit(
        &self,
        session: Option<String>,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
    ) {
        match self {
            Self::Acp(connection) => connection.submit_in(session, prompt, images),
            Self::Remote(connection) => connection.submit(session, prompt, images),
        }
    }

    fn select_session(&self, session: Option<String>) {
        match self {
            Self::Acp(connection) => connection.select_session(session),
            Self::Remote(connection) => connection.select_session(session),
        }
    }

    fn cancel(&self) {
        match self {
            Self::Acp(connection) => connection.cancel(),
            Self::Remote(connection) => connection.cancel(),
        }
    }

    fn resume(&self, id: String) {
        match self {
            Self::Acp(connection) => connection.resume(id),
            Self::Remote(connection) => connection.resume(id),
        }
    }

    fn new_session(&self) {
        match self {
            Self::Acp(connection) => connection.new_session(),
            Self::Remote(connection) => connection.new_session(),
        }
    }

    fn new_session_in(&self, workspace: PathBuf) {
        match self {
            Self::Acp(connection) => connection.new_session_in(workspace),
            Self::Remote(connection) => connection.new_session_in(workspace),
        }
    }

    fn set_model(&self, model: String) {
        match self {
            Self::Acp(connection) => connection.set_model(model),
            Self::Remote(connection) => connection.set_model(model),
        }
    }

    fn set_effort(&self, effort: rhema_core::request::ThinkingEffort) {
        match self {
            Self::Acp(connection) => connection.set_effort(effort),
            Self::Remote(connection) => connection.set_effort(effort),
        }
    }

    fn catalog(&self) {
        match self {
            Self::Acp(connection) => connection.catalog(),
            Self::Remote(connection) => connection.catalog(),
        }
    }

    fn mcp(&self, command: crate::mcp::Command) {
        match self {
            Self::Acp(connection) => connection.mcp(command),
            Self::Remote(connection) => connection.mcp(command),
        }
    }

    fn activate(&self) {
        match self {
            Self::Acp(connection) => connection.activate(),
            Self::Remote(connection) => connection.activate(),
        }
    }

    fn shutdown(&self) {
        match self {
            Self::Acp(connection) => connection.shutdown(),
            Self::Remote(connection) => connection.shutdown(),
        }
    }

    fn send_remote(&self, command: Cmd) -> bool {
        match self {
            Self::Acp(_) => false,
            Self::Remote(connection) => connection.send(command),
        }
    }
}

struct AcpCandidate {
    acp: Connection,
    active: Option<String>,
    workspace: PathBuf,
    workspace_home: PathBuf,
    socket_path: Option<String>,
    generation: u64,
}

impl Worker {
    // The default build ends after the ACP command loop; the embedded
    // build falls through to its in-process fallback.
    #[cfg_attr(not(feature = "embedded"), allow(clippy::needless_return))]
    fn run(mut self) {
        // The ACP connection and the agent's own turn tasks share the
        // runtime when the subprocess backend runs.
        let workers = if crate::acp::enabled() { 4 } else { 2 };
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("cannot start the async runtime: {err}"),
                    crate::state::NoticeKind::Error,
                ));
                wake(&self.waker);
                return;
            }
        };

        // Local config always comes from the desktop's original workspace,
        // including when prefs select a remote environment.
        match crate::config::Cfg::boot(&self.local_workspace) {
            Ok(cfg) => {
                let _ = self.events.send(UiEvent::Booted(Box::new(cfg.clone())));
                self.cfg = cfg;
            }
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("config: {err:#}"),
                    crate::state::NoticeKind::Error,
                ));
            }
        }

        let remote_selected = self.remote_selected();
        if crate::acp::enabled() || remote_selected {
            match self.start_acp(rt.handle()) {
                Ok(()) => {
                    self.command_loop(&rt);
                    return;
                }
                Err(err) if remote_selected => {
                    // A remote target never falls back to the embedded local
                    // agent. Keep draining so SelectEnvironment can retry.
                    let _ = self.events.send(UiEvent::EnvironmentFailed {
                        target: self.prefs.active_environment.clone(),
                        error: format!("{err:#}"),
                    });
                    let _ = self.events.send(UiEvent::EnvironmentConnecting(false));
                    self.command_loop(&rt);
                    return;
                }
                Err(err) => {
                    #[cfg(feature = "embedded")]
                    {
                        self.local_backend = LocalBackend::Embedded;
                    }
                    let _ = self.events.send(UiEvent::Notice(
                        format!("ACP agent unavailable ({err:#})"),
                        crate::state::NoticeKind::Error,
                    ));
                    #[cfg(not(feature = "embedded"))]
                    {
                        let _ = self.events.send(UiEvent::BackendFailed(format!(
                            "the ACP agent cannot start ({err:#}); this build has no \
                             embedded agent"
                        )));
                        self.command_loop(&rt);
                        return;
                    }
                }
            }
        }

        #[cfg(feature = "embedded")]
        {
            self.generation = 0;
            let _ = self.events.send(UiEvent::BackendGeneration(0));
            match self.resolve_backend() {
                Ok(info) => {
                    let _ = self.events.send(UiEvent::BackendReady(info));
                }
                Err(err) => {
                    let _ = self.events.send(UiEvent::BackendFailed(format!("{err:#}")));
                }
            }
            self.refresh_provider_allowance(rt.handle());
            self.refresh_sessions();
            wake(&self.waker);
            self.command_loop(&rt);
        }
    }

    /// Drains commands until the UI disconnects. Live remote metadata is
    /// checkpointed after every command and idle tick, and once more at exit.
    fn command_loop(&mut self, rt: &tokio::runtime::Runtime) {
        loop {
            match self.cmds.recv_timeout(crate::state::IDLE_TICK) {
                Ok(cmd) => self.dispatch(rt, cmd),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.flush_environment_metadata();
            #[cfg(feature = "embedded")]
            self.drain_jobs();
            wake(&self.waker);
        }
        self.flush_environment_metadata();
        if let Some(acp) = self.acp.take() {
            // The acknowledgment arrives after the transport and its SSH
            // forward have dropped. The runtime can then shut down cleanly.
            acp.shutdown();
        }
        wake(&self.waker);
    }

    /// One command's handling, the loop body.
    fn dispatch(&mut self, rt: &tokio::runtime::Runtime, cmd: Cmd) {
        // A prompt queued behind an environment handshake belongs to the
        // generation that submitted it, not to the connection published after
        // the handshake. The generation is desktop-only and is absent on
        // commands received by a headless broker.
        if let Cmd::Submit {
            prompt,
            generation: Some(generation),
            ..
        } = &cmd
            && *generation != self.generation
        {
            // PublishCandidate has already queued the new generation event.
            // Scope the refusal to the submit's old generation so it cannot
            // append an error to the new environment's empty transcript.
            let _ = self.events.send(UiEvent::ScopedBackendEvent(
                *generation,
                Box::new(UiEvent::PromptFailed {
                    prompt: prompt.clone(),
                    error: "the environment changed before this prompt could be sent".to_owned(),
                }),
            ));
            wake(&self.waker);
            return;
        }
        // Environment commands precede the embedded fallback. In particular,
        // a failed remote boot with no ACP handle can still be retried.
        match cmd {
            Cmd::AddProvider {
                name,
                kind,
                key,
                base_url,
            } => {
                self.add_provider(rt, name, kind, key, base_url);
                return;
            }
            Cmd::RemoveProvider(name) => {
                self.remove_provider(rt, name);
                return;
            }
            Cmd::AddProfile(name) => {
                self.add_profile(name);
                return;
            }
            Cmd::SelectProfile(name) => {
                self.select_profile(rt, name);
                return;
            }
            Cmd::SelectEnvironment(target) => {
                self.select_environment(rt.handle(), target);
                return;
            }
            Cmd::EnvironmentsChanged(environments) => {
                self.environments_changed(rt.handle(), environments);
                return;
            }
            Cmd::EditEnvironment {
                original_name,
                environment,
            } => {
                self.environment_edited(rt.handle(), original_name, environment);
                return;
            }
            Cmd::ResetEnvironmentSession(name) => {
                self.reset_environment_session(rt.handle(), name);
                return;
            }
            Cmd::PrefsChanged(incoming) => {
                self.prefs_changed(*incoming);
                return;
            }
            Cmd::Capabilities(command) => {
                self.capability_command(rt, command);
                return;
            }
            _ => {}
        }
        // Image reads answer on the machine that owns the active
        // environment: remote brokers read their own filesystem, while
        // local sessions read here without a round trip to a window.
        if let Cmd::ReadImage {
            request,
            workspace,
            src,
        } = &cmd
        {
            let request = *request;
            let forwarded = self.acp.as_ref().is_some_and(|acp| {
                matches!(acp, Connection::Remote(_))
                    && acp.send_remote(Cmd::ReadImage {
                        request,
                        workspace: workspace.clone(),
                        src: src.clone(),
                    })
            });
            if !forwarded {
                let event = if self.remote_selected() {
                    UiEvent::ImageData {
                        request,
                        data: None,
                        error: Some("the remote broker is not connected".to_owned()),
                    }
                } else {
                    crate::files::read_image_event(request, workspace, src)
                };
                let _ = self.events.send(event);
            }
            wake(&self.waker);
            return;
        }
        // Without the embedded feature the ACP backend is the only
        // one; a failed spawn still routes here (it no-ops).
        #[cfg(not(feature = "embedded"))]
        let _ = rt;
        // A live ACP backend takes every command; the embedded engine
        // serves only when the subprocess is absent.
        #[cfg(feature = "embedded")]
        if self.embedded_local_active() {
            match cmd {
                Cmd::Submit { prompt, images, .. } => {
                    self.queued.push((prompt, images));
                    // Every queued prompt is its own turn, in order.
                    while let Some((prompt, images)) = self.next_prompt() {
                        self.run_turn(rt, prompt, images);
                    }
                }
                Cmd::Cancel => {
                    self.queued.clear();
                    if let Some(cancel) = self.cancel_flag.clone() {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Cmd::SelectSession(_) => {}
                Cmd::Resume(path) => self.resume(path),
                Cmd::NewSession => self.new_session(),
                Cmd::NewSessionIn(workspace) => self.new_session_in(workspace),
                Cmd::SetModel(model) => self.set_model(model),
                Cmd::SetEffort(effort) => self.set_effort(effort),
                Cmd::FetchCatalog => self.fetch_catalog(rt),
                Cmd::Mcp(command) => {
                    let _ = self.events.send(UiEvent::McpFailed {
                        error: "MCP settings need the ACP backend in this build".to_owned(),
                        action: command.action(),
                    });
                }
                Cmd::RebuildBackend => self.rebuild_local(rt),
                Cmd::AddProvider { .. }
                | Cmd::RemoveProvider(_)
                | Cmd::AddProfile(_)
                | Cmd::SelectProfile(_)
                | Cmd::Capabilities(_) => {
                    unreachable!(
                        "provider, profile, and capability commands are handled before embedded dispatch"
                    )
                }
                Cmd::SelectEnvironment(_)
                | Cmd::EnvironmentsChanged(_)
                | Cmd::EditEnvironment { .. }
                | Cmd::ResetEnvironmentSession(_)
                | Cmd::PrefsChanged(_)
                | Cmd::ReadImage { .. } => {
                    unreachable!(
                        "environment and prefs commands are handled before embedded dispatch"
                    )
                }
            }
            return;
        }
        self.dispatch_acp(rt, cmd);
    }

    /// A command on the ACP backend: forward it. The agent parks
    /// prompts, and the UI renders their bubbles below the live answer.
    /// Actions the embedded path refuses mid-turn stay refused here.
    fn dispatch_acp(&mut self, rt: &tokio::runtime::Runtime, cmd: Cmd) {
        let Some(acp) = self.acp.as_ref() else {
            match cmd {
                Cmd::Mcp(command) => {
                    let _ = self.events.send(UiEvent::McpFailed {
                        error: "the ACP agent is not connected".to_owned(),
                        action: command.action(),
                    });
                }
                Cmd::Submit { .. } => {
                    let _ = self.events.send(UiEvent::TurnDone {
                        ok: false,
                        error: Some("the ACP agent is not connected".to_owned()),
                        cost: 0.0,
                    });
                }
                Cmd::SelectSession(_) => {}
                Cmd::AddProvider { .. }
                | Cmd::RemoveProvider(_)
                | Cmd::AddProfile(_)
                | Cmd::SelectProfile(_)
                | Cmd::Capabilities(_) => {
                    unreachable!(
                        "provider, profile, and capability commands are handled before ACP dispatch"
                    )
                }
                Cmd::SelectEnvironment(_)
                | Cmd::EnvironmentsChanged(_)
                | Cmd::EditEnvironment { .. }
                | Cmd::ResetEnvironmentSession(_)
                | Cmd::PrefsChanged(_)
                | Cmd::ReadImage { .. } => {
                    unreachable!("environment and prefs commands are handled before ACP dispatch")
                }
                _ => {
                    let _ = self.events.send(UiEvent::Notice(
                        "the ACP agent is not connected".to_owned(),
                        crate::state::NoticeKind::Error,
                    ));
                }
            }
            wake(&self.waker);
            return;
        };
        match cmd {
            Cmd::Submit {
                session,
                prompt,
                images,
                ..
            } => acp.submit(session, prompt, images),
            Cmd::Cancel => acp.cancel(),
            Cmd::SelectSession(session) => acp.select_session(session),
            Cmd::Resume(path) => acp.resume(path.to_string_lossy().into_owned()),
            Cmd::NewSession => acp.new_session(),
            Cmd::NewSessionIn(workspace) => acp.new_session_in(workspace),
            Cmd::SetModel(qualified) => acp.set_model(qualified),
            Cmd::SetEffort(effort) => acp.set_effort(effort),
            Cmd::FetchCatalog => acp.catalog(),
            Cmd::Mcp(command) => acp.mcp(command),
            Cmd::RebuildBackend if self.busy_running() => {
                let _ = self.events.send(UiEvent::Notice(
                    "wait for the current turn before rebuilding the backend".to_owned(),
                    crate::state::NoticeKind::Error,
                ));
                wake(&self.waker);
            }
            Cmd::RebuildBackend => self.restart_acp(rt),
            Cmd::AddProvider { .. }
            | Cmd::RemoveProvider(_)
            | Cmd::AddProfile(_)
            | Cmd::SelectProfile(_)
            | Cmd::Capabilities(_) => {
                unreachable!(
                    "provider, profile, and capability commands are handled before ACP dispatch"
                )
            }
            Cmd::SelectEnvironment(_)
            | Cmd::EnvironmentsChanged(_)
            | Cmd::EditEnvironment { .. }
            | Cmd::ResetEnvironmentSession(_)
            | Cmd::PrefsChanged(_)
            | Cmd::ReadImage { .. } => {
                unreachable!("environment and prefs commands are handled before ACP dispatch")
            }
        }
    }

    /// Whether a turn is live: the worker's own marker on the
    /// embedded path, the connection's Running/Idle mirror on ACP.
    fn busy_running(&self) -> bool {
        match self.acp.as_ref() {
            Some(connection) => connection.is_busy(),
            #[cfg(feature = "embedded")]
            None => self.embedded_local_active() && self.busy,
            #[cfg(not(feature = "embedded"))]
            None => false,
        }
    }

    fn remote_selected(&self) -> bool {
        self.prefs.active_environment.is_some()
    }

    #[cfg(feature = "embedded")]
    fn embedded_local_active(&self) -> bool {
        self.acp.is_none()
            && !self.remote_selected()
            && self.local_backend == LocalBackend::Embedded
    }

    fn target_environment(
        &self,
        target: &Option<String>,
    ) -> std::result::Result<Option<RemoteEnvironment>, anyhow::Error> {
        let Some(name) = target.as_deref() else {
            return Ok(None);
        };
        self.prefs
            .environments
            .iter()
            .find(|environment| environment.name == name)
            .cloned()
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("environment {name:?} is not in the saved list"))
    }

    /// Starts and handshakes a candidate while the current connection stays
    /// live. Its scoped events remain buffered until `publish_candidate`.
    fn start_candidate(
        &mut self,
        handle: &tokio::runtime::Handle,
        target: Option<String>,
        resume_on_start: Option<String>,
        draft_seed: Option<crate::acp::DraftSeed>,
    ) -> std::result::Result<AcpCandidate, anyhow::Error> {
        let environment = self.target_environment(&target)?;
        // Candidate events use the next generation, but a failed handshake
        // must leave the published generation unchanged for the old backend.
        let generation = self.generation + 1;
        let (acp, workspace, workspace_home, socket_path) = match environment {
            Some(environment) => {
                let (connection, socket_path, workspace_home) = crate::remote::connect(
                    &environment,
                    self.events.clone(),
                    self.waker.clone(),
                    generation,
                )?;
                let workspace = workspace_home.clone();
                (
                    Connection::Remote(connection),
                    workspace,
                    workspace_home,
                    Some(socket_path),
                )
            }
            None => {
                let connection = crate::acp::Acp::start_generated(
                    handle,
                    self.local_workspace.clone(),
                    self.events.clone(),
                    self.waker.clone(),
                    generation,
                    Some(self.cfg.profile_name.clone()),
                    resume_on_start,
                    draft_seed,
                )?;
                (
                    Connection::Acp(connection),
                    self.local_workspace.clone(),
                    self.cfg.home.home.clone(),
                    None,
                )
            }
        };
        Ok(AcpCandidate {
            acp,
            active: target,
            workspace,
            workspace_home,
            socket_path,
            generation,
        })
    }

    /// Commits a handshaken candidate. The generation and environment events
    /// precede activation, so buffered handshake events cannot overtake them.
    fn publish_candidate(
        &mut self,
        candidate: AcpCandidate,
        announce_environment: bool,
        connecting: bool,
        handle: &tokio::runtime::Handle,
    ) {
        let AcpCandidate {
            acp,
            active,
            workspace,
            workspace_home,
            socket_path,
            generation,
        } = candidate;
        self.generation = generation;
        #[cfg(feature = "embedded")]
        {
            if self.embedded_local_active() {
                self.save_session();
            }
            self.retire_embedded_local();
            if active.is_none() {
                self.local_backend = LocalBackend::Acp;
            }
        }
        if announce_environment {
            if self.prefs.active_environment != active {
                self.prefs_dirty = true;
            }
            self.prefs.active_environment = active.clone();
            self.cfg.workspace = workspace.clone();
        }
        // The selected target is durable before the UI observes the switch.
        // Live session/socket metadata is captured after the new handle lands.
        if self.prefs_dirty {
            self.save_prefs();
        }
        self.broker_socket_path = socket_path;
        let local_environment = active.is_none();
        if !local_environment {
            self.usage_epoch
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let _ = self.events.send(UiEvent::BackendGeneration(generation));
        if announce_environment {
            let _ = self.events.send(UiEvent::EnvironmentChanged {
                active,
                workspace,
                workspace_home: Some(workspace_home),
            });
        }
        if let Some(old) = self.acp.replace(acp) {
            // For SSH this closes only the local forward. The remote broker
            // and its running work stay alive.
            old.shutdown();
        }
        self.flush_environment_metadata();
        if let Some(current) = self.acp.as_ref() {
            current.activate();
        }
        if connecting {
            // Activation flushes the candidate's snapshot or handshake first.
            let _ = self.events.send(UiEvent::EnvironmentConnecting(false));
        }
        if announce_environment && local_environment {
            self.refresh_provider_allowance(handle);
        }
        wake(&self.waker);
    }

    /// Boots the prefs-selected target. Local config has already booted from
    /// `local_workspace`; only the ACP candidate uses the target workspace.
    fn start_acp(
        &mut self,
        handle: &tokio::runtime::Handle,
    ) -> std::result::Result<(), anyhow::Error> {
        let target = self.prefs.active_environment.clone();
        let resume = self.resume_on_start.take();
        let candidate = self.start_candidate(handle, target, resume, None)?;
        self.publish_candidate(candidate, true, false, handle);
        Ok(())
    }

    /// Attempts a user-selected target without disturbing the current ACP.
    fn select_environment(&mut self, handle: &tokio::runtime::Handle, target: Option<String>) {
        #[cfg(feature = "embedded")]
        if target.is_none() && self.local_backend == LocalBackend::Embedded {
            self.select_embedded_local(handle);
            return;
        }
        #[cfg(feature = "embedded")]
        let returning_from_remote = self.remote_selected();
        // Capture the old remote session before any candidate work or shutdown.
        self.flush_environment_metadata();
        let _ = self.events.send(UiEvent::EnvironmentConnecting(true));
        if !self.remote_selected() && self.busy_running() {
            let _ = self.events.send(UiEvent::EnvironmentConnecting(false));
            let _ = self.events.send(UiEvent::Notice(
                "wait for the current turn before switching away from this machine".to_owned(),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        match self.start_candidate(handle, target.clone(), None, None) {
            Ok(candidate) => {
                // The old connection remained live during the candidate
                // handshake. Capture its latest id once more before replacing it.
                self.flush_environment_metadata();
                self.publish_candidate(candidate, true, true, handle);
            }
            Err(err) => {
                #[cfg(feature = "embedded")]
                if target.is_none() && returning_from_remote {
                    self.local_backend = LocalBackend::Embedded;
                    self.select_embedded_local(handle);
                    // SessionLoaded replaces the transcript. Publish the
                    // fallback reason afterwards so the reset cannot erase it.
                    let _ = self.events.send(UiEvent::Notice(
                        format!("ACP agent unavailable ({err:#}); using the embedded agent"),
                        crate::state::NoticeKind::Error,
                    ));
                    wake(&self.waker);
                    return;
                }
                let _ = self.events.send(UiEvent::EnvironmentFailed {
                    target,
                    error: format!("{err:#}"),
                });
                let _ = self.events.send(UiEvent::EnvironmentConnecting(false));
                wake(&self.waker);
            }
        }
    }

    /// Clears a stale saved session. If this environment is attached, the
    /// old connection is detached before a fresh candidate starts so its id
    /// cannot be captured back into the cleared record.
    fn reset_environment_session(&mut self, handle: &tokio::runtime::Handle, name: String) {
        if !self
            .prefs
            .environments
            .iter()
            .any(|environment| environment.name == name)
        {
            let _ = self.events.send(UiEvent::Notice(
                format!("environment {name:?} is not in the saved list"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        let active = self.prefs.active_environment.as_deref() == Some(name.as_str());
        if active && self.busy_running() {
            let _ = self.events.send(UiEvent::Notice(
                "wait for the current turn before starting a new session".to_owned(),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        if active {
            // The broker reads this command before the detach that follows.
            // A live broker therefore starts a real new session; a dead one
            // is replaced by select_environment without the cleared id.
            if let Some(current) = self.acp.as_ref() {
                current.new_session();
            }
            if let Some(old) = self.acp.take() {
                old.shutdown();
            }
            self.broker_socket_path = None;
        }
        if let Some(environment) = self
            .prefs
            .environments
            .iter_mut()
            .find(|environment| environment.name == name)
        {
            environment.session_id = None;
        }
        self.prefs_dirty = true;
        self.save_prefs();
        let _ = self.events.send(UiEvent::EnvironmentsChanged(
            self.prefs.environments.clone(),
        ));
        if active {
            self.select_environment(handle, Some(name));
        }
        wake(&self.waker);
    }

    /// Applies only UI-owned fields. Environment selection and learned
    /// session/socket metadata belong to the worker and never come from a
    /// potentially stale settings clone. Model entries merge by scope so a
    /// stale window cannot erase another environment's saved choice.
    fn prefs_changed(&mut self, incoming: config::Prefs) {
        let changed = self.prefs.appearance != incoming.appearance
            || self.prefs.sidebar_open != incoming.sidebar_open
            || self.prefs.collapsed_workspaces != incoming.collapsed_workspaces
            || self.prefs.show_older_workspaces != incoming.show_older_workspaces
            || self.prefs.window_size != incoming.window_size
            || self.prefs.content_font != incoming.content_font
            || self.prefs.content_size != incoming.content_size
            || self.prefs.environment_models != incoming.environment_models
            || self.prefs.chatgpt_host_id != incoming.chatgpt_host_id
            || self.prefs.favorite_models != incoming.favorite_models
            || self.prefs.session_titles != incoming.session_titles;
        self.prefs.appearance = incoming.appearance;
        self.prefs.sidebar_open = incoming.sidebar_open;
        self.prefs.collapsed_workspaces = incoming.collapsed_workspaces;
        self.prefs.show_older_workspaces = incoming.show_older_workspaces;
        self.prefs.window_size = incoming.window_size;
        self.prefs.content_font = incoming.content_font;
        self.prefs.content_size = incoming.content_size;
        self.prefs.favorite_models = incoming.favorite_models;
        self.prefs.session_titles = incoming.session_titles;
        self.prefs.chatgpt_host_id = incoming
            .chatgpt_host_id
            .or(self.prefs.chatgpt_host_id.take());
        for (scope, model) in incoming.environment_models {
            self.prefs.environment_models.insert(scope, model);
        }
        config::retain_model_scopes(&mut self.prefs);
        if changed {
            self.prefs_dirty = true;
            self.save_prefs();
        }
    }

    /// Restores the embedded local backend recorded for This machine.
    #[cfg(feature = "embedded")]
    fn select_embedded_local(&mut self, handle: &tokio::runtime::Handle) {
        if !self.remote_selected() && self.busy_running() {
            let _ = self.events.send(UiEvent::EnvironmentConnecting(false));
            let _ = self.events.send(UiEvent::Notice(
                "wait for the current turn before changing the local session".to_owned(),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        if self.embedded_local_active() {
            self.save_session();
        }
        self.flush_environment_metadata();
        if let Some(old) = self.acp.take() {
            old.shutdown();
        }
        self.broker_socket_path = None;
        self.local_backend = LocalBackend::Embedded;
        self.generation += 1;
        let generation = self.generation;
        self.prefs.active_environment = None;
        self.cfg.workspace = self.local_workspace.clone();
        self.prefs_dirty = true;
        self.save_prefs();
        let _ = self.events.send(UiEvent::BackendGeneration(generation));
        let _ = self.events.send(UiEvent::EnvironmentChanged {
            active: None,
            workspace: self.local_workspace.clone(),
            workspace_home: Some(self.cfg.home.home.clone()),
        });
        self.refresh_provider_allowance(handle);
        match self.reset_embedded_local() {
            Ok(info) => {
                let _ = self.events.send(UiEvent::BackendReady(info));
            }
            Err(err) => {
                let _ = self.events.send(UiEvent::BackendFailed(format!("{err:#}")));
            }
        }
        // Keep input fenced until the local transcript and backend have both
        // been replaced. EnvironmentChanged has already cleared the remote
        // rows, so an early "connected" state cannot expose them as local.
        let _ = self.events.send(UiEvent::EnvironmentConnecting(false));
        self.refresh_sessions();
        wake(&self.waker);
    }

    /// Applies one settings edit. Connection changes to the active record
    /// fence and detach the old generation before attaching to the new one.
    fn environment_edited(
        &mut self,
        handle: &tokio::runtime::Handle,
        original_name: String,
        environment: RemoteEnvironment,
    ) {
        self.flush_environment_metadata();
        let was_active = self.prefs.active_environment.as_deref() == Some(original_name.as_str());
        let edit = match edit_environment(&self.prefs.environments, &original_name, environment) {
            Ok(edit) => edit,
            Err(error) => {
                let _ = self
                    .events
                    .send(UiEvent::Notice(error, crate::state::NoticeKind::Error));
                let _ = self.events.send(UiEvent::EnvironmentsChanged(
                    self.prefs.environments.clone(),
                ));
                wake(&self.waker);
                return;
            }
        };
        config::rename_model_scope(&mut self.prefs, &original_name, &edit.environment.name);
        self.prefs.environments = edit.environments;
        self.prefs_dirty = true;
        if was_active && edit.reconnect {
            if let Some(old) = self.acp.take() {
                old.shutdown();
            }
            self.broker_socket_path = None;
            self.generation += 1;
            let generation = self.generation;
            let active = Some(edit.environment.name.clone());
            self.prefs.active_environment = active.clone();
            // The remote home is learned during the handshake. Until then,
            // keep the old display path only as temporary title text.
            let workspace = self.cfg.workspace.clone();
            self.save_prefs();
            let _ = self.events.send(UiEvent::BackendGeneration(generation));
            let _ = self.events.send(UiEvent::EnvironmentsChanged(
                self.prefs.environments.clone(),
            ));
            let _ = self.events.send(UiEvent::EnvironmentChanged {
                active: active.clone(),
                workspace,
                workspace_home: None,
            });
            self.select_environment(handle, active);
        } else {
            if was_active {
                self.prefs.active_environment = Some(edit.environment.name.clone());
            }
            self.save_prefs();
            let _ = self.events.send(UiEvent::EnvironmentsChanged(
                self.prefs.environments.clone(),
            ));
        }
        wake(&self.waker);
    }

    /// Applies a settings-list edit, then falls back to a local candidate if
    /// the edit removed the active remote environment.
    fn environments_changed(
        &mut self,
        handle: &tokio::runtime::Handle,
        environments: Vec<RemoteEnvironment>,
    ) {
        if let Some(name) = duplicate_environment_name(&environments) {
            let _ = self.events.send(UiEvent::Notice(
                format!("environment names must be unique; {name:?} appears more than once"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        if let Some(name) = duplicate_environment_destination(&environments) {
            let _ = self.events.send(UiEvent::Notice(
                format!(
                    "environment SSH destinations must be unique; {name:?} repeats a host and port"
                ),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        // Capture live metadata before merging records from the UI.
        self.flush_environment_metadata();
        self.prefs.environments = merge_environments(&self.prefs.environments, environments);
        config::retain_model_scopes(&mut self.prefs);
        self.prefs_dirty = true;
        self.save_prefs();
        let _ = self.events.send(UiEvent::EnvironmentsChanged(
            self.prefs.environments.clone(),
        ));
        let active_removed = self
            .prefs
            .active_environment
            .as_ref()
            .is_some_and(|active| {
                !self
                    .prefs
                    .environments
                    .iter()
                    .any(|environment| &environment.name == active)
            });
        if active_removed {
            self.select_environment(handle, None);
        }
        wake(&self.waker);
    }

    /// Copies the live remote session and learned socket into prefs. The
    /// caller saves only when this or another prefs command marked a change.
    fn capture_environment_metadata(&mut self) -> bool {
        let Some(name) = self.prefs.active_environment.clone() else {
            return false;
        };
        let Some(acp) = self.acp.as_ref() else {
            return false;
        };
        let session_id = acp.session_id();
        let socket_path = self.broker_socket_path.clone();
        let Some(environment) = self
            .prefs
            .environments
            .iter_mut()
            .find(|environment| environment.name == name)
        else {
            return false;
        };
        let mut changed = false;
        if environment.session_id != session_id {
            environment.session_id = session_id;
            changed = true;
        }
        if environment.socket_path != socket_path {
            environment.socket_path = socket_path;
            changed = true;
        }
        changed
    }

    fn save_prefs(&mut self) {
        self.prefs = config::merge_prefs(&self.cfg.home, &self.prefs_saved, &self.prefs);
        self.prefs_saved = self.prefs.clone();
        self.prefs_dirty = false;
    }

    fn flush_environment_metadata(&mut self) {
        let metadata_changed = self.capture_environment_metadata();
        if metadata_changed {
            self.prefs_dirty = true;
        }
        if self.prefs_dirty {
            self.save_prefs();
        }
        if metadata_changed {
            let _ = self.events.send(UiEvent::EnvironmentsChanged(
                self.prefs.environments.clone(),
            ));
        }
    }

    fn add_provider(
        &mut self,
        rt: &tokio::runtime::Runtime,
        name: String,
        kind: String,
        key: String,
        base_url: String,
    ) {
        if !self.provider_change_allowed() {
            return;
        }
        if self.remote_selected() {
            self.forward_provider(Cmd::AddProvider {
                name,
                kind,
                key,
                base_url,
            });
            return;
        }
        if let Err(err) = self.cfg.add_instance(&name, &kind, &key, &base_url) {
            let _ = self.events.send(UiEvent::Notice(
                format!("cannot save the provider: {err:#}"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        self.provider_saved(rt);
    }

    fn remove_provider(&mut self, rt: &tokio::runtime::Runtime, name: String) {
        if !self.provider_change_allowed() {
            return;
        }
        if self.remote_selected() {
            self.forward_provider(Cmd::RemoveProvider(name));
            return;
        }
        if let Err(err) = self.cfg.remove_instance(&name) {
            let _ = self.events.send(UiEvent::Notice(
                format!("cannot remove the provider: {err:#}"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        self.provider_saved(rt);
    }

    fn add_profile(&mut self, name: String) {
        if self.remote_selected() {
            self.forward_provider(Cmd::AddProfile(name));
            return;
        }
        if let Err(err) = self.cfg.add_profile(&name) {
            let _ = self.events.send(UiEvent::Notice(
                format!("cannot create the profile: {err:#}"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        let _ = self
            .events
            .send(UiEvent::Booted(Box::new(self.cfg.clone())));
        wake(&self.waker);
    }

    fn select_profile(&mut self, rt: &tokio::runtime::Runtime, name: String) {
        if !self.profile_change_allowed() {
            return;
        }
        // The outgoing profile's saved model choice does not carry over.
        let scope = config::model_scope(self.prefs.active_environment.as_deref());
        if self.prefs.environment_models.remove(&scope).is_some() {
            self.prefs_dirty = true;
            self.save_prefs();
        }
        if self.remote_selected() {
            self.forward_provider(Cmd::SelectProfile(name));
            return;
        }
        if self.cfg.profile_name == name {
            return;
        }
        if let Err(err) = self.cfg.select_profile(&name) {
            let _ = self.events.send(UiEvent::Notice(
                format!("cannot switch profiles: {err:#}"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        let _ = self
            .events
            .send(UiEvent::Booted(Box::new(self.cfg.clone())));
        self.rebuild_for_profile(rt);
        self.refresh_provider_allowance(rt.handle());
        wake(&self.waker);
    }

    fn capability_command(
        &mut self,
        rt: &tokio::runtime::Runtime,
        command: crate::capabilities::Command,
    ) {
        if self.busy_running() {
            let _ = self.events.send(UiEvent::Notice(
                "wait for the current turn before changing capability settings".to_owned(),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        if self.remote_selected() {
            self.forward_provider(Cmd::Capabilities(command));
            return;
        }
        if let Err(err) = crate::capabilities::apply(&mut self.cfg, command) {
            let _ = self.events.send(UiEvent::Notice(
                format!("cannot save the setting: {err:#}"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        let _ = self
            .events
            .send(UiEvent::Booted(Box::new(self.cfg.clone())));
        self.rebuild_local(rt);
        wake(&self.waker);
    }

    /// Rebuilds the local backend on the selected profile. A failed switch
    /// drops the old backend so it cannot keep serving turns under the
    /// previous profile's keys.
    fn rebuild_for_profile(&mut self, rt: &tokio::runtime::Runtime) {
        #[cfg(feature = "embedded")]
        {
            self.thinking_explicit = false;
        }
        #[cfg(feature = "embedded")]
        if self.embedded_local_active() {
            self.retire_embedded_local();
            self.provider = None;
            self.listing = None;
            self.rebuild_local(rt);
            return;
        }
        self.flush_environment_metadata();
        match self.start_candidate(rt.handle(), None, None, None) {
            Ok(candidate) => self.publish_candidate(candidate, false, false, rt.handle()),
            Err(err) => {
                if let Some(old) = self.acp.take() {
                    old.shutdown();
                }
                self.generation += 1;
                let _ = self
                    .events
                    .send(UiEvent::BackendGeneration(self.generation));
                let _ = self.events.send(UiEvent::BackendFailed(format!("{err:#}")));
                wake(&self.waker);
            }
        }
    }

    fn profile_change_allowed(&self) -> bool {
        if !self.busy_running() {
            return true;
        }
        let _ = self.events.send(UiEvent::Notice(
            "wait for the current turn before switching profiles".to_owned(),
            crate::state::NoticeKind::Error,
        ));
        wake(&self.waker);
        false
    }

    fn provider_change_allowed(&self) -> bool {
        if !self.busy_running() {
            return true;
        }
        let _ = self.events.send(UiEvent::Notice(
            "wait for the current turn before changing providers".to_owned(),
            crate::state::NoticeKind::Error,
        ));
        wake(&self.waker);
        false
    }

    fn forward_provider(&self, command: Cmd) {
        let sent = self
            .acp
            .as_ref()
            .is_some_and(|connection| connection.send_remote(command));
        if !sent {
            let _ = self.events.send(UiEvent::Notice(
                "the active environment's broker is not connected".to_owned(),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
        }
    }

    fn provider_saved(&mut self, rt: &tokio::runtime::Runtime) {
        // Booted stays on the local worker channel. A headless broker turns
        // it into a fresh snapshot for attached windows.
        let _ = self
            .events
            .send(UiEvent::Booted(Box::new(self.cfg.clone())));
        self.rebuild_local(rt);
        self.refresh_provider_allowance(rt.handle());
    }

    /// Fetches every instance's remaining allowance in the background
    /// and publishes the map under the current connection generation.
    fn refresh_provider_allowance(&mut self, handle: &tokio::runtime::Handle) {
        let profile = self.cfg.profile();
        let secrets = self.cfg.home.secret_store();
        let targets = crate::usage::targets(&profile, Some(secrets.as_ref()));
        let epoch = self
            .usage_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let shared_epoch = self.usage_epoch.clone();
        let generation = self.generation;
        let events = self.events.clone();
        let waker = self.waker.clone();
        handle.spawn(async move {
            let allowances = crate::usage::fetch_all(targets).await;
            if shared_epoch.load(std::sync::atomic::Ordering::SeqCst) != epoch {
                return;
            }
            let event = UiEvent::ProviderAllowances(allowances);
            let _ = events.send(UiEvent::ScopedBackendEvent(generation, Box::new(event)));
            wake(&waker);
        });
    }

    fn rebuild_local(&mut self, rt: &tokio::runtime::Runtime) {
        #[cfg(feature = "embedded")]
        if self.embedded_local_active() {
            self.queued.clear();
            self.generation = 0;
            let _ = self.events.send(UiEvent::BackendGeneration(0));
            // A provider edit rebuilds the backend, not the conversation.
            // A profile switch retired the agent first, so it starts fresh.
            // An unsent draft has no agent or checkpoint yet: rebuild the
            // provider facts without materializing a session before its
            // first prompt.
            let session = self.agent.as_ref().map(|agent| agent.session().clone());
            let draft = self.agent.is_none() && self.checkpoint.is_none();
            if draft {
                self.provider = None;
                self.listing = None;
            }
            let rebuilt = if draft {
                self.resolve_provider()
            } else {
                self.resolve_backend_with(session)
            };
            match rebuilt {
                Ok(info) => {
                    let _ = self.events.send(UiEvent::BackendReady(info));
                }
                Err(err) => {
                    let _ = self.events.send(UiEvent::BackendFailed(format!("{err:#}")));
                }
            }
            self.refresh_sessions();
            wake(&self.waker);
            return;
        }
        self.restart_acp(rt);
    }

    /// Rebuilds only a local backend. Remote provider commands are forwarded
    /// before dispatch, so this legacy rebuild must not reboot a remote
    /// attachment.
    fn restart_acp(&mut self, rt: &tokio::runtime::Runtime) {
        self.flush_environment_metadata();
        if self.remote_selected() {
            let _ = self.events.send(UiEvent::Notice(
                concat!(
                    "provider settings for a remote environment are owned by its remote rhema; ",
                    "the local provider rebuild was skipped"
                )
                .to_owned(),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        let (resume, draft_seed) = match self.acp.as_ref() {
            Some(Connection::Acp(connection)) if connection.session_id().is_none() => {
                (None, connection.draft_seed())
            }
            Some(connection) => (connection.session_id(), None),
            None => (None, None),
        };
        let candidate = match self.start_candidate(rt.handle(), None, resume.clone(), draft_seed) {
            Ok(candidate) => Ok(candidate),
            // Retry a fresh session only when the agent explicitly says
            // the saved id is missing. Remaining busy, losing the network,
            // or failing the handshake must keep the current conversation.
            Err(err)
                if resume.is_some() && format!("{err:#}").contains(crate::acp::RESUME_MISSING) =>
            {
                self.start_candidate(rt.handle(), None, None, None)
                    .map_err(|_| err)
            }
            Err(err) => Err(err),
        };
        match candidate {
            Ok(candidate) => self.publish_candidate(candidate, false, false, rt.handle()),
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("ACP agent restart failed ({err:#}); keeping the current session"),
                    crate::state::NoticeKind::Error,
                ));
                wake(&self.waker);
            }
        }
    }
}

#[cfg(feature = "embedded")]
impl Worker {
    /// Drops the local session's event sources before another backend takes
    /// over. The checkpoint stays put until a local return explicitly resets
    /// or reloads it.
    fn retire_embedded_local(&mut self) {
        self.wiring.take();
        self.agent.take();
        self.queued.clear();
        self.cancel_flag = None;
        self.busy = false;
    }

    /// Starts a fresh local conversation after a remote attachment. Resolving
    /// the provider cannot reuse the old checkpoint, and SessionLoaded clears
    /// the remote transcript before any build notices or BackendReady arrive.
    fn reset_embedded_local(&mut self) -> Result<BackendInfo> {
        self.retire_embedded_local();
        self.checkpoint = None;
        self.provider = None;
        self.listing = None;
        let resolved = self.resolve_provider();
        self.allocate_checkpoint();
        let model = if resolved.is_ok() && !self.model.is_empty() {
            Some(self.model.clone())
        } else {
            None
        };
        let _ = self.events.send(UiEvent::SessionLoaded {
            rows: Vec::new(),
            checkpoint: self.checkpoint.clone(),
            cost: 0.0,
            usage: None,
            model,
            thinking: self.thinking,
            workspace: Some(self.cfg.workspace.clone()),
        });
        let info = resolved?;
        self.build_agent(None)?;
        Ok(info)
    }

    /// Pushes finished-job notices to the UI, whatever turn is
    /// running; the lines stay pending for the steering drain until a
    /// take retires them. While a turn runs, notification lines
    /// belong to the driver's steering, so only the notices land
    /// here.
    fn drain_jobs(&mut self) {
        if !self.embedded_local_active() {
            return;
        }
        let finished = self
            .wiring
            .as_ref()
            .and_then(|wiring| wiring.jobs.as_ref())
            .map(|jobs| jobs.take_finished())
            .unwrap_or_default();
        self.emit_finished_job_notices(finished);
    }

    fn emit_finished_job_notices(&self, finished: Vec<wire::JobFinished>) {
        if !self.embedded_local_active() {
            return;
        }
        for finished in finished {
            let kind = match finished.exit_code {
                Some(0) => crate::state::NoticeKind::Info,
                _ => crate::state::NoticeKind::Error,
            };
            let _ = self.events.send(UiEvent::Notice(finished.line, kind));
        }
    }

    fn next_prompt(&mut self) -> Option<(String, Vec<rhema_core::message::Image>)> {
        if self.busy {
            return None;
        }
        if self.agent.is_none() && self.build_agent(None).is_err() {
            let err = "no usable provider; open Settings → Providers".to_owned();
            let _ = self
                .events
                .send(UiEvent::Notice(err, crate::state::NoticeKind::Error));
            self.queued.clear();
            return None;
        }
        if self.queued.is_empty() {
            None
        } else {
            Some(self.queued.remove(0))
        }
    }

    fn run_turn(
        &mut self,
        rt: &tokio::runtime::Runtime,
        mut prompt: String,
        images: Vec<rhema_core::message::Image>,
    ) {
        // The idle path for finished background jobs: their
        // notification lines ride as this turn's prompt (the take
        // retires them, so the steering drain will not repeat them
        // mid-turn). While a turn runs, steering owns the lines.
        if let Some(lines) = self
            .wiring
            .as_ref()
            .and_then(|w| w.jobs.as_ref())
            .map(|jobs| jobs.take_notifications())
            .filter(|lines| !lines.is_empty())
        {
            prompt = format!("{}\n\n{}", lines.join("\n"), prompt);
        }
        self.busy = true;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let _ = self.events.send(UiEvent::TurnStart);
        let waker = self.waker.clone();
        let events = self.events.clone();
        let agent = self.agent.as_mut().expect("agent built before a turn");
        let result = rt.block_on(async {
            let mut sink = Sink {
                events,
                waker: waker.clone(),
            };
            if images.is_empty() {
                agent
                    .turn_with_cancel(prompt, &mut sink, cancel.clone())
                    .await
            } else {
                let message = rhema_core::message::Message::text_with_images(
                    rhema_core::message::Role::User,
                    prompt,
                    images,
                );
                agent
                    .turn_message_with_cancel(message, &mut sink, cancel.clone())
                    .await
            }
        });
        self.busy = false;
        self.cancel_flag = None;
        let (ok, error) = if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            (false, None)
        } else {
            match result {
                Ok(_output) => (true, None),
                Err(err) => (false, Some(format!("{err}"))),
            }
        };
        let cost = self
            .agent
            .as_ref()
            .map(|agent| agent.session().cost_usd)
            .unwrap_or(0.0);
        // Durable before the UI learns of the finish.
        self.save_session();
        let _ = self.events.send(UiEvent::TurnDone { ok, error, cost });
        self.refresh_sessions();
        wake(&self.waker);
    }

    /// Resolves the profile's active instance into a built backend.
    /// The agent build stays with the caller, which decides whether
    /// the running session carries over.
    fn resolve_provider(&mut self) -> Result<BackendInfo> {
        let profile = self.cfg.profile();
        let kind = config::profile_can_serve(&profile, Some(self.secrets().as_ref()))
            .context("no provider with usable credentials; open Settings → Providers")?;
        let secrets = self.secrets();
        let key = profile.api_key(&kind, Some(secrets.as_ref()));
        let active_instance = profile
            .instance_for_provider(&kind)
            .map(|(_, instance)| instance);
        let local_url = config::local_server_url(&profile, &kind, active_instance);
        let (base_url, api, upstream) = match active_instance {
            Some(instance) => (
                config::instance_base_url(&profile, instance),
                instance.api.as_ref().map(|api| api.as_str()),
                instance
                    .upstream
                    .as_ref()
                    .and_then(|up| up.provider_object()),
            ),
            None => (None, None, None),
        };
        let model = profile.model.clone().unwrap_or_default();
        let profile_thinking = match profile.thinking_effort() {
            ThinkingEffort::Default => ThinkingEffort::Medium,
            other => other,
        };
        let thinking = if self.thinking_explicit {
            self.thinking
        } else {
            profile_thinking
        };
        if thinking != self.thinking {
            let _ = self.events.send(UiEvent::ThinkingChanged(thinking));
        }
        let built = crate::chatgpt::build(
            &kind,
            key.as_deref(),
            Some(&local_url),
            base_url.as_deref(),
            api,
            upstream.as_ref(),
            active_instance,
            Some(secrets),
        )
        .context("cannot build the provider")?;
        self.provider = Some(Arc::new(rhema_provider::Retrying::new(built.provider)));
        self.listing = Some(built.listing);
        self.model = model.clone();
        self.thinking = thinking;
        self.pricing = None;
        self.context_window = None;
        self.reasoning_levels = Vec::new();
        self.vision = None;
        self.catalog_cards.clear();
        // Fresh knowledge, then the agent on top of it.
        if let Some(listing) = self.listing.clone() {
            let fetched = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| rt.block_on(listing.list_models()).ok());
            if let Some(cards) = fetched {
                self.catalog_cards = cards.clone();
                let card = cards.iter().find(|c| c.id == self.model).cloned();
                if let Some(card) = card {
                    self.context_window = card.input_token_limit;
                    self.vision = card.supports_vision;
                    self.reasoning_levels = card.reasoning_levels.clone();
                    self.pricing = card.pricing;
                }
            }
        }
        Ok(BackendInfo {
            kind,
            instance: profile.instance.clone(),
            model: (!model.is_empty()).then_some(model),
            vision: self.vision,
            reasoning_levels: self.reasoning_levels.clone(),
        })
    }

    /// Resolves the profile's provider into a built backend and
    /// rebuilds the agent over it, a fresh conversation.
    fn resolve_backend(&mut self) -> Result<BackendInfo> {
        self.resolve_backend_with(None)
    }

    fn resolve_backend_with(&mut self, session: Option<Session>) -> Result<BackendInfo> {
        let info = self.resolve_provider()?;
        self.build_agent(session)?;
        self.allocate_checkpoint();
        Ok(info)
    }

    fn secrets(&self) -> Arc<dyn rhema_config::secrets::SecretStore> {
        self.home.secret_store()
    }

    /// Builds the agent over the current provider and model, on the
    /// full session wiring: jobs, vision, search, decision, MCP, the
    /// environment probe, USER.md, and the subagent tool with the
    /// steering chain. `session` replaces the fresh conversation when
    /// resuming. The wiring is rebuilt whole each time, so a model
    /// switch or a resume rewires the session exactly like the TUI's
    /// own session assembly, and the previous wiring's handles drop
    /// (the old jobs stream closes, the old endpoint socket goes).
    fn build_agent(&mut self, session: Option<Session>) -> Result<()> {
        let provider = self
            .provider
            .clone()
            .context("no provider resolved; nothing to build the agent on")?;
        // The checkpoint exists before the wiring reads its tag, so
        // the jobs tag and the sticky-routing id are stable from the
        // first build.
        self.allocate_checkpoint();
        let tag = self
            .checkpoint
            .as_deref()
            .and_then(wire::tag_from_path)
            .unwrap_or_else(wire::fallback_tag);
        let (config, wiring) = wire::session_wire(wire::SessionSpec {
            provider,
            model: self.model.clone(),
            workspace: self.cfg.workspace.clone(),
            approval: Arc::new(AllowAll),
            thinking: self.thinking,
            reasoning_levels: self.reasoning_levels.clone(),
            supports_vision: self.vision,
            session_id: self.session_id(),
            tag,
            disabled_skills: self.cfg.doc.settings.skills_disabled.clone(),
            disabled_mcp: self.cfg.doc.settings.disabled_mcp_servers.clone(),
            subagent_jobs: self.cfg.doc.settings.subagent_jobs,
            profile: self.cfg.profile(),
            secrets: Some(self.secrets()),
            events: self.events.clone(),
            waker: self.waker.clone(),
        });
        let agent = match session {
            Some(session) => HostAgent::from_session(config, session)
                .context("cannot rebuild the agent over the resumed session")?,
            None => HostAgent::new(config).context("cannot build the agent")?,
        };
        self.agent = Some(agent);
        self.wiring = Some(wiring);
        Ok(())
    }

    fn session_id(&self) -> Option<String> {
        self.checkpoint
            .as_ref()
            .and_then(|path| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
    }

    /// Allocates the checkpoint path before the first turn, so a
    /// session that speaks has a home and the sticky-routing id is
    /// stable from the first request.
    fn allocate_checkpoint(&mut self) {
        if self.checkpoint.is_none() {
            self.checkpoint =
                config::next_session_path(&self.sessions_base, &self.cfg.workspace).ok();
        }
    }

    fn set_model(&mut self, qualified: String) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; the model switches after it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        let profile = self.cfg.profile().clone();
        let Some((instance, kind, bare)) = split_qualified(&profile, &qualified) else {
            let _ = self.events.send(UiEvent::Notice(
                format!("{qualified} names no logged-in instance"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        };
        if self.cfg.set_active_model(&instance, &kind, &bare).is_err() {
            let _ = self.events.send(UiEvent::Notice(
                "cannot save the model choice".into(),
                crate::state::NoticeKind::Error,
            ));
        }
        // The provider rebuild keeps the running session: the
        // conversation is the user's, the model is a dial. A draft has
        // no agent yet, so it only refreshes the provider.
        let session = self.agent.as_ref().map(|agent| agent.session().clone());
        let draft = self.agent.is_none() && self.checkpoint.is_none();
        self.provider = None;
        self.listing = None;
        let built = self.resolve_provider().and_then(|info| {
            if draft {
                Ok(info)
            } else {
                self.build_agent(session).map(|()| info)
            }
        });
        match built {
            Ok(info) => {
                // ACP publishes ModelChanged before BackendReady. Keep the
                // same order so the UI records the new scoped choice before
                // it decides whether an older saved choice needs restoring.
                let _ = self.events.send(UiEvent::ModelChanged(qualified));
                let _ = self.events.send(UiEvent::BackendReady(info));
            }
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("cannot switch to {qualified}: {err:#}"),
                    crate::state::NoticeKind::Error,
                ));
            }
        }
        wake(&self.waker);
    }

    fn set_effort(&mut self, effort: ThinkingEffort) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; the thinking effort switches after it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        let effort = effort.nearest(&self.reasoning_levels);
        let previous = self.thinking;
        let previous_explicit = self.thinking_explicit;
        let draft = self.agent.is_none() && self.checkpoint.is_none();
        self.thinking = effort;
        self.thinking_explicit = true;
        let session = self.agent.as_ref().map(|agent| agent.session().clone());
        let result = if draft {
            Ok(())
        } else {
            self.build_agent(session)
        };
        match result {
            Ok(()) => {
                let _ = self.events.send(UiEvent::ThinkingChanged(effort));
            }
            Err(err) => {
                self.thinking = previous;
                self.thinking_explicit = previous_explicit;
                let _ = self.events.send(UiEvent::Notice(
                    format!("cannot switch the thinking effort: {err:#}"),
                    crate::state::NoticeKind::Error,
                ));
            }
        }
        wake(&self.waker);
    }

    fn fetch_catalog(&mut self, rt: &tokio::runtime::Runtime) {
        let profile = self.cfg.profile().clone();
        if profile.instances.is_empty() {
            let _ = self
                .events
                .send(UiEvent::CatalogFailed("no provider is logged in".into()));
            wake(&self.waker);
            return;
        }
        let current = format!(
            "{}/{}",
            profile.instance.as_deref().unwrap_or(""),
            profile.model.as_deref().unwrap_or("")
        );
        let secrets = self.secrets();
        let mut rows: Vec<crate::state::ModelRow> = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        for (name, instance) in &profile.instances {
            let key = instance.api_key.clone().or_else(|| {
                instance
                    .secret_ref
                    .as_deref()
                    .and_then(|id| secrets.get(id).ok().flatten())
            });
            let upstream = instance
                .upstream
                .as_ref()
                .and_then(|up| up.provider_object());
            let local_url = config::local_server_url(&profile, &instance.provider, Some(instance));
            let built = crate::chatgpt::build(
                &instance.provider,
                key.as_deref(),
                Some(&local_url),
                instance.base_url.as_deref(),
                instance.api.as_ref().map(|api| api.as_str()),
                upstream.as_ref(),
                Some(instance),
                Some(Arc::clone(&secrets)),
            );
            let listing = match built {
                Ok(built) => built.listing,
                Err(err) => {
                    failures.push(format!("{name}: {err:#}"));
                    continue;
                }
            };
            match rt.block_on(listing.list_models()) {
                Ok(cards) => {
                    for card in cards {
                        let selected = current == format!("{name}/{}", card.id);
                        rows.push(crate::state::ModelRow {
                            card,
                            instance: name.clone(),
                            selected,
                        });
                    }
                }
                Err(err) => failures.push(format!("{name}: {err:#}")),
            }
        }
        rows.sort_by(|a, b| {
            (&a.instance, &a.card.display_name).cmp(&(&b.instance, &b.card.display_name))
        });
        if rows.is_empty() {
            let text = if failures.is_empty() {
                "no models came back".to_owned()
            } else {
                failures.join("; ")
            };
            let _ = self.events.send(UiEvent::CatalogFailed(text));
        } else {
            let _ = self.events.send(UiEvent::Catalog(rows));
        }
        wake(&self.waker);
    }

    fn refresh_sessions(&self) {
        let active = self.checkpoint.clone();
        let rows = config::list_sessions(&self.sessions_base)
            .into_iter()
            .map(|file| {
                let active_here = active
                    .as_ref()
                    .map(|mine| mine == &file.path)
                    .unwrap_or(false);
                crate::state::SessionRow {
                    path: file.path,
                    title: file.title.unwrap_or_else(|| "Saved session".into()),
                    saved_ms: file.saved_ms,
                    active: active_here,
                    workspace: file.workspace,
                }
            })
            .collect();
        let _ = self.events.send(UiEvent::Sessions(rows));
    }

    fn resume(&mut self, path: PathBuf) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; wait for it or cancel it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        match HostAgent::load_session_from(&path) {
            Ok(session) => {
                let cost = session.cost_usd;
                let usage = last_usage_of(&session);
                let previous_workspace = self.cfg.workspace.clone();
                if let Some(workspace) = config::session_workspace(&path) {
                    self.cfg.workspace = workspace;
                }
                self.checkpoint = Some(path.clone());
                match self.build_agent(Some(session)) {
                    Ok(()) => {
                        let rows = crate::transcript::rows_from_history(
                            self.agent.as_ref().expect("built").session(),
                        );
                        let _ = self.events.send(UiEvent::SessionLoaded {
                            rows,
                            checkpoint: Some(path),
                            cost,
                            usage,
                            model: (!self.model.is_empty()).then(|| self.model.clone()),
                            thinking: self.thinking,
                            workspace: Some(self.cfg.workspace.clone()),
                        });
                        self.refresh_sessions();
                    }
                    Err(err) => {
                        self.checkpoint = None;
                        self.cfg.workspace = previous_workspace;
                        let _ = self.events.send(UiEvent::Notice(
                            format!("resume failed: {err:#}"),
                            crate::state::NoticeKind::Error,
                        ));
                    }
                }
            }
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("cannot resume {}: {err}", path.display()),
                    crate::state::NoticeKind::Error,
                ));
            }
        }
    }

    fn new_session(&mut self) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; wait for it or cancel it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        self.retire_embedded_local();
        self.checkpoint = None;
        let _ = self.events.send(UiEvent::SessionDraft {
            workspace: self.cfg.workspace.clone(),
        });
        self.refresh_sessions();
    }

    fn new_session_in(&mut self, workspace: PathBuf) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; wait for it or cancel it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        self.cfg.workspace = workspace;
        self.new_session();
    }

    fn save_session(&mut self) {
        self.allocate_checkpoint();
        let Some(path) = self.checkpoint.clone() else {
            return;
        };
        let Some(agent) = self.agent.as_ref() else {
            return;
        };
        if agent.session().history.is_empty() {
            return;
        }
        let _ = agent.save_session_to(&path);
    }
}

/// The turn's event sink: forwards every engine event to the UI and
/// wakes its frame loop.
#[cfg(feature = "embedded")]
struct Sink {
    events: Sender<UiEvent>,
    waker: crate::state::Waker,
}

#[cfg(feature = "embedded")]
impl EventSink for Sink {
    fn emit(&mut self, event: Event<'_>) {
        let ui = match event {
            Event::StepStart { iteration } => UiEvent::StepStart { iteration },
            Event::ThinkingDelta(text) => UiEvent::ThinkingDelta(text.to_owned()),
            Event::TextDelta(text) => UiEvent::TextDelta(text.to_owned()),
            Event::ToolCallStart { id, name } => UiEvent::ToolCallStart {
                id: id.to_owned(),
                name: name.to_owned(),
                title: None,
            },
            Event::ToolCallArgsDelta { id, delta } => UiEvent::ToolCallArgsDelta {
                id: id.to_owned(),
                delta: delta.to_owned(),
            },
            Event::ToolOutputDelta { id, chunk } => UiEvent::ToolOutputDelta {
                id: id.to_owned(),
                chunk: chunk.to_owned(),
            },
            Event::ToolStatus { id, status } => UiEvent::ToolStatusNote {
                id: id.to_owned(),
                note: format!("{status:?}"),
            },
            Event::ToolResult {
                id,
                content,
                is_error,
                code,
            } => UiEvent::ToolResult {
                id: id.to_owned(),
                content: content.to_owned(),
                is_error,
                code,
            },
            Event::Usage(usage) => UiEvent::Usage(usage),
            Event::RetryWait {
                error,
                delay,
                attempt,
                total,
            } => UiEvent::RetryWait {
                error: error.to_owned(),
                delay_ms: delay.as_millis() as u64,
                attempt,
                total,
            },
            Event::StepEnd { usage, .. } => UiEvent::StepEnd { usage },
            _ => return,
        };
        let _ = self.events.send(ui);
        wake(&self.waker);
    }
}

#[cfg(feature = "embedded")]
fn last_usage_of(session: &Session) -> Option<Usage> {
    let stats = session.usage_stats.as_object()?;
    let last = stats.get("last_turn")?;
    serde_json::from_value(last.clone()).ok()
}

/// Splits a qualified `instance/model-id` pick into the instance name,
/// its kind, and the bare model id. The instance name matches as a
/// prefix (model ids carry their own slashes); the longest name wins.
/// A bare id falls back to the profile's active instance.
#[cfg(feature = "embedded")]
fn split_qualified(
    profile: &rhema_config::Profile,
    qualified: &str,
) -> Option<(String, String, String)> {
    let mut names: Vec<&String> = profile.instances.keys().collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    for name in names {
        let rest = qualified.strip_prefix(name.as_str())?;
        if let Some(bare) = rest.strip_prefix('/') {
            let kind = profile.instances.get(name)?.provider.clone();
            return Some((name.clone(), kind, bare.to_owned()));
        }
    }
    // Bare model id: the profile's active instance serves it.
    let instance = profile.instance.as_deref()?;
    let instance_profile = profile.instances.get(instance)?;
    Some((
        instance.to_owned(),
        instance_profile.provider.clone(),
        qualified.to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(name: &str) -> RemoteEnvironment {
        RemoteEnvironment {
            name: name.to_owned(),
            host: "dev@example.com".to_owned(),
            ..RemoteEnvironment::empty()
        }
    }

    #[test]
    fn environment_merge_preserves_live_metadata_when_form_fields_are_empty() {
        let mut current = environment("box");
        current.session_id = Some("live-session".to_owned());
        current.socket_path = Some("/tmp/live.sock".to_owned());
        let mut incoming = environment("box");
        incoming.host = "new@example.com".to_owned();

        let merged = merge_environments(&[current], vec![incoming]);

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].host, "new@example.com");
        assert_eq!(merged[0].session_id.as_deref(), Some("live-session"));
        assert_eq!(merged[0].socket_path.as_deref(), Some("/tmp/live.sock"));
    }

    #[test]
    fn environment_merge_uses_names_and_allows_explicit_metadata_replacement() {
        let mut current = environment("box");
        current.session_id = Some("old-session".to_owned());
        current.socket_path = Some("/tmp/old.sock".to_owned());
        let mut incoming = environment("box");
        incoming.session_id = Some("chosen-session".to_owned());
        let merged = merge_environments(&[current], vec![environment("other"), incoming]);

        assert_eq!(merged[0].name, "other");
        assert_eq!(merged[0].session_id, None);
        assert_eq!(merged[1].session_id.as_deref(), Some("chosen-session"));
        assert_eq!(merged[1].socket_path.as_deref(), Some("/tmp/old.sock"));
    }

    #[test]
    fn duplicate_environment_names_are_rejected() {
        let environments = vec![environment("box"), environment("other"), environment("box")];
        assert_eq!(duplicate_environment_name(&environments), Some("box"));
        assert_eq!(
            duplicate_environment_name(&environments[..2]),
            None,
            "distinct names are valid"
        );
    }

    #[test]
    fn duplicate_environment_destinations_are_rejected() {
        let mut other = environment("other");
        assert_eq!(
            duplicate_environment_destination(&[environment("box"), other.clone()]),
            Some("other")
        );
        other.port = Some(2222);
        assert_eq!(
            duplicate_environment_destination(&[environment("box"), other]),
            None,
            "a different SSH port is a different destination"
        );
    }

    #[test]
    fn environment_edit_preserves_live_metadata_for_non_connection_changes() {
        let mut current = environment("box");
        current.session_id = Some("live-session".to_owned());
        current.socket_path = Some("/tmp/live.sock".to_owned());
        let mut incoming = environment("box");
        incoming.icon = "pc-case".to_owned();

        let edit = edit_environment(&[current], "box", incoming).unwrap();

        assert!(!edit.reconnect);
        assert_eq!(edit.environment.icon, "pc-case");
        assert_eq!(edit.environment.session_id.as_deref(), Some("live-session"));
        assert_eq!(
            edit.environment.socket_path.as_deref(),
            Some("/tmp/live.sock")
        );
    }

    #[test]
    fn environment_edit_reconnects_for_identity_changes_without_losing_the_session() {
        let mut current = environment("box");
        current.session_id = Some("live-session".to_owned());
        let mut incoming = environment("box");
        incoming.identity_file = Some(PathBuf::from("~/.ssh/id_ed25519"));

        let edit = edit_environment(&[current], "box", incoming).unwrap();

        assert!(edit.reconnect);
        assert_eq!(edit.environment.session_id.as_deref(), Some("live-session"));
    }

    #[test]
    fn environment_edit_clears_metadata_when_the_broker_endpoint_changes() {
        let mut current = environment("box");
        current.session_id = Some("old-session".to_owned());
        current.socket_path = Some("/tmp/old.sock".to_owned());
        let mut renamed = environment("box");
        renamed.name = "new-box".to_owned();

        let edit = edit_environment(&[current.clone()], "box", renamed).unwrap();

        assert!(edit.reconnect);
        assert_eq!(edit.environment.name, "new-box");
        assert_eq!(edit.environment.session_id, None);
        assert_eq!(edit.environment.socket_path, None);

        let mut moved = environment("box");
        moved.host = "other@example.com".to_owned();
        let edit = edit_environment(&[current], "box", moved).unwrap();
        assert!(edit.reconnect);
        assert_eq!(edit.environment.session_id, None);
        assert_eq!(edit.environment.socket_path, None);
    }

    #[test]
    fn environment_edit_excludes_the_original_record_from_uniqueness_checks() {
        let mut other = environment("other");
        other.host = "other@example.com".to_owned();
        let current = vec![environment("box"), other];

        let unchanged = edit_environment(&current, "box", environment("box")).unwrap();
        assert!(!unchanged.reconnect);

        let mut duplicate_name = environment("other");
        duplicate_name.host = "new@example.com".to_owned();
        assert!(
            edit_environment(&current, "box", duplicate_name)
                .unwrap_err()
                .contains("already exists")
        );

        let mut duplicate_destination = environment("box");
        duplicate_destination.host = "other@example.com".to_owned();
        assert!(
            edit_environment(&current, "box", duplicate_destination)
                .unwrap_err()
                .contains("repeats")
        );
    }

    #[cfg(feature = "embedded")]
    mod embedded_tests {
        use super::super::*;

        fn worker(
            root: &std::path::Path,
            active: Option<String>,
            local_backend: LocalBackend,
        ) -> (Worker, std::sync::mpsc::Receiver<UiEvent>) {
            let home = rhema_config::Home::under_home(root);
            let workspace = root.join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let cfg = Cfg {
                home: home.clone(),
                doc: Default::default(),
                profile_name: String::new(),
                workspace: workspace.clone(),
            };
            let prefs = config::Prefs {
                active_environment: active,
                ..Default::default()
            };
            let (_cmd_tx, cmd_rx) = std::sync::mpsc::channel();
            let (event_tx, event_rx) = std::sync::mpsc::channel();
            (
                Worker {
                    cfg,
                    prefs: prefs.clone(),
                    local_workspace: workspace,
                    broker_socket_path: None,
                    prefs_dirty: false,
                    prefs_saved: config::Prefs::default(),
                    cmds: cmd_rx,
                    events: event_tx,
                    waker: crate::state::Waker::default(),
                    acp: None,
                    local_backend,
                    generation: 4,
                    usage_epoch: Arc::new(AtomicU64::new(0)),
                    resume_on_start: None,
                    home,
                    checkpoint: None,
                    sessions_base: root.join("sessions"),
                    agent: None,
                    provider: None,
                    listing: None,
                    pricing: None,
                    context_window: None,
                    reasoning_levels: Vec::new(),
                    vision: None,
                    catalog_cards: Vec::new(),
                    model: String::new(),
                    thinking: ThinkingEffort::Medium,
                    thinking_explicit: false,
                    cancel_flag: None,
                    queued: Vec::new(),
                    busy: false,
                    wiring: None,
                },
                event_rx,
            )
        }

        #[test]
        fn profiles_create_and_switch_through_the_worker() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, events) = worker(dir.path(), None, LocalBackend::Embedded);

            worker.add_profile("side".to_owned());
            assert!(worker.cfg.doc.settings.profiles.contains_key("side"));
            assert!(matches!(
                events.try_recv(),
                Ok(UiEvent::Booted(cfg)) if cfg.doc.settings.profiles.contains_key("side")
            ));

            worker
                .prefs
                .environment_models
                .insert(config::model_scope(None), "personal/old-model".to_owned());
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            worker.select_profile(&rt, "side".to_owned());
            assert_eq!(worker.cfg.profile_name, "side");
            assert!(worker.prefs.environment_models.is_empty());
            assert!(matches!(events.try_recv(), Ok(UiEvent::Booted(_))));
            assert!(matches!(
                events.try_recv(),
                Ok(UiEvent::BackendGeneration(_))
            ));
            assert!(matches!(events.try_recv(), Ok(UiEvent::BackendFailed(_))));

            let saved =
                rhema_config::SettingsDocument::load_from(&worker.cfg.home.config_file()).unwrap();
            assert!(
                saved
                    .rest
                    .get("last_profile_by_workspace")
                    .is_some_and(
                        |map| map.get(worker.local_workspace.to_string_lossy().as_ref())
                            == Some(&serde_json::Value::String("side".to_owned()))
                    )
            );
        }

        #[test]
        fn model_preferences_merge_without_erasing_other_scopes() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, _events) = worker(dir.path(), None, LocalBackend::Embedded);
            worker.prefs.environments =
                vec![super::environment("box"), super::environment("other")];
            worker
                .prefs
                .environment_models
                .insert(config::model_scope(Some("box")), "box/model".to_owned());
            let incoming = config::Prefs {
                environment_models: std::collections::BTreeMap::from([
                    (config::model_scope(None), "local/new".to_owned()),
                    (config::model_scope(Some("other")), "other/new".to_owned()),
                ]),
                ..Default::default()
            };

            worker.prefs_changed(incoming);

            assert_eq!(
                worker
                    .prefs
                    .environment_models
                    .get(&config::model_scope(None))
                    .map(String::as_str),
                Some("local/new")
            );
            assert_eq!(
                worker
                    .prefs
                    .environment_models
                    .get(&config::model_scope(Some("box")))
                    .map(String::as_str),
                Some("box/model")
            );
            assert_eq!(
                worker
                    .prefs
                    .environment_models
                    .get(&config::model_scope(Some("other")))
                    .map(String::as_str),
                Some("other/new")
            );
        }

        #[test]
        fn favorite_models_replace_from_ui_prefs() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, _events) = worker(dir.path(), None, LocalBackend::Embedded);
            worker.prefs.favorite_models = vec!["old/model".to_owned()];
            worker.prefs_changed(config::Prefs {
                favorite_models: vec!["zai/glm-5.3".to_owned()],
                ..Default::default()
            });
            assert_eq!(worker.prefs.favorite_models, vec!["zai/glm-5.3".to_owned()]);
            assert_eq!(
                config::load_prefs(&worker.cfg.home).favorite_models,
                vec!["zai/glm-5.3".to_owned()]
            );
        }

        #[test]
        fn session_titles_replace_from_ui_prefs() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, _events) = worker(dir.path(), None, LocalBackend::Embedded);
            worker.prefs_changed(config::Prefs {
                session_titles: std::collections::BTreeMap::from([(
                    "session.json".to_owned(),
                    "Renamed session".to_owned(),
                )]),
                ..Default::default()
            });
            assert_eq!(
                worker
                    .prefs
                    .session_titles
                    .get("session.json")
                    .map(String::as_str),
                Some("Renamed session")
            );
            assert_eq!(
                config::load_prefs(&worker.cfg.home)
                    .session_titles
                    .get("session.json")
                    .map(String::as_str),
                Some("Renamed session")
            );
        }

        #[test]
        fn chatgpt_host_id_persists_through_stale_prefs() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, _events) = worker(dir.path(), None, LocalBackend::Embedded);
            worker.prefs_changed(config::Prefs {
                chatgpt_host_id: Some("urn:uuid:host".to_owned()),
                ..Default::default()
            });
            assert_eq!(
                worker.prefs.chatgpt_host_id.as_deref(),
                Some("urn:uuid:host")
            );

            // Another window's stale clone lands without the id and must not
            // erase the value the host already recorded.
            worker.prefs_changed(config::Prefs::default());
            assert_eq!(
                worker.prefs.chatgpt_host_id.as_deref(),
                Some("urn:uuid:host")
            );
        }

        #[test]
        fn environment_renames_move_and_removals_delete_saved_models() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, _events) = worker(dir.path(), None, LocalBackend::Embedded);
            worker.prefs.environments = vec![super::environment("box")];
            worker
                .prefs
                .environment_models
                .insert(config::model_scope(None), "local/model".to_owned());
            worker
                .prefs
                .environment_models
                .insert(config::model_scope(Some("box")), "box/model".to_owned());
            let mut renamed = super::environment("box");
            renamed.name = "new-box".to_owned();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            worker.environment_edited(rt.handle(), "box".to_owned(), renamed);

            assert!(
                !worker
                    .prefs
                    .environment_models
                    .contains_key(&config::model_scope(Some("box")))
            );
            assert_eq!(
                worker
                    .prefs
                    .environment_models
                    .get(&config::model_scope(Some("new-box")))
                    .map(String::as_str),
                Some("box/model")
            );

            worker.environments_changed(rt.handle(), Vec::new());
            assert_eq!(worker.prefs.environment_models.len(), 1);
            assert_eq!(
                worker
                    .prefs
                    .environment_models
                    .get(&config::model_scope(None))
                    .map(String::as_str),
                Some("local/model")
            );
        }

        #[test]
        fn an_icon_edit_keeps_the_active_environment_without_reconnecting() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, events) =
                worker(dir.path(), Some("box".to_owned()), LocalBackend::Acp);
            worker.prefs.environments = vec![super::environment("box")];
            let mut incoming = super::environment("box");
            incoming.icon = "pc-case".to_owned();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            worker.environment_edited(rt.handle(), "box".to_owned(), incoming);

            assert_eq!(worker.prefs.active_environment.as_deref(), Some("box"));
            assert_eq!(worker.prefs.environments[0].icon, "pc-case");
            let events: Vec<UiEvent> = events.try_iter().collect();
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, UiEvent::EnvironmentsChanged(_)))
            );
            assert!(!events.iter().any(|event| matches!(
                event,
                UiEvent::EnvironmentChanged { .. } | UiEvent::EnvironmentConnecting(_)
            )));
            let saved = config::load_prefs(&worker.cfg.home);
            assert_eq!(saved.active_environment.as_deref(), Some("box"));
            assert_eq!(saved.environments[0].icon, "pc-case");
        }

        #[test]
        fn a_local_provider_rebuild_keeps_the_embedded_conversation() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, events) = worker(dir.path(), None, LocalBackend::Embedded);
            let mut profile = rhema_config::Profile::default();
            profile.instances.insert(
                "Local".to_owned(),
                rhema_config::ProviderInstance {
                    provider: "llama-cpp".to_owned(),
                    api_key: None,
                    secret_ref: None,
                    base_url: Some("http://127.0.0.1:9".to_owned()),
                    api: None,
                    upstream: None,
                },
            );
            profile.provider = Some("llama-cpp".to_owned());
            profile.instance = Some("Local".to_owned());
            profile.model = Some("test-model".to_owned());
            worker.cfg.profile_name = "personal".to_owned();
            worker
                .cfg
                .doc
                .settings
                .profiles
                .insert("personal".to_owned(), profile);

            let session = Session {
                history: vec![rhema_core::message::Message::text(
                    rhema_core::message::Role::User,
                    "keep this turn",
                )],
                ..Session::default()
            };
            let info = worker
                .resolve_backend_with(Some(session))
                .expect("the local provider resolves");
            assert!(info.model.is_some());
            let checkpoint = worker.checkpoint.clone();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            worker.rebuild_local(&rt);
            let rebuilt = worker.agent.as_ref().expect("the agent rebuilt");
            assert_eq!(
                rebuilt.session().history.len(),
                1,
                "the provider rebuild keeps the conversation"
            );
            assert_eq!(worker.checkpoint, checkpoint);
            let events: Vec<UiEvent> = events.try_iter().collect();
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, UiEvent::BackendReady(_)))
            );
        }

        #[test]
        fn local_remote_local_embedded_return_uses_a_fresh_checkpoint() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, events) =
                worker(dir.path(), Some("box".to_owned()), LocalBackend::Embedded);
            let old_checkpoint = worker.sessions_base.join("workspace/old-session.json");
            std::fs::create_dir_all(old_checkpoint.parent().unwrap()).unwrap();
            let old_session = Session {
                history: vec![rhema_core::message::Message::text(
                    rhema_core::message::Role::User,
                    "existing local history",
                )],
                ..Session::default()
            };
            let old_bytes = serde_json::to_vec_pretty(&old_session).unwrap();
            std::fs::write(&old_checkpoint, &old_bytes).unwrap();
            worker.checkpoint = Some(old_checkpoint.clone());

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            worker.select_environment(rt.handle(), None);

            assert_eq!(worker.prefs.active_environment, None);
            assert_eq!(worker.local_backend, LocalBackend::Embedded);
            let new_checkpoint = worker.checkpoint.clone().unwrap();
            assert_ne!(new_checkpoint, old_checkpoint);
            assert_eq!(std::fs::read(&old_checkpoint).unwrap(), old_bytes);
            assert!(worker.agent.is_none());

            let events: Vec<UiEvent> = events.try_iter().collect();
            let environment_index = events
                .iter()
                .position(|event| matches!(event, UiEvent::EnvironmentChanged { active: None, .. }))
                .unwrap();
            let loaded_index = events
                .iter()
                .position(|event| matches!(event, UiEvent::SessionLoaded { .. }))
                .unwrap();
            let terminal_index = events
                .iter()
                .position(|event| {
                    matches!(event, UiEvent::BackendReady(_) | UiEvent::BackendFailed(_))
                })
                .unwrap();
            let connecting_false_index = events
                .iter()
                .position(|event| matches!(event, UiEvent::EnvironmentConnecting(false)))
                .unwrap();
            assert!(
                environment_index < loaded_index
                    && loaded_index < terminal_index
                    && terminal_index < connecting_false_index
            );
            match &events[loaded_index] {
                UiEvent::SessionLoaded {
                    rows,
                    checkpoint,
                    cost,
                    usage,
                    ..
                } => {
                    assert!(rows.is_empty());
                    assert_eq!(checkpoint, &worker.checkpoint);
                    assert_eq!(*cost, 0.0);
                    assert!(usage.is_none());
                }
                _ => unreachable!(),
            }
            let mut state = crate::state::BackendState::new(
                worker.cfg.clone(),
                config::Prefs {
                    active_environment: Some("box".to_owned()),
                    ..Default::default()
                },
            );
            state
                .rows
                .push(crate::state::Row::Automatic("remote row".into()));
            state.live = Some(Default::default());
            state.running = true;
            state.awaiting_turn = true;
            state.queued.push(crate::state::QueuedPrompt {
                prompt: "remote prompt".into(),
                sent: Vec::new(),
            });
            for event in events[..=loaded_index].iter().cloned() {
                crate::reduce::apply_event(&mut state, event);
            }
            assert!(state.rows.is_empty());
            assert!(state.live.is_none());
            assert!(!state.running);
            assert!(!state.awaiting_turn);
            assert!(state.queued.is_empty());
            assert_eq!(state.checkpoint, worker.checkpoint);
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, UiEvent::EnvironmentFailed { .. }))
            );
        }

        #[test]
        fn a_submit_from_an_old_generation_never_reaches_the_new_backend() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, events) = worker(dir.path(), None, LocalBackend::Embedded);
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            worker.dispatch(
                &rt,
                Cmd::Submit {
                    prompt: "queued during the switch".into(),
                    images: Vec::new(),
                    session: None,
                    generation: Some(worker.generation - 1),
                },
            );

            assert!(worker.queued.is_empty());
            let stale_generation = worker.generation - 1;
            let UiEvent::ScopedBackendEvent(generation, event) = events.try_recv().unwrap() else {
                panic!("expected a generation-scoped refusal");
            };
            assert_eq!(generation, stale_generation);
            let UiEvent::PromptFailed { prompt, error } = *event else {
                panic!("expected a prompt refusal");
            };
            assert_eq!(prompt, "queued during the switch");
            assert!(error.contains("environment changed"));
        }

        #[test]
        fn finished_embedded_jobs_are_not_emitted_for_a_remote_generation() {
            let dir = tempfile::tempdir().unwrap();
            let (mut worker, events) =
                worker(dir.path(), Some("box".to_owned()), LocalBackend::Embedded);
            let finished = wire::JobFinished {
                id: "job-1".to_owned(),
                command: "cargo test".to_owned(),
                exit_code: Some(0),
                line: "local job finished".to_owned(),
            };

            worker.emit_finished_job_notices(vec![finished.clone()]);
            assert!(events.try_recv().is_err());

            worker.prefs.active_environment = None;
            worker.emit_finished_job_notices(vec![finished]);
            assert!(matches!(
                events.try_recv(),
                Ok(UiEvent::Notice(line, crate::state::NoticeKind::Info))
                    if line == "local job finished"
            ));
        }
    }
}
