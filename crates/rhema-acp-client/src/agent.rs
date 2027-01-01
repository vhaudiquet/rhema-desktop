//! The worker thread: owns the ACP connection and its tokio runtime,
//! drains the command channel, streams `UiEvent`s back over a plain
//! mpsc channel, and wakes the UI thread per event. The UI never
//! blocks on the worker and the worker never touches the UI's state.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::Sender;

use crate::config;
use crate::config::Cfg;
use crate::remote::RemoteEnvironment;
use crate::state::{Cmd, UiEvent, wake};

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
    /// The last desktop snapshot applied, so repeated unchanged entries do
    /// not clobber newer values this worker or another window wrote.
    prefs_from_ui: config::Prefs,
    cmds: std::sync::mpsc::Receiver<Cmd>,
    events: Sender<UiEvent>,
    waker: crate::state::Waker,
    /// The active connection: the local ACP backend or a remote
    /// environment attachment, once the handshake has succeeded.
    acp: Option<Connection>,
    /// Monotonic id for ACP candidates; the UI accepts only the latest
    /// published generation.
    generation: u64,
    /// Bumped for each allowance fetch and environment change; a task
    /// whose epoch is stale drops its result.
    usage_epoch: Arc<AtomicU64>,
    /// A saved session restored by a newly started headless broker.
    resume_on_start: Option<String>,
    /// A remote attach that runs off the command thread. Its result lands
    /// through `poll_attach`; a newer selection retires it by generation.
    attach: Option<AttachAttempt>,
}

/// One remote attach in flight. The worker keeps the receiver; the attach
/// thread returns the whole `remote::connect` outcome on it. A superseded
/// attempt's receiver is dropped, and its connection — when it ever lands —
/// cleans up through `RemoteConnection`'s `Drop`.
struct AttachAttempt {
    target: String,
    /// The candidate generation this attach would publish. `poll_attach`
    /// publishes only while it is still newer than the live generation.
    generation: u64,
    rx: std::sync::mpsc::Receiver<crate::remote::AttachResult>,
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
    // Later saves merge only fields that changed since the previous save,
    // so another window's concurrent preferences survive.
    let prefs_saved = prefs.clone();
    let prefs_from_ui = prefs.clone();
    let worker = Worker {
        cmds: cmd_rx,
        events: event_tx.clone(),
        waker: waker.clone(),
        acp: None,
        generation: 0,
        usage_epoch: Arc::new(AtomicU64::new(0)),
        resume_on_start,
        attach: None,
        prefs,
        local_workspace,
        broker_socket_path: None,
        prefs_dirty: false,
        prefs_saved,
        prefs_from_ui,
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

/// Applies only entries this desktop snapshot added, changed, or removed.
fn diff_string_map(
    before: &std::collections::BTreeMap<String, String>,
    incoming: &std::collections::BTreeMap<String, String>,
    current: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    let mut merged = current.clone();
    for (key, value) in incoming {
        if before.get(key) != Some(value) {
            merged.insert(key.clone(), value.clone());
        }
    }
    for key in before.keys() {
        if !incoming.contains_key(key) && merged.get(key) == before.get(key) {
            merged.remove(key);
        }
    }
    merged
}

/// Applies only membership changes this desktop snapshot made.
fn diff_string_list(before: &[String], incoming: &[String], current: &[String]) -> Vec<String> {
    let mut merged = current.to_vec();
    for added in incoming {
        if !before.contains(added) && !merged.contains(added) {
            merged.push(added.clone());
        }
    }
    merged.retain(|entry| !before.contains(entry) || incoming.contains(entry));
    merged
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
        files: Vec<crate::state::PromptFile>,
        prompt_id: u64,
    ) {
        match self {
            Self::Acp(connection) => {
                connection.submit_in_with_id(session, prompt, images, files, prompt_id)
            }
            Self::Remote(connection) => {
                connection.submit(session, prompt, images, files, prompt_id)
            }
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
    fn run(mut self) {
        // The ACP connection and the agent's own turn tasks share the runtime.
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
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

        // A saved remote environment attaches through the window's startup
        // refresh: SelectEnvironment carries the same connecting state and
        // retry ladder as the Refresh connection action. Connecting here too
        // would attach twice and reset the window after its first snapshot.
        if !self.remote_selected() {
            match self.start_acp(rt.handle()) {
                Ok(()) => {}
                Err(err) => {
                    let _ = self.events.send(UiEvent::BackendFailed(format!(
                        "the ACP agent cannot start ({err:#})"
                    )));
                }
            }
        }
        self.command_loop(&rt);
    }

    /// Drains commands until the UI disconnects. Live remote metadata is
    /// checkpointed after every command and idle tick, and once more at exit.
    fn command_loop(&mut self, rt: &tokio::runtime::Runtime) {
        loop {
            self.poll_attach(rt);
            match self.cmds.recv_timeout(crate::state::IDLE_TICK) {
                Ok(cmd) => self.dispatch(rt, cmd),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.flush_environment_metadata();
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
            prompt_id,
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
                    id: *prompt_id,
                }),
            ));
            wake(&self.waker);
            return;
        }
        // Environment commands precede the ACP dispatch. In particular,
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
            Cmd::SetDefaultModel(qualified) => {
                self.set_default_model(qualified);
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
        self.dispatch_acp(rt, cmd);
    }

    /// A command on the ACP backend: forward it. The agent parks
    /// prompts, and the UI renders their bubbles below the live answer.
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
                | Cmd::SetDefaultModel(_)
                | Cmd::Capabilities(_) => {
                    unreachable!(
                        "provider, profile, capability, and default model commands are handled before ACP dispatch"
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
                files,
                prompt_id,
                ..
            } => acp.submit(session, prompt, images, files, prompt_id),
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
            | Cmd::SetDefaultModel(_)
            | Cmd::Capabilities(_) => {
                unreachable!(
                    "provider, profile, capability, and default model commands are handled before ACP dispatch"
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

    /// Whether a turn is live: the connection's Running/Idle mirror.
    fn busy_running(&self) -> bool {
        self.acp.as_ref().is_some_and(Connection::is_busy)
    }

    fn remote_selected(&self) -> bool {
        self.prefs.active_environment.is_some()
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
                    handle,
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
                    self.cfg.default_model(),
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

    /// Retries a fresh agent only when the agent explicitly says the saved
    /// session id is missing. Other failures keep reporting as before.
    fn start_candidate_or_fresh(
        &mut self,
        handle: &tokio::runtime::Handle,
        target: Option<String>,
        resume_on_start: Option<String>,
        draft_seed: Option<crate::acp::DraftSeed>,
    ) -> std::result::Result<AcpCandidate, anyhow::Error> {
        match self.start_candidate(handle, target.clone(), resume_on_start.clone(), draft_seed) {
            Err(err)
                if resume_on_start.is_some()
                    && format!("{err:#}").contains(crate::acp::RESUME_MISSING) =>
            {
                self.start_candidate(handle, target, None, None)
            }
            other => other,
        }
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
        let candidate = self.start_candidate_or_fresh(handle, target, resume, None)?;
        self.publish_candidate(candidate, true, false, handle);
        Ok(())
    }

    /// Attempts a user-selected target without disturbing the current ACP.
    fn select_environment(&mut self, handle: &tokio::runtime::Handle, target: Option<String>) {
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
        let environment = match self.target_environment(&target) {
            Ok(environment) => environment,
            Err(err) => {
                self.environment_switch_failed(target, err);
                return;
            }
        };
        let Some(environment) = environment else {
            // The local candidate starts and handshakes inline. The
            // handshake is bounded and never dials a network, so the
            // command thread only ever waits briefly here.
            match self.start_candidate_or_fresh(handle, target.clone(), None, None) {
                Ok(candidate) => {
                    // The old connection remained live during the candidate
                    // handshake. Capture its latest id once more before
                    // replacing it.
                    self.flush_environment_metadata();
                    self.publish_candidate(candidate, true, true, handle);
                }
                Err(err) => self.environment_switch_failed(target, err),
            }
            return;
        };
        // A remote attach dials, uploads, and forwards — minutes offline —
        // so it runs on its own thread. The command thread stays free: the
        // next environment command supersedes this attempt immediately
        // instead of queueing behind a dead dial, and the dial in flight
        // retires into `poll_attach`'s generation fence.
        let generation = self.generation + 1;
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let thread_environment = environment;
        let thread_handle = handle.clone();
        let thread_events = self.events.clone();
        let thread_waker = self.waker.clone();
        let spawned = std::thread::Builder::new()
            .name("rhema-attach".into())
            .spawn(move || {
                let result = crate::remote::connect(
                    &thread_handle,
                    &thread_environment,
                    thread_events,
                    thread_waker,
                    generation,
                );
                // A superseded attempt's receiver is already gone; the
                // connection then drops here and closes its forward.
                let _ = done_tx.send(result);
            });
        match spawned {
            Ok(_thread) => {
                self.attach = Some(AttachAttempt {
                    target: target.expect("a remote target names its environment"),
                    generation,
                    rx: done_rx,
                });
            }
            Err(err) => self.environment_switch_failed(
                target,
                anyhow::Error::new(err).context("cannot start the attach"),
            ),
        }
    }

    /// Reports a failed environment switch: the error notice, the cleared
    /// connecting state, and the failed-target event the window retries on.
    fn environment_switch_failed(&mut self, target: Option<String>, err: anyhow::Error) {
        let _ = self.events.send(UiEvent::EnvironmentFailed {
            target,
            error: format!("{err:#}"),
        });
        let _ = self.events.send(UiEvent::EnvironmentConnecting(false));
        wake(&self.waker);
    }

    /// Collects a finished remote attach. Runs every command-loop tick, so
    /// the attach never owns the command thread and a superseded outcome
    /// never publishes over a newer selection.
    fn poll_attach(&mut self, rt: &tokio::runtime::Runtime) {
        let Some(attach) = self.attach.take() else {
            return;
        };
        let current = attach.generation > self.generation;
        match attach.rx.try_recv() {
            Ok(Ok((connection, socket_path, workspace_home))) => {
                if !current {
                    // A newer selection won. Dropping the connection closes
                    // only the local forward; the remote broker stays for
                    // the next attach to that environment to reuse.
                    return;
                }
                self.flush_environment_metadata();
                self.publish_candidate(
                    AcpCandidate {
                        acp: Connection::Remote(connection),
                        active: Some(attach.target),
                        workspace: workspace_home.clone(),
                        workspace_home,
                        socket_path: Some(socket_path),
                        generation: attach.generation,
                    },
                    true,
                    true,
                    rt.handle(),
                );
            }
            Ok(Err(err)) => {
                if current {
                    self.environment_switch_failed(Some(attach.target), err);
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // Still dialing; check again next tick.
                self.attach = Some(attach);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // The attach thread panicked. A superseded attempt stays
                // quiet; the current one reports like any other failure.
                if current {
                    self.environment_switch_failed(
                        Some(attach.target),
                        anyhow::anyhow!("the attach stopped unexpectedly"),
                    );
                }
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
        let before_ui = std::mem::take(&mut self.prefs_from_ui);
        let prefs_before = self.prefs.clone();
        self.prefs.appearance = incoming.appearance;
        self.prefs.colors = incoming.colors.clone();
        self.prefs.sidebar_open = incoming.sidebar_open;
        self.prefs.collapsed_workspaces = diff_string_list(
            &before_ui.collapsed_workspaces,
            &incoming.collapsed_workspaces,
            &self.prefs.collapsed_workspaces,
        );
        self.prefs.show_older_workspaces = diff_string_list(
            &before_ui.show_older_workspaces,
            &incoming.show_older_workspaces,
            &self.prefs.show_older_workspaces,
        );
        self.prefs.window_size = incoming.window_size;
        self.prefs.content_font = incoming.content_font.clone();
        self.prefs.content_size = incoming.content_size;
        self.prefs.favorite_models = diff_string_list(
            &before_ui.favorite_models,
            &incoming.favorite_models,
            &self.prefs.favorite_models,
        );
        self.prefs.session_titles = diff_string_map(
            &before_ui.session_titles,
            &incoming.session_titles,
            &self.prefs.session_titles,
        );
        self.prefs.archived_sessions = diff_string_list(
            &before_ui.archived_sessions,
            &incoming.archived_sessions,
            &self.prefs.archived_sessions,
        );
        self.prefs.chatgpt_host_id = incoming
            .chatgpt_host_id
            .clone()
            .or(self.prefs.chatgpt_host_id.take());
        self.prefs.environment_models = diff_string_map(
            &before_ui.environment_models,
            &incoming.environment_models,
            &self.prefs.environment_models,
        );
        config::retain_model_scopes(&mut self.prefs);
        self.prefs_from_ui = incoming;
        if self.prefs != prefs_before {
            self.prefs_dirty = true;
            self.save_prefs();
        }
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

    /// Saves the default model for new conversations in the active
    /// environment. The open conversation keeps its model.
    fn set_default_model(&mut self, qualified: String) {
        if self.remote_selected() {
            self.forward_provider(Cmd::SetDefaultModel(qualified));
            return;
        }
        let qualified = qualified.strip_prefix('/').unwrap_or(&qualified).to_owned();
        let profile = self.cfg.profile().clone();
        let Some((instance, kind, bare)) = split_qualified(&profile, &qualified) else {
            let _ = self.events.send(UiEvent::Notice(
                format!("{qualified} names no logged-in instance"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        };
        if let Err(err) = self
            .cfg
            .set_default_model(instance.as_deref(), &kind, &bare)
        {
            let _ = self.events.send(UiEvent::Notice(
                format!("cannot save the default model: {err:#}"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        }
        let namespace = instance
            .as_deref()
            .map(config::normalize_instance_name)
            .unwrap_or_else(|| kind.clone());
        let qualified = format!("{namespace}/{bare}");
        let _ = self
            .events
            .send(UiEvent::Booted(Box::new(self.cfg.clone())));
        match self.acp.as_ref() {
            Some(Connection::Acp(connection)) => {
                connection.set_default_model(Some(qualified));
            }
            Some(Connection::Remote(_)) | None => {}
        }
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
        let candidate = self.start_candidate_or_fresh(rt.handle(), None, resume, draft_seed);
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

/// Splits a qualified `instance/model-id` pick into the instance name,
/// its kind, and the bare model id. The instance name matches as a
/// prefix (model ids carry their own slashes); the longest name wins.
/// A bare id falls back to the profile's active instance.
fn split_qualified(
    profile: &rhema_config::Profile,
    qualified: &str,
) -> Option<(Option<String>, String, String)> {
    let mut names: Vec<(&String, String)> = profile
        .instances
        .keys()
        .map(|name| (name, config::normalize_instance_name(name)))
        .collect();
    names.sort_by_key(|(name, namespace)| std::cmp::Reverse(name.len().max(namespace.len())));
    for (name, namespace) in names {
        for prefix in [namespace.as_str(), name.as_str()] {
            if prefix.is_empty() {
                continue;
            }
            if let Some(rest) = qualified.strip_prefix(prefix)
                && let Some(bare) = rest.strip_prefix('/')
            {
                let kind = profile.instances.get(name)?.provider.clone();
                return Some((Some(name.clone()), kind, bare.to_owned()));
            }
        }
    }
    if let Some((namespace, bare)) = qualified.split_once('/') {
        // An environment-only backend is addressed by its provider kind.
        if rhema_config::provider_info(namespace).is_some() {
            let instance = profile
                .instance_for_provider(namespace)
                .map(|(name, _)| name.to_owned());
            return Some((instance, namespace.to_owned(), bare.to_owned()));
        }
        return None;
    }
    // Bare model id: the profile's active instance or provider serves it.
    if let Some(instance) = profile.instance.as_deref()
        && let Some(entry) = profile.instances.get(instance)
    {
        return Some((
            Some(instance.to_owned()),
            entry.provider.clone(),
            qualified.to_owned(),
        ));
    }
    let kind = profile.provider_name()?;
    let instance = profile
        .instance_for_provider(&kind)
        .map(|(name, _)| name.to_owned());
    Some((instance, kind, qualified.to_owned()))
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
    fn qualified_model_picks_resolve_normalized_instance_names() {
        let mut profile = rhema_config::Profile::default();
        profile.instances.insert(
            "OpenCode Go".to_owned(),
            rhema_config::ProviderInstance {
                provider: "opencode".to_owned(),
                api_key: None,
                secret_ref: None,
                base_url: None,
                api: None,
                upstream: None,
            },
        );
        assert_eq!(
            split_qualified(&profile, "opencode-go/kimi-k3"),
            Some((
                Some("OpenCode Go".to_owned()),
                "opencode".to_owned(),
                "kimi-k3".to_owned()
            ))
        );
        assert_eq!(
            split_qualified(&profile, "opencode/kimi-k3"),
            Some((
                Some("OpenCode Go".to_owned()),
                "opencode".to_owned(),
                "kimi-k3".to_owned()
            ))
        );
        let env_only = rhema_config::Profile {
            provider: Some("anthropic".to_owned()),
            ..rhema_config::Profile::default()
        };
        assert_eq!(
            split_qualified(&env_only, "anthropic/claude-sonnet"),
            Some((None, "anthropic".to_owned(), "claude-sonnet".to_owned()))
        );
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
}
