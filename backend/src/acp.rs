//! The ACP backend: the desktop drives a `rhema acp` subprocess as an
//! ACP client, over protocol v2. The agent owns the session store, the
//! providers, and the turn engine; the desktop renders what the wire
//! carries. The same client attaches over SSH to an agent on another
//! machine, and the remote process outlives the window.
//!
//! The contract is protocol v2's: `session/prompt` answers as soon as
//! the agent accepts the message, the turn streams entirely through
//! `session/update` (state flips, message chunks, tool calls, usage).
//! Rhema's negotiated steering marker splits generations; without it,
//! the desktop parks prompts locally until each Idle. The session surface is
//! `session/list` for the sidebar, `session/resume` for restore (the
//! agent replays the history as updates), and `session/new` with the
//! config selects carrying the model choices.
//!
//! `RHEMA_DESKTOP_ACP_COMMAND` overrides the binary (default `rhema` on
//! the PATH) and `RHEMA_DESKTOP_ACP_ARGS` the argument string.
//!
//! Permission requests are answered on the wire without a desktop
//! dialog. Active-session requests select the agent's allow option;
//! stale-session requests are rejected.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::{MaybeUndefined, ProtocolVersion};
use agent_client_protocol::v2::ConnectionTo;
use agent_client_protocol::v2::schema::{
    AuthStatusRequest, CancelSessionNotification, CancelledPermissionOutcome, ContentBlock,
    ImageContent, Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, NewSessionRequest, NewSessionResponse, Notice, NoticeSeverity,
    PermissionOptionKind, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ResumeSessionRequest, ResumeSessionResponse,
    SelectedPermissionOutcome, SessionConfigId, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionValue, SessionConfigSelect, SessionConfigSelectOption,
    SessionConfigSelectOptions, SessionConfigValueId, SessionId, SessionInfo, SessionStatusRequest,
    SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StateUpdate,
    StopReason, TextContent, ToolCallContent, ToolCallStatus, ToolCallUpdate,
    UpdateSessionNotification,
};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Client, ConnectTo, Error as AcpError, ErrorCode as AcpErrorCode,
};
use anyhow::Result;
use rhema_core::output::Usage;
use rhema_core::request::ThinkingEffort;
use rhema_provider::ModelCard;

use crate::state::wake;
use crate::state::{
    LiveActivity, LiveJob, LiveSubagent, ModelRow, NoticeKind, Row, SessionRow, ToolRow, UiEvent,
};

/// Seconds the handshake gets before the spawn gives up.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// A close acknowledges the transport after its SSH forward has dropped.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Live rows refresh once a second. Their ages advance on the desktop's
/// own clock between snapshots, so a remote agent's clock is irrelevant.
const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// A status read is local bookkeeping on the agent. Never let an
/// unresponsive agent hold Cancel, prompts, or session commands hostage.
const STATUS_POLL_TIMEOUT: Duration = Duration::from_secs(2);

/// The subprocess to spawn: the command path and its arguments. The
/// argument string splits on whitespace; quoting is not supported, the
/// two defaults need none. A named profile appends `--profile` unless
/// the argument string already names one.
fn command_line(profile: Option<&str>) -> (PathBuf, Vec<String>) {
    let command = std::env::var("RHEMA_DESKTOP_ACP_COMMAND").unwrap_or_else(|_| "rhema".to_owned());
    let mut args: Vec<String> = std::env::var("RHEMA_DESKTOP_ACP_ARGS")
        .unwrap_or_else(|_| "acp --protocol v2".to_owned())
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if let Some(profile) = profile.map(str::trim).filter(|profile| !profile.is_empty())
        && !args.iter().any(|arg| arg == "--profile")
    {
        args.push("--profile".to_owned());
        args.push(profile.to_owned());
    }
    (PathBuf::from(command), args)
}

/// The worker-side commands the handle forwards into the connection.
enum Cmd {
    Submit {
        session: String,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        prompt_id: u64,
    },
    Cancel(String),
    Resume(String),
    NewSession,
    NewSessionIn(PathBuf),
    SetModel {
        session: Option<String>,
        value: String,
    },
    SetEffort {
        session: Option<String>,
        effort: ThinkingEffort,
    },
    Catalog {
        session: Option<String>,
    },
    List,
    Mcp {
        session: Option<String>,
        command: crate::mcp::Command,
    },
    /// An Idle closed a prompt on an agent without the steering extension.
    PromptSettled(String),
    Shutdown,
}

/// The choices a rebuilt connection restores for an unsent draft: the
/// model and effort the user picked before its first prompt created a
/// session. A handshake exits in draft mode instead of replacing it
/// with a fresh empty session.
#[derive(Clone, Debug, Default)]
pub struct DraftSeed {
    /// A model explicitly picked for this draft only. A draft without
    /// one follows the default model for new sessions.
    pub draft_model: Option<String>,
    pub pending_effort: Option<ThinkingEffort>,
}

/// One open session's connection-side state. The window keeps the
/// displayed transcript; the connection keeps the protocol facts an
/// event needs to reduce into that session's view.
#[derive(Default)]
struct SessionCore {
    /// The session's directory, the workspace new sessions reuse.
    workspace: Option<PathBuf>,
    /// The model select's current value, `instance/model`.
    model: Option<String>,
    /// The session's config selects; the picker reads the model one.
    options: Vec<SessionConfigOption>,
    /// The last cost the agent reported, cumulative for the session.
    cost: f64,
    /// Whether Running opened a turn that Idle still needs to close.
    turn_open: bool,
    /// Whether that open turn came from a job or subagent notification.
    turn_automatic: bool,
    /// Accepted prompts that joined this Running/Idle pair by steering.
    turn_steered: usize,
    /// Accepted prompts not yet closed, including parked prompts.
    accepted: usize,
    /// Whether the last published live snapshot had rows to clear.
    live_visible: bool,
    /// The last user or agent message write, in milliseconds since the
    /// epoch. List refreshes keep a session's older date until one lands.
    write_ms: u64,
}

impl SessionCore {
    fn busy(&self) -> bool {
        self.turn_open || self.accepted > 0
    }
}

/// The mutable half of the connection's state, behind the shared
/// mutex: the open sessions, the selected one, and the replay buffer a
/// resume fills.
#[derive(Default)]
struct Core {
    /// Every open session, keyed by the agent's session id.
    sessions: std::collections::HashMap<String, SessionCore>,
    /// The session-wide commands target when they carry no id of their
    /// own. Switching sessions in the window updates this.
    selected: Option<String>,
    /// The selected session's directory. New sessions use this after a
    /// resume, before falling back to the connection's original default.
    current_workspace: Option<PathBuf>,
    /// Every listed session's own directory, keyed by its opaque id.
    session_workspaces: std::collections::HashMap<String, PathBuf>,
    /// The saved timestamp last emitted per session id. Resuming a
    /// session can rewrite its file, so the list alone must not move
    /// its sidebar date.
    session_saved_ms: std::collections::HashMap<String, u64>,
    /// Rows a `session/resume` replay accumulates, sent once the
    /// response lands (it carries the selects).
    replay: Option<Vec<Row>>,
    /// The session those buffered notifications belong to. Updates from
    /// other sessions keep flowing to their own views during the resume.
    replay_session: Option<String>,
    /// Protocol message id to replay row. Chunks with one id concatenate;
    /// different ids stay distinct even when their roles match.
    replay_messages: std::collections::HashMap<String, usize>,
    /// Tool call id to its replay row, so a result finds its call without
    /// scanning the whole transcript.
    replay_tools: std::collections::HashMap<String, usize>,
    /// User prompts accepted in the replayed journal and not yet closed.
    replay_accepted: usize,
    /// The agent advertised session/status during initialize.
    status_supported: bool,
    /// The agent advertised image content in session/prompt.
    images_supported: bool,
    /// Negotiated Rhema extensions. Missing metadata leaves both false.
    steering_supported: bool,
    mcp_supported: bool,
    /// MCP requests are concurrent; only the newest response may render.
    mcp_next_id: u64,
    mcp_applied_id: u64,
    /// Catalog refreshes are concurrent; only the newest response may render.
    catalog_next_id: u64,
    catalog_applied_id: u64,
    /// Prompts submitted from a draft that still has no agent session.
    draft_accepted: usize,
    /// The session created for the current draft; empty-id follow-up
    /// prompts may target it, but not a session the user switched to.
    draft_session: Option<String>,
    /// The default model for new sessions, set from Settings → Models.
    /// Existing sessions keep their own models.
    default_model: Option<String>,
    /// A model explicitly picked in the status bar while the window
    /// shows a draft with no session yet. Applies to that draft only.
    draft_model: Option<String>,
    /// A thinking effort chosen while the window shows a draft, applied
    /// when the draft's first prompt creates its session.
    pending_effort: Option<ThinkingEffort>,
    /// Bumped whenever the user selects another session or starts a draft.
    /// A first prompt that finishes session/new after that must not pull
    /// the view back to the session it created.
    selection_epoch: u64,
}

impl Core {
    /// The model a draft's first session will use: an explicit draft
    /// pick, otherwise the default for new sessions.
    fn draft_model_choice(&self) -> Option<&str> {
        self.draft_model
            .as_deref()
            .or(self.default_model.as_deref())
    }

    fn replaying(&self, session: &str) -> bool {
        self.replay.is_some() && self.replay_session.as_deref() == Some(session)
    }

    fn session_mut(&mut self, session: &str) -> &mut SessionCore {
        self.sessions.entry(session.to_owned()).or_default()
    }

    fn any_busy(&self) -> bool {
        self.draft_accepted > 0 || self.sessions.values().any(SessionCore::busy)
    }

    /// An open session any catalog request can use while the window shows
    /// a draft with no session of its own.
    fn catalog_session(&self) -> Option<String> {
        self.selected
            .clone()
            .filter(|id| self.sessions.contains_key(id))
            .or_else(|| self.sessions.keys().next().cloned())
    }
}

/// Candidate connections buffer their events until the worker accepts
/// them. Retiring a connection closes this gate before its shutdown.
struct Gate {
    active: bool,
    pending: Vec<UiEvent>,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            active: true,
            pending: Vec::new(),
        }
    }
}

/// Everything the handlers share: the UI feed and the mutable core.
struct Shared {
    /// Whether any session has a live turn or accepted prompt. The
    /// worker reads it to gate the actions that refuse mid-turn.
    busy: Arc<AtomicBool>,
    /// Zero means an unscoped test connection.
    generation: u64,
    gate: Mutex<Gate>,
    events: Sender<UiEvent>,
    waker: crate::state::Waker,
    cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    workspace: PathBuf,
    core: Mutex<Core>,
}

impl Shared {
    fn core(&self) -> std::sync::MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The selected session's directory, or the connection's default
    /// before any session has loaded. New conversations stay in the
    /// project the window is looking at.
    fn workspace(&self) -> PathBuf {
        let core = self.core();
        core.selected
            .as_ref()
            .and_then(|id| core.sessions.get(id))
            .and_then(|session| session.workspace.clone())
            .or_else(|| core.current_workspace.clone())
            .unwrap_or_else(|| self.workspace.clone())
    }

    fn set_workspace(&self, workspace: PathBuf) {
        self.core().current_workspace = Some(workspace);
    }

    fn session_workspace(&self, id: &str) -> Option<PathBuf> {
        self.core().session_workspaces.get(id).cloned()
    }

    fn remember_session_workspaces(&self, infos: &[SessionInfo]) {
        let mut core = self.core();
        for info in infos {
            core.session_workspaces
                .insert(id_string(&info.session_id), info.cwd.0.clone());
        }
    }

    fn refresh_busy(&self) {
        let busy = self.core().any_busy();
        self.busy.store(busy, Ordering::Relaxed);
    }

    fn emit(&self, event: UiEvent) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        if !gate.active {
            gate.pending.push(event);
            return;
        }
        drop(gate);
        self.send(event);
    }

    fn emit_session(&self, session: &str, event: UiEvent) {
        self.emit(UiEvent::SessionEvent {
            session: session.to_owned(),
            event: Box::new(event),
        });
    }

    fn send(&self, event: UiEvent) {
        // Unbounded send: cannot block, cannot fail while the UI lives.
        let event = if self.generation == 0 {
            event
        } else {
            UiEvent::ScopedBackendEvent(self.generation, Box::new(event))
        };
        let _ = self.events.send(event);
        wake(&self.waker);
    }

    fn activate(&self) {
        self.activate_inner(|| {});
    }

    /// Older pending events stay ahead of new emissions throughout the
    /// flush. In particular, activity cannot overtake SessionLoaded.
    fn activate_inner(&self, before_flush: impl FnOnce()) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = true;
        let pending = std::mem::take(&mut gate.pending);
        before_flush();
        for event in pending {
            self.send(event);
        }
        drop(gate);
    }

    fn retire(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = false;
        gate.pending.clear();
        drop(gate);
        let mut core = self.core();
        for session in core.sessions.values_mut() {
            session.accepted = 0;
            session.turn_open = false;
            session.turn_automatic = false;
            session.turn_steered = 0;
        }
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
    }

    fn fail(&self, message: String) {
        let mut core = self.core();
        for session in core.sessions.values_mut() {
            session.accepted = 0;
            session.turn_open = false;
            session.turn_automatic = false;
            session.turn_steered = 0;
        }
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
        self.emit(UiEvent::BackendFailed(message));
    }
}

/// The worker-side handle: sends commands into the connection task.
pub struct Acp {
    cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    pub busy: Arc<AtomicBool>,
    shared: Arc<Shared>,
    connection: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stopped: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    shutdown_lock: Mutex<()>,
}

impl Acp {
    /// Spawns the agent and runs the client connection on `rt`.
    /// Returns once the handshake is through (initialize, the
    /// credential check, the first or resumed session) or after
    /// [`HANDSHAKE_TIMEOUT`]; a failure before the session came up is
    /// the `Err` the worker falls back from.
    #[allow(clippy::too_many_lines)]
    /// Starts a candidate whose events stay buffered until `activate`.
    #[allow(clippy::too_many_arguments)]
    pub fn start_generated(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: crate::state::Waker,
        generation: u64,
        profile: Option<String>,
        default_model: Option<String>,
        resume_on_start: Option<String>,
        draft_seed: Option<DraftSeed>,
    ) -> Result<Acp> {
        let (command, args) = command_line(profile.as_deref());
        let mut config = AcpAgentConfig::new(command);
        if !args.is_empty() {
            config = config.args(args);
        }
        start_body_with_options(
            handle,
            workspace,
            events,
            waker,
            AcpAgent::new(config),
            generation,
            default_model,
            resume_on_start,
            draft_seed,
        )
    }

    /// The spawn with the transport injected: the tests drive the
    /// same client against an in-process mock agent on a channel pair.
    #[cfg(test)]
    fn start_with_transport<T: ConnectTo<Client> + 'static>(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: crate::state::Waker,
        transport: T,
        generation: u64,
    ) -> Result<Acp> {
        start_body(handle, workspace, events, waker, transport, generation)
    }

    /// The injected-transport start with an optional initial resume. Keeping
    /// this beside the original helper leaves the existing test calls intact.
    #[cfg(test)]
    fn start_with_transport_resume<T: ConnectTo<Client> + 'static>(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: crate::state::Waker,
        transport: T,
        generation: u64,
        resume_on_start: Option<String>,
    ) -> Result<Acp> {
        start_body_with_resume(
            handle,
            workspace,
            events,
            waker,
            transport,
            generation,
            resume_on_start,
        )
    }

    /// The live session id, cloned out of the connection's shared state.
    pub fn session_id(&self) -> Option<String> {
        session(&self.shared)
    }

    /// The model and effort choices a fresh connection should restore for
    /// an unsent draft (when no session is selected).
    pub fn draft_seed(&self) -> Option<DraftSeed> {
        let core = self.shared.core();
        core.selected.is_none().then(|| DraftSeed {
            draft_model: core.draft_model.clone(),
            pending_effort: core.pending_effort,
        })
    }

    /// Sets the default model new sessions use. The open conversation
    /// keeps its model; a draft without its own pick shows the new
    /// default.
    pub fn set_default_model(&self, model: Option<String>) {
        let model = model.map(|model| model.strip_prefix('/').unwrap_or(&model).to_owned());
        let show = {
            let mut core = self.shared.core();
            let changed = core.default_model != model;
            core.default_model = model.clone();
            changed && core.selected.is_none() && core.draft_model.is_none()
        };
        if show && let Some(model) = model {
            self.shared.emit(UiEvent::ModelChanged(model));
        }
    }

    /// Makes `session` the target of commands that carry no session id
    /// of their own. Switching the shown session in the window calls it.
    pub fn select_session(&self, session: Option<String>) {
        let mut core = self.shared.core();
        if core.selected != session {
            core.selection_epoch = core.selection_epoch.wrapping_add(1);
        }
        core.selected = session;
        core.draft_session = None;
        core.pending_effort = None;
        if core.selected.is_some() {
            core.draft_model = None;
        }
    }

    /// Sends a prompt to the selected session. A negotiated agent steers
    /// it into a running turn; otherwise the connection parks it until
    /// Idle. The UI renders its bubble below the live answer until its
    /// own Running update arrives.
    pub fn submit(&self, prompt: String, images: Vec<rhema_core::message::Image>) {
        self.submit_with_id(prompt, images, crate::state::next_prompt_id());
    }

    pub fn submit_with_id(
        &self,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        prompt_id: u64,
    ) {
        self.submit_in_with_id(None, prompt, images, prompt_id);
    }

    /// Sends a prompt to a named session, or the selected one when the
    /// command did not carry an id. Other sessions' turns keep running.
    pub fn submit_in(
        &self,
        session: Option<String>,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
    ) {
        self.submit_in_with_id(session, prompt, images, crate::state::next_prompt_id());
    }

    pub fn submit_in_with_id(
        &self,
        session: Option<String>,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        prompt_id: u64,
    ) {
        let id = session.or_else(|| self.session_id()).unwrap_or_default();
        if id.is_empty() {
            // A draft conversation has no agent session yet: its session
            // is created when the worker handles the prompt.
            {
                let mut core = self.shared.core();
                core.draft_accepted += 1;
            }
            self.shared.refresh_busy();
            if self
                .cmds
                .send(Cmd::Submit {
                    session: String::new(),
                    prompt,
                    images,
                    prompt_id,
                })
                .is_err()
            {
                // The worker is gone: no prompt can ever settle, so clear
                // the busy count instead of leaving it stuck forever.
                let mut core = self.shared.core();
                core.draft_accepted = 0;
                drop(core);
                self.shared.refresh_busy();
            }
            return;
        }
        // Mark the turn before queuing it. The worker can otherwise
        // process a resume immediately after this call, before the
        // connection task handles the prompt and sees a Running update.
        {
            let mut core = self.shared.core();
            core.selected = Some(id.clone());
            let session = core.session_mut(&id);
            session.accepted += 1;
            session.write_ms = crate::reduce::now_ms();
        }
        self.shared.refresh_busy();
        if self
            .cmds
            .send(Cmd::Submit {
                session: id.clone(),
                prompt,
                images,
                prompt_id,
            })
            .is_err()
        {
            {
                // Same as the draft branch: a closed channel means no
                // event will close these acceptances.
                let mut core = self.shared.core();
                if let Some(session) = core.sessions.get_mut(&id) {
                    session.accepted = 0;
                }
            }
            self.shared.refresh_busy();
        }
    }

    /// Cancels the selected session's running turn; its parked prompts
    /// are dropped, the agent's queue discipline. Other sessions keep
    /// running.
    pub fn cancel(&self) {
        // The UI drops every parked bubble on Cancel. Keep the old
        // chain's foreground and steered acceptances so its Idle cannot
        // consume a new prompt submitted after Cancel.
        let id = self.session_id().unwrap_or_default();
        {
            let mut core = self.shared.core();
            if id.is_empty() {
                core.draft_accepted = 0;
            } else if let Some(session) = core.sessions.get_mut(&id) {
                let old_chain = session.turn_open && !session.turn_automatic;
                session.accepted = if old_chain {
                    session.turn_steered.saturating_add(1)
                } else {
                    0
                };
            }
        }
        self.shared.refresh_busy();
        let _ = self.cmds.send(Cmd::Cancel(id));
    }

    /// Loads a saved session, the id the sidebar listed. In ACP mode
    /// the sidebar's "path" is the agent's session id, opaque here.
    pub fn resume(&self, id: String) {
        {
            let mut core = self.shared.core();
            core.selection_epoch = core.selection_epoch.wrapping_add(1);
            core.draft_session = None;
            core.pending_effort = None;
            core.draft_model = None;
        }
        let _ = self.cmds.send(Cmd::Resume(id));
    }

    /// Starts a fresh conversation in the selected session's workspace.
    pub fn new_session(&self) {
        let workspace = self.shared.workspace();
        self.begin_draft(workspace);
        let _ = self.cmds.send(Cmd::NewSession);
    }

    /// Starts a fresh conversation in another workspace.
    pub fn new_session_in(&self, workspace: PathBuf) {
        self.begin_draft(workspace.clone());
        let _ = self.cmds.send(Cmd::NewSessionIn(workspace));
    }

    /// Points session-wide commands at the draft's empty selection right
    /// away, before the command loop handles the new-session command.
    fn begin_draft(&self, workspace: PathBuf) {
        let mut core = self.shared.core();
        // A new draft starts with the effort shown by the session the
        // user was looking at, not the connection's default.
        if let Some(effort) = core
            .selected
            .as_ref()
            .and_then(|id| core.sessions.get(id))
            .map(|entry| effort_from_options(&entry.options))
        {
            core.pending_effort = Some(effort);
        }
        core.selected = None;
        core.draft_session = None;
        core.current_workspace = Some(workspace);
        core.draft_model = None;
        core.selection_epoch = core.selection_epoch.wrapping_add(1);
    }

    /// Switches the selected session's model with the picker's
    /// `instance/model` value. A leading slash from older desktop rows
    /// is ignored.
    pub fn set_model(&self, qualified: String) {
        let value = qualified.strip_prefix('/').unwrap_or(&qualified).to_owned();
        let session = self.session_id();
        let _ = self.cmds.send(Cmd::SetModel { session, value });
    }

    /// Switches the selected session's thinking effort through its
    /// config select.
    pub fn set_effort(&self, effort: ThinkingEffort) {
        let session = self.session_id();
        let _ = self.cmds.send(Cmd::SetEffort { session, effort });
    }

    /// Reads or changes the selected session's MCP settings.
    pub fn mcp(&self, command: crate::mcp::Command) {
        let session = self.session_id();
        let _ = self.cmds.send(Cmd::Mcp { session, command });
    }

    /// Asks the agent to refresh the selected session's catalog rows.
    pub fn catalog(&self) {
        let session = self.session_id();
        let _ = self.cmds.send(Cmd::Catalog { session });
    }

    /// Ends the local attachment. The agent process shuts down with it.
    pub fn shutdown(&self) {
        let _guard = self
            .shutdown_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.shared.retire();
        let _ = self.cmds.send(Cmd::Shutdown);
        let stopped = self
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(stopped) = stopped {
            let _ = stopped.recv_timeout(SHUTDOWN_TIMEOUT);
        }
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(connection) = connection
            && !connection.is_finished()
        {
            connection.abort();
        }
    }

    /// Publishes a successfully handshaken candidate and its buffered
    /// backend, catalog, session, and session-list events.
    pub fn activate(&self) {
        self.shared.activate();
    }
}

/// Signals startup once. The handshake and the outer transport can race to
/// report failure; whichever gets there first wins, and later exits are quiet.
fn signal_ready(slot: &Mutex<Option<std::sync::mpsc::Sender<Result<()>>>>, result: Result<()>) {
    let sender = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(sender) = sender {
        let _ = sender.send(result);
    }
}

/// The spawn's body, split from the associated function so the impl
/// block stays readable.
#[cfg(test)]
fn start_body<T: ConnectTo<Client> + 'static>(
    handle: &tokio::runtime::Handle,
    workspace: PathBuf,
    events: Sender<UiEvent>,
    waker: crate::state::Waker,
    transport: T,
    generation: u64,
) -> Result<Acp> {
    start_body_with_resume(
        handle, workspace, events, waker, transport, generation, None,
    )
}

#[cfg(test)]
fn start_body_with_resume<T: ConnectTo<Client> + 'static>(
    handle: &tokio::runtime::Handle,
    workspace: PathBuf,
    events: Sender<UiEvent>,
    waker: crate::state::Waker,
    transport: T,
    generation: u64,
    resume_on_start: Option<String>,
) -> Result<Acp> {
    start_body_with_options(
        handle,
        workspace,
        events,
        waker,
        transport,
        generation,
        None,
        resume_on_start,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn start_body_with_options<T: ConnectTo<Client> + 'static>(
    handle: &tokio::runtime::Handle,
    workspace: PathBuf,
    events: Sender<UiEvent>,
    waker: crate::state::Waker,
    transport: T,
    generation: u64,
    default_model: Option<String>,
    resume_on_start: Option<String>,
    draft_seed: Option<DraftSeed>,
) -> Result<Acp> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
    let busy = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
    let (stopped_tx, stopped_rx) = std::sync::mpsc::channel::<()>();
    let shared = Arc::new(Shared {
        busy: busy.clone(),
        generation,
        gate: Mutex::new(Gate {
            active: false,
            pending: Vec::new(),
        }),
        events: events.clone(),
        waker: waker.clone(),
        cmds: tx.clone(),
        workspace,
        core: Mutex::new(Core {
            default_model,
            ..Core::default()
        }),
    });

    // The connection runs for the app's whole life on the worker's
    // runtime; nothing joins it. A death after the handshake reports
    // through the same feed.
    let loop_shared = shared.clone();
    let connection = handle.spawn(async move {
        let connect_shared = loop_shared.clone();
        let connect_ready = ready_tx.clone();
        let result: Result<(), AcpError> = Client
            .v2()
            .on_receive_request(
                {
                    let shared = loop_shared.clone();
                    async move |request: RequestPermissionRequest, responder, _cx| {
                        let _ = responder.respond(permission(&shared, &request));
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                {
                    let shared = loop_shared.clone();
                    async move |notification: UpdateSessionNotification, _cx| {
                        on_session_update(&shared, &notification.session_id, notification.update);
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .connect_with(
                transport,
                move |cx: ConnectionTo<agent_client_protocol::Agent>| async move {
                    if let Err(report) = handshake(
                        &cx,
                        &connect_shared,
                        resume_on_start.as_deref(),
                        draft_seed.as_ref(),
                    )
                    .await
                    {
                        signal_ready(&connect_ready, Err(anyhow::anyhow!("{report}")));
                        return Err(AcpError::internal_error());
                    }
                    signal_ready(&connect_ready, Ok(()));
                    run_loop(&cx, &connect_shared, rx).await
                },
            )
            .await;
        match result {
            Err(err) => {
                let message = format!("the ACP agent closed the connection: {err}");
                signal_ready(&ready_tx, Err(anyhow::anyhow!(message.clone())));
                loop_shared.fail(message);
            }
            Ok(()) => signal_ready(
                &ready_tx,
                Err(anyhow::anyhow!(
                    "the ACP agent closed the connection before initialization completed"
                )),
            ),
        }
        let _ = stopped_tx.send(());
    });

    let acp = Acp {
        cmds: tx,
        busy,
        shared: shared.clone(),
        connection: Mutex::new(None),
        stopped: Mutex::new(Some(stopped_rx)),
        shutdown_lock: Mutex::new(()),
    };
    match ready_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
        Ok(Ok(())) => {
            // Generation zero is the direct/test API. Worker-owned
            // candidates are activated only after the old connection
            // has a generation boundary in the UI event queue.
            if generation == 0 {
                acp.activate();
            }
            *acp.connection
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(connection);
            Ok(acp)
        }
        Ok(Err(err)) => {
            shared.retire();
            connection.abort();
            Err(err)
        }
        Err(_) => {
            shared.retire();
            connection.abort();
            Err(anyhow::anyhow!(
                "the ACP agent did not answer within {}s",
                HANDSHAKE_TIMEOUT.as_secs()
            ))
        }
    }
}

/// Marks a session/resume failure that means the saved id no longer exists
/// (the agent answered method-not-found/resource-not-found). The worker
/// retries fresh only for this path, never for an arbitrary handshake error.
pub(crate) const RESUME_MISSING: &str = "session/resume: missing saved session";

/// The optional Rhema features negotiated in initialize's `_meta`.
/// Version mismatch and malformed values mean "not available".
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RhemaCapabilities {
    steering: bool,
    mcp: bool,
}

fn rhema_capabilities(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> RhemaCapabilities {
    let Some(capabilities) = meta
        .and_then(|meta| meta.get("rs.rhema/capabilities"))
        .and_then(serde_json::Value::as_object)
    else {
        return RhemaCapabilities::default();
    };
    if capabilities
        .get("version")
        .and_then(serde_json::Value::as_u64)
        != Some(1)
    {
        return RhemaCapabilities::default();
    }
    RhemaCapabilities {
        steering: capabilities
            .get("steering")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        mcp: capabilities
            .get("mcp")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    }
}

/// The startup sequence: the version handshake, the optional credential
/// check, and the first session. The session's selects feed the picker;
/// the saved list feeds the sidebar.
async fn handshake(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    resume_on_start: Option<&str>,
    draft_seed: Option<&DraftSeed>,
) -> std::result::Result<(), String> {
    let initialize: InitializeResponse = cx
        .send_request(InitializeRequest::new(
            ProtocolVersion::V2,
            Implementation::new("rhema-desktop", env!("CARGO_PKG_VERSION")),
        ))
        .block_task()
        .await
        .map_err(|err| format!("initialize: {err}"))?;
    let status_supported = initialize
        .capabilities
        .session
        .as_ref()
        .is_some_and(|session| session.status.is_some());
    let images_supported = initialize
        .capabilities
        .session
        .as_ref()
        .and_then(|session| session.prompt.as_ref())
        .is_some_and(|prompt| prompt.image.is_some());
    let auth_status_supported = initialize
        .capabilities
        .auth
        .as_ref()
        .is_some_and(|auth| auth.status.is_some());
    let extensions = rhema_capabilities(initialize.meta.as_ref());
    if auth_status_supported {
        let auth = cx.send_request(AuthStatusRequest::new()).block_task().await;
        if let Err(err) = auth {
            // A method-not-found answer is the same as no advertisement:
            // baseline sessions do not need the optional credential check.
            if err.code != AcpErrorCode::METHOD_NOT_FOUND {
                return Err(format!("the agent has no credentials to serve on: {err}"));
            }
        }
    }
    {
        let mut core = shared.core();
        core.status_supported = status_supported;
        core.images_supported = images_supported;
        core.steering_supported = extensions.steering;
        core.mcp_supported = extensions.mcp;
    }
    if let Some(id) = resume_on_start {
        let resumed = resume_session_request(cx, shared, id.to_owned())
            .await
            .map_err(|err| {
                if err.starts_with(RESUME_MISSING) {
                    err
                } else {
                    format!("session/resume: {err}")
                }
            })?;
        emit_resumed_session(shared, resumed, Some(extensions.mcp));
        return Ok(());
    }
    if let Some(seed) = draft_seed {
        let workspace = shared.workspace();
        let model = {
            let mut core = shared.core();
            core.selected = None;
            core.current_workspace = Some(workspace.clone());
            core.draft_model = seed.draft_model.clone();
            if let Some(effort) = seed.pending_effort {
                core.pending_effort = Some(effort);
            }
            core.draft_model_choice().map(str::to_owned)
        };
        shared.emit(UiEvent::SessionDraft { workspace });
        if let Some(model) = model {
            shared.emit(UiEvent::ModelChanged(model));
        }
        shared.emit(UiEvent::McpSupport(extensions.mcp));
        shared.refresh_busy();
        let _ = shared.cmds.send(Cmd::List);
        return Ok(());
    }
    let workspace = shared.workspace();
    let session: NewSessionResponse = cx
        .send_request(NewSessionRequest::new(workspace.clone()))
        .block_task()
        .await
        .map_err(|err| format!("session/new: {err}"))?;
    let id = id_string(&session.session_id);
    let commands = agent_commands(&session.available_commands);
    let (model, thinking) = {
        let mut core = shared.core();
        let (model, thinking, current) = {
            let entry = core.session_mut(&id);
            entry.workspace = Some(workspace.clone());
            entry.options = session.config_options;
            entry.model = model_value(&entry.options);
            entry.cost = 0.0;
            entry.turn_open = false;
            entry.turn_automatic = false;
            entry.turn_steered = 0;
            entry.accepted = 0;
            entry.live_visible = false;
            (
                entry.model.as_deref().and_then(bare_model),
                effort_from_options(&entry.options),
                entry.model.clone(),
            )
        };
        if core.default_model.is_none() {
            core.default_model = current;
        }
        core.selected = Some(id.clone());
        core.current_workspace = Some(workspace.clone());
        (model, thinking)
    };
    shared.refresh_busy();
    // SessionLoaded precedes BackendReady, as it does for new and
    // resumed sessions. The UI can therefore accept its first prompt
    // only after the initial empty-session boundary has passed.
    shared.emit_session(
        &id,
        UiEvent::SessionLoaded {
            rows: Vec::new(),
            checkpoint: Some(PathBuf::from(&id)),
            cost: 0.0,
            usage: None,
            model,
            thinking,
            workspace: Some(workspace),
        },
    );
    if !commands.is_empty() {
        shared.emit_session(&id, UiEvent::AgentCommands(commands));
    }
    emit_backend(shared, &id);
    emit_catalog_rows(shared, Some(&id));
    shared.emit(UiEvent::McpSupport(extensions.mcp));
    let _ = shared.cmds.send(Cmd::List);
    Ok(())
}

/// The connection's whole life: one command at a time, answers awaited,
/// updates streamed in by the notification handler on other threads.
/// Status polls run alongside the commands with their own deadline.
async fn run_loop(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Arc<Shared>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Cmd>,
) -> Result<(), AcpError> {
    let steering_supported = shared.core().steering_supported;
    // Without the steering marker, a second request for the same
    // session cannot be sent until its turn's Idle. Other sessions have
    // their own queues and keep running.
    let mut parked: ParkedPrompts = std::collections::HashMap::new();
    let mut prompt_active: std::collections::HashSet<String> = std::collections::HashSet::new();
    // A non-steering prompt request stays open until its response lands;
    // the next parked prompt waits for both the response and the turn's
    // Idle so requests never overlap on that session.
    let mut prompt_request_open: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let (prompt_done_tx, mut prompt_done_rx) =
        tokio::sync::mpsc::unbounded_channel::<(String, bool)>();
    let mut status_ticks = tokio::time::interval(STATUS_POLL_INTERVAL);
    status_ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (status_tx, mut status_rx) = tokio::sync::mpsc::unbounded_channel::<StatusResult>();
    let mut status_inflight: std::collections::HashSet<String> = std::collections::HashSet::new();
    loop {
        tokio::select! {
            _ = status_ticks.tick(), if shared.core().status_supported => {
                let ids: Vec<String> = shared.core().sessions.keys().cloned().collect();
                for session_id in ids {
                    if status_inflight.contains(&session_id) {
                        continue;
                    }
                    status_inflight.insert(session_id.clone());
                    let tx = status_tx.clone();
                    let cx = cx.clone();
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        let result = status_request(&cx, &shared, session_id).await;
                        let _ = tx.send(result);
                    });
                }
            }
            result = status_rx.recv() => {
                if let Some(result) = result {
                    status_inflight.remove(&result.session_id);
                    publish_status_result(shared, result);
                }
            }
            outcome = prompt_done_rx.recv() => {
                if let Some((session, accepted)) = outcome {
                    prompt_request_open.remove(&session);
                    if !steering_supported {
                        if !accepted {
                            prompt_active.remove(&session);
                        }
                        start_parked_prompt(
                            cx,
                            shared,
                            &session,
                            &mut parked,
                            &mut prompt_active,
                            &mut prompt_request_open,
                            &prompt_done_tx,
                        );
                    }
                }
            }
            cmd = rx.recv() => {
                let Some(cmd) = cmd else {
                    break;
                };
                match cmd {
                    Cmd::Submit {
                        session,
                        prompt,
                        images,
                        prompt_id,
                    } => {
                        let session = if session.is_empty() {
                            let draft = {
                                let core = shared.core();
                                if core.selected.is_none() {
                                    Ok(None)
                                } else if core.draft_session.is_some()
                                    && core.draft_session == core.selected
                                {
                                    Ok(core.selected.clone())
                                } else {
                                    Err(())
                                }
                            };
                            match draft {
                                Ok(Some(id)) => {
                                    let mut core = shared.core();
                                    core.draft_accepted = core.draft_accepted.saturating_sub(1);
                                    let entry = core.session_mut(&id);
                                    entry.accepted = entry.accepted.saturating_add(1);
                                    entry.write_ms = crate::reduce::now_ms();
                                    drop(core);
                                    shared.refresh_busy();
                                    id
                                }
                                Ok(None) => {
                                    match start_session_for_prompt(
                                        cx, shared, &prompt, &images, prompt_id,
                                    )
                                    .await
                                    {
                                        Some(id) => id,
                                        None => continue,
                                    }
                                }
                                Err(()) => {
                                    prompt_failed(
                                        shared,
                                        "",
                                        prompt,
                                        "no draft conversation is open".to_owned(),
                                        prompt_id,
                                    );
                                    continue;
                                }
                            }
                        } else {
                            session
                        };
                        let turn_open = shared
                            .core()
                            .sessions
                            .get(&session)
                            .is_some_and(|entry| entry.turn_open);
                        let park = !steering_supported
                            && (prompt_active.contains(&session)
                                || parked.get(&session).is_some_and(|queue| !queue.is_empty())
                                || turn_open);
                        if park {
                            parked
                                .entry(session)
                                .or_default()
                                .push_back((prompt, images, prompt_id));
                        } else {
                            if !steering_supported {
                                prompt_active.insert(session.clone());
                                prompt_request_open.insert(session.clone());
                            }
                            spawn_prompt(
                                cx,
                                shared,
                                session,
                                prompt,
                                images,
                                prompt_id,
                                &prompt_done_tx,
                            );
                        }
                    }
                    Cmd::PromptSettled(session) => {
                        if !steering_supported {
                            prompt_active.remove(&session);
                            start_parked_prompt(
                                cx,
                                shared,
                                &session,
                                &mut parked,
                                &mut prompt_active,
                                &mut prompt_request_open,
                                &prompt_done_tx,
                            );
                        }
                    }
                    Cmd::Cancel(session) => {
                        if !session.is_empty() {
                            parked.remove(&session);
                            if shared.core().sessions.contains_key(&session) {
                                let _ =
                                    cx.send_notification(CancelSessionNotification::new(session));
                            }
                        }
                    }
                    Cmd::Resume(id) => resume_session(cx, shared, id).await,
                    Cmd::NewSession => draft_session(shared, None).await,
                    Cmd::NewSessionIn(workspace) => draft_session(shared, Some(workspace)).await,
                    Cmd::SetModel { session, value } => {
                        switch_model(cx, shared, session, value).await;
                    }
                    Cmd::SetEffort { session, effort } => {
                        switch_effort(cx, shared, session, effort).await;
                    }
                    Cmd::Catalog { session } => {
                        // Provider listings can wait on the network; keep
                        // Cancel, prompts, and session commands moving.
                        let request_id = {
                            let mut core = shared.core();
                            core.catalog_next_id += 1;
                            core.catalog_next_id
                        };
                        let cx = cx.clone();
                        let shared = shared.clone();
                        tokio::spawn(async move {
                            catalog_request(&cx, &shared, session, request_id).await;
                        });
                    }
                    Cmd::List => list_sessions(cx, shared).await,
                    Cmd::Mcp { session, command } => {
                        // Probe and save can wait on an external MCP process.
                        // Keep Cancel, prompts, and session commands moving.
                        let request_id = {
                            let mut core = shared.core();
                            core.mcp_next_id += 1;
                            core.mcp_next_id
                        };
                        let cx = cx.clone();
                        let shared = shared.clone();
                        tokio::spawn(async move {
                            mcp_request(&cx, &shared, session, command, request_id).await;
                        });
                    }
                    Cmd::Shutdown => return Ok(()),
                }
            }
        }
    }
    Ok(())
}

/// Runs one prompt request off the command loop, so session changes,
/// cancellation, and other sessions' prompts are handled while a turn
/// streams. The outcome comes back through `done`.
fn spawn_prompt(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Arc<Shared>,
    session: String,
    prompt: String,
    images: Vec<rhema_core::message::Image>,
    prompt_id: u64,
    done: &tokio::sync::mpsc::UnboundedSender<(String, bool)>,
) {
    // Publish the prompt request before returning to the command loop.
    // `block_task` enqueues it during this call (not when first polled), so
    // a Cancel handled next can only follow the request instead of beating
    // a spawned task that has not started yet.
    let prepared = if session.is_empty() || !shared.core().sessions.contains_key(&session) {
        Err("no session is open".to_owned())
    } else if !images.is_empty()
        && let Err(error) = images_allowed_for_session(&shared.core(), &session)
    {
        Err(error.to_owned())
    } else {
        let mut blocks = Vec::new();
        if !prompt.is_empty() {
            blocks.push(ContentBlock::Text(TextContent::new(prompt.clone())));
        }
        for image in &images {
            blocks.push(ContentBlock::Image(ImageContent::new(
                image.inline_data().unwrap_or_default().to_owned(),
                image.media_type.as_str(),
            )));
        }
        Ok(cx
            .send_request(PromptRequest::new(session.clone(), blocks))
            .block_task())
    };
    let response = match prepared {
        Ok(response) => response,
        Err(error) => {
            prompt_failed(shared, &session, prompt, error, prompt_id);
            let _ = done.send((session, false));
            return;
        }
    };
    let shared = shared.clone();
    let done = done.clone();
    tokio::spawn(async move {
        let accepted = match response.await {
            Ok(_) => true,
            Err(err) => {
                prompt_failed(
                    &shared,
                    &session,
                    prompt,
                    format!("the agent refused the prompt: {err}"),
                    prompt_id,
                );
                false
            }
        };
        let _ = done.send((session, accepted));
    });
}

/// One prompt parked while its session's previous turn is open:
/// text, inline images, and the desktop submission id.
type ParkedPrompt = (String, Vec<rhema_core::message::Image>, u64);
type ParkedPrompts = std::collections::HashMap<String, std::collections::VecDeque<ParkedPrompt>>;

/// Starts the next parked prompt for a non-steering session when both the
/// previous turn and its prompt response are finished. A failed prompt
/// releases the queue via its completion outcome.
fn start_parked_prompt(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Arc<Shared>,
    session: &str,
    parked: &mut ParkedPrompts,
    prompt_active: &mut std::collections::HashSet<String>,
    prompt_request_open: &mut std::collections::HashSet<String>,
    done: &tokio::sync::mpsc::UnboundedSender<(String, bool)>,
) {
    if prompt_active.contains(session) || prompt_request_open.contains(session) {
        return;
    }
    let next = parked
        .get_mut(session)
        .and_then(std::collections::VecDeque::pop_front);
    let Some((prompt, images, prompt_id)) = next else {
        return;
    };
    prompt_active.insert(session.to_owned());
    prompt_request_open.insert(session.to_owned());
    spawn_prompt(
        cx,
        shared,
        session.to_owned(),
        prompt,
        images,
        prompt_id,
        done,
    );
}

/// The live-work extension carried by `session/status`. Versioned so a
/// newer agent can add fields without changing what this client reads.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveStatusWire {
    #[serde(default)]
    version: u64,
    #[serde(default)]
    subagents: Vec<LiveSubagentWire>,
    #[serde(default)]
    jobs: Vec<LiveJobWire>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveSubagentWire {
    id: String,
    name: String,
    phase: String,
    age_ms: u64,
    context_tokens: Option<u64>,
    context_window: Option<u64>,
    cost_usd: Option<f64>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveJobWire {
    id: String,
    run_key: Option<String>,
    command: String,
    status: String,
    age_ms: u64,
}

/// Reads the optional Rhema live-work object. Missing, malformed, and
/// newer-version metadata all mean no rows this client can render.
fn activity_from_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
    now_ms: u64,
) -> LiveActivity {
    let Some(value) = meta.and_then(|meta| meta.get("rs.rhema/live_status")) else {
        return LiveActivity::default();
    };
    let Ok(wire) = serde_json::from_value::<LiveStatusWire>(value.clone()) else {
        return LiveActivity::default();
    };
    if wire.version != 1 {
        return LiveActivity::default();
    }
    LiveActivity {
        subagents: wire
            .subagents
            .into_iter()
            .filter(|row| !row.id.is_empty())
            .map(|row| LiveSubagent {
                id: row.id,
                name: row.name,
                phase: row.phase,
                started_ms: now_ms.saturating_sub(row.age_ms),
                context_tokens: row.context_tokens,
                context_window: row.context_window,
                cost_usd: row.cost_usd,
            })
            .collect(),
        jobs: wire
            .jobs
            .into_iter()
            .filter(|row| !row.id.is_empty())
            .map(|row| LiveJob {
                id: row.id,
                run_key: row.run_key,
                command: row.command,
                status: row.status,
                started_ms: now_ms.saturating_sub(row.age_ms),
            })
            .collect(),
    }
}

/// Publishes non-empty snapshots on every poll so their ages redraw.
/// Empty snapshots emit only once, when they clear rows already shown.
fn publish_activity(shared: &Shared, session: &str, activity: LiveActivity) {
    let visible = !activity.is_empty();
    let emit = {
        let mut core = shared.core();
        let Some(entry) = core.sessions.get_mut(session) else {
            return;
        };
        let emit = visible || entry.live_visible;
        entry.live_visible = visible;
        emit
    };
    if emit {
        shared.emit_session(session, UiEvent::LiveActivity(activity));
    }
}

/// One completed poll. The command loop checks both identities before
/// publishing so a late answer cannot populate a newer session.
struct StatusResult {
    generation: u64,
    session_id: String,
    activity: LiveActivity,
    supported: bool,
}

/// A status failure is not a transcript error: a poll can fail while the
/// turn connection stays healthy. Clear stale rows and try again next tick.
async fn status_request(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    session_id: String,
) -> StatusResult {
    let response = tokio::time::timeout(
        STATUS_POLL_TIMEOUT,
        cx.send_request(SessionStatusRequest::new(session_id.clone()))
            .block_task(),
    )
    .await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or(0);
    let (activity, supported) = match response {
        Ok(Ok(response)) => (activity_from_meta(response.meta.as_ref(), now_ms), true),
        Ok(Err(err)) if err.code == AcpErrorCode::METHOD_NOT_FOUND => {
            (LiveActivity::default(), false)
        }
        Ok(Err(_)) | Err(_) => (LiveActivity::default(), true),
    };
    StatusResult {
        generation: shared.generation,
        session_id,
        activity,
        supported,
    }
}

fn publish_status_result(shared: &Shared, result: StatusResult) {
    let current = {
        let core = shared.core();
        result.generation == shared.generation && core.sessions.contains_key(&result.session_id)
    };
    if current {
        if !result.supported {
            shared.core().status_supported = false;
        }
        publish_activity(shared, &result.session_id, result.activity);
    }
}

/// Refreshes one session's model catalog on the agent. Older agents that
/// do not know the vendor request fall back to the cached model select,
/// keeping the picker usable across versions.
async fn catalog_request(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Arc<Shared>,
    target: Option<String>,
    request_id: u64,
) {
    let selected = session(shared);
    let draft = target.as_deref().is_none_or(str::is_empty) && selected.is_none();
    let Some(session_id) = target
        .filter(|id| !id.is_empty())
        .or(selected)
        .or_else(|| shared.core().catalog_session())
    else {
        shared.emit(UiEvent::CatalogFailed(
            "send a message first to load models".to_owned(),
        ));
        return;
    };
    let before_model = shared
        .core()
        .sessions
        .get(&session_id)
        .and_then(|entry| entry.model.clone());
    let preferred = shared.core().draft_model_choice().map(str::to_owned);
    let request = crate::catalog::Request {
        session_id: session_id.clone(),
    };
    let result = cx.send_request(request).block_task().await;
    {
        let mut core = shared.core();
        if request_id <= core.catalog_applied_id {
            return;
        }
        core.catalog_applied_id = request_id;
    }
    if draft {
        match result {
            Ok(snapshot) => {
                let rows = model_rows(&snapshot.config_options, preferred.as_deref());
                {
                    let mut core = shared.core();
                    let entry = core.session_mut(&session_id);
                    if entry.model == before_model {
                        entry.options = snapshot.config_options;
                        entry.model = model_value(&entry.options);
                    }
                }
                match rows {
                    Ok(rows) => shared.emit(UiEvent::Catalog(rows)),
                    Err(message) => shared.emit(UiEvent::CatalogFailed(message)),
                }
            }
            Err(err) if err.code == AcpErrorCode::METHOD_NOT_FOUND => {
                let options = {
                    let core = shared.core();
                    core.sessions
                        .get(&session_id)
                        .map(|entry| entry.options.clone())
                        .unwrap_or_default()
                };
                match model_rows(&options, preferred.as_deref()) {
                    Ok(rows) => shared.emit(UiEvent::Catalog(rows)),
                    Err(message) => shared.emit(UiEvent::CatalogFailed(message)),
                }
            }
            Err(err) => shared.emit(UiEvent::CatalogFailed(format!(
                "the model catalog refresh failed: {err}"
            ))),
        }
        return;
    }
    match result {
        Ok(snapshot) => {
            let (current, thinking, skipped) = {
                let mut core = shared.core();
                let entry = core.session_mut(&session_id);
                if entry.model != before_model {
                    // A model switch landed while the catalog was in flight;
                    // its response owns the selects now.
                    (None, ThinkingEffort::Medium, true)
                } else {
                    entry.options = snapshot.config_options;
                    entry.model = model_value(&entry.options);
                    let current = if entry.model != before_model {
                        entry.model.clone()
                    } else {
                        None
                    };
                    (current, effort_from_options(&entry.options), false)
                }
            };
            if !skipped {
                shared.emit_session(&session_id, UiEvent::ThinkingChanged(thinking));
                if let Some(current) = current {
                    shared.emit_session(&session_id, UiEvent::ModelChanged(current));
                }
                emit_backend(shared, &session_id);
            }
            emit_catalog_rows(shared, Some(&session_id));
        }
        Err(err) if err.code == AcpErrorCode::METHOD_NOT_FOUND => {
            // Older agents only have the cached select from session setup.
            emit_catalog_rows(shared, Some(&session_id));
        }
        Err(err) => {
            shared.emit_session(
                &session_id,
                UiEvent::Notice(
                    format!("the model catalog refresh failed: {err}"),
                    NoticeKind::Error,
                ),
            );
            emit_catalog_rows(shared, Some(&session_id));
        }
    }
}

/// Picker rows from one model select, marking `selected` when it matches.
fn model_rows(
    options: &[SessionConfigOption],
    selected: Option<&str>,
) -> Result<Vec<ModelRow>, String> {
    let select = select_of(options, "model")
        .ok_or_else(|| "the agent exposes no model select".to_owned())?;
    let selected = selected.unwrap_or(select.current_value.0.as_ref());
    Ok(select_options(&select)
        .into_iter()
        .map(|option| {
            let (value, instance, card) = model_card(option);
            let current = value == selected;
            ModelRow {
                card,
                instance,
                selected: current,
            }
        })
        .collect())
}

/// Reads or changes MCP settings on the live session. The agent
/// answers with the whole snapshot, so a mutation and its rendered
/// rows cannot drift apart.
async fn mcp_request(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    target: Option<String>,
    command: crate::mcp::Command,
    request_id: u64,
) {
    let action = command.action();
    if !shared.core().mcp_supported {
        shared.emit(UiEvent::McpSupport(false));
        return;
    }
    let session_id = target
        .filter(|id| !id.is_empty())
        .or_else(|| session(shared))
        .or_else(|| shared.core().catalog_session());
    let Some(session_id) = session_id else {
        shared.emit(UiEvent::McpFailed {
            error: "no session is open".to_owned(),
            action,
        });
        return;
    };
    let request = crate::mcp::Request {
        session_id,
        command,
    };
    let result = cx.send_request(request).block_task().await;
    // A slow list must not overwrite a newer mutation, and a response
    // for the previous session must not populate this one's settings.
    {
        let mut core = shared.core();
        if request_id <= core.mcp_applied_id {
            return;
        }
        core.mcp_applied_id = request_id;
    }
    match result {
        Ok(snapshot) => shared.emit(UiEvent::Mcp { snapshot, action }),
        Err(err) if err.code == AcpErrorCode::METHOD_NOT_FOUND => {
            // The agent advertised the extension but cannot serve it.
            // Remember that for this connection and leave baseline ACP up.
            shared.core().mcp_supported = false;
            shared.emit(UiEvent::McpSupport(false));
        }
        Err(err) => shared.emit(UiEvent::McpFailed {
            error: format!("MCP settings: {err}"),
            action,
        }),
    }
}

/// Releases one acceptance and removes its bubble after a refusal.
fn prompt_failed(shared: &Shared, session: &str, prompt: String, error: String, prompt_id: u64) {
    {
        let mut core = shared.core();
        if session.is_empty() {
            core.draft_accepted = core.draft_accepted.saturating_sub(1);
            if core.selected.is_none() {
                core.draft_session = None;
            }
        } else if let Some(entry) = core.sessions.get_mut(session) {
            entry.accepted = entry.accepted.saturating_sub(1);
        }
    }
    shared.refresh_busy();
    let event = UiEvent::PromptFailed {
        prompt,
        error,
        id: prompt_id,
    };
    if session.is_empty() {
        shared.emit(event);
    } else {
        shared.emit_session(session, event);
    }
}

/// Shows an unsent new conversation. The old session stays open and keeps
/// running in the agent. No agent session is created until the first prompt
/// is sent.
async fn draft_session(shared: &Shared, workspace: Option<PathBuf>) {
    let workspace = workspace.unwrap_or_else(|| shared.workspace());
    let model = {
        let mut core = shared.core();
        core.selected = None;
        core.draft_session = None;
        core.current_workspace = Some(workspace.clone());
        core.draft_model = None;
        core.draft_model_choice().map(str::to_owned)
    };
    shared.emit(UiEvent::SessionDraft { workspace });
    if let Some(model) = model {
        shared.emit(UiEvent::ModelChanged(model));
    }
    shared.refresh_busy();
}

/// Creates or adopts the agent session for a draft's first prompt, applies
/// the desktop's model and effort choices, announces the session with its
/// first user row, and returns its id. A refusal becomes `PromptFailed`.
async fn start_session_for_prompt(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    prompt: &str,
    images: &[rhema_core::message::Image],
    prompt_id: u64,
) -> Option<String> {
    if !images.is_empty() && !shared.core().images_supported {
        prompt_failed(
            shared,
            "",
            prompt.to_owned(),
            "the agent does not accept image prompts".to_owned(),
            prompt_id,
        );
        return None;
    }
    let selection_epoch = shared.core().selection_epoch;
    let workspace = shared.workspace();
    let session: NewSessionResponse = match cx
        .send_request(NewSessionRequest::new(workspace.clone()))
        .block_task()
        .await
    {
        Ok(session) => session,
        Err(err) => {
            prompt_failed(
                shared,
                "",
                prompt.to_owned(),
                format!("session/new failed: {err}"),
                prompt_id,
            );
            return None;
        }
    };
    let id = id_string(&session.session_id);
    let commands = agent_commands(&session.available_commands);
    {
        let mut core = shared.core();
        core.replay = None;
        core.replay_messages.clear();
        core.replay_tools.clear();
        core.replay_session = None;
        core.replay_accepted = 0;
        let entry = core.session_mut(&id);
        entry.workspace = Some(workspace.clone());
        entry.options = session.config_options;
        entry.model = model_value(&entry.options);
        entry.cost = 0.0;
        entry.turn_open = false;
        entry.turn_automatic = false;
        entry.turn_steered = 0;
        entry.accepted = 0;
        entry.live_visible = false;
    }
    let (preferred_model, pending_effort, current_model, current_effort) = {
        let core = shared.core();
        let entry = core.sessions.get(&id)?;
        (
            core.draft_model_choice().map(str::to_owned),
            core.pending_effort,
            entry.model.clone(),
            effort_from_options(&entry.options),
        )
    };
    if let Some(model) = preferred_model.filter(|model| Some(model) != current_model.as_ref()) {
        let options = match cx
            .send_request(SetSessionConfigOptionRequest::new(
                id.clone(),
                SessionConfigId::new("model"),
                SessionConfigOptionValue::Id {
                    value: SessionConfigValueId::new(model),
                },
            ))
            .block_task()
            .await
        {
            Ok(response) => Some(response.config_options),
            Err(err) => {
                shared.emit(UiEvent::Notice(
                    format!("the model switch failed: {err}"),
                    NoticeKind::Error,
                ));
                None
            }
        };
        if let Some(options) = options {
            let mut core = shared.core();
            let entry = core.session_mut(&id);
            entry.options = options;
            entry.model = model_value(&entry.options);
        }
    }
    if let Some(effort) = pending_effort.filter(|effort| *effort != current_effort) {
        let options = match cx
            .send_request(SetSessionConfigOptionRequest::new(
                id.clone(),
                SessionConfigId::new("thinking"),
                SessionConfigOptionValue::Id {
                    value: SessionConfigValueId::new(effort.as_str()),
                },
            ))
            .block_task()
            .await
        {
            Ok(response) => Some(response.config_options),
            Err(err) => {
                shared.emit(UiEvent::Notice(
                    format!("the thinking effort switch failed: {err}"),
                    NoticeKind::Error,
                ));
                None
            }
        };
        let mut core = shared.core();
        if let Some(options) = options {
            core.session_mut(&id).options = options;
        }
    }
    if !images.is_empty() {
        let allowed = {
            let core = shared.core();
            images_allowed_for_session(&core, &id)
        };
        if let Err(error) = allowed {
            shared.core().sessions.remove(&id);
            prompt_failed(shared, "", prompt.to_owned(), error.to_owned(), prompt_id);
            return None;
        }
    }
    let (model, thinking, cost, still_selected) = {
        let mut core = shared.core();
        core.draft_accepted = core.draft_accepted.saturating_sub(1);
        let still_selected = core.selection_epoch == selection_epoch;
        if still_selected {
            core.pending_effort = None;
            core.draft_model = None;
            core.selected = Some(id.clone());
            core.draft_session = Some(id.clone());
            core.current_workspace = Some(workspace.clone());
        }
        let entry = core.session_mut(&id);
        entry.accepted = entry.accepted.saturating_add(1);
        entry.write_ms = crate::reduce::now_ms();
        (
            entry.model.as_deref().and_then(bare_model),
            effort_from_options(&entry.options),
            entry.cost,
            still_selected,
        )
    };
    shared.refresh_busy();
    let sent: Vec<crate::state::SentImage> = images
        .iter()
        .map(|image| {
            crate::state::SentImage::pending(image.inline_data().unwrap_or_default().to_owned())
        })
        .collect();
    let rows = vec![Row::User {
        text: prompt.to_owned(),
        images: sent,
    }];
    let checkpoint = Some(PathBuf::from(&id));
    let event = if still_selected {
        UiEvent::SessionLoaded {
            rows,
            checkpoint,
            cost,
            usage: None,
            model,
            thinking,
            workspace: Some(workspace),
        }
    } else {
        UiEvent::SessionLoadedBackground {
            rows,
            checkpoint,
            cost,
            usage: None,
            model,
            thinking,
            workspace: Some(workspace),
        }
    };
    shared.emit_session(&id, event);
    if !commands.is_empty() {
        shared.emit_session(&id, UiEvent::AgentCommands(commands));
    }
    emit_backend(shared, &id);
    emit_catalog_rows(shared, Some(&id));
    let _ = shared.cmds.send(Cmd::List);
    Some(id)
}

/// The response and replay rows from one completed resume.
struct ResumedSession {
    id: String,
    rows: Vec<Row>,
    cost: f64,
    running: bool,
    automatic: bool,
    resume_text: Option<String>,
    /// The slash commands the response advertises for the session.
    commands: Vec<crate::state::AgentCommand>,
}

/// Performs the resume request and installs its response in the shared core.
/// The caller decides whether a failure is a handshake error or a notice on
/// an already-running connection. Other open sessions are untouched.
async fn resume_session_request(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    id: String,
) -> std::result::Result<ResumedSession, String> {
    let workspace = resume_workspace(cx, shared, &id).await?;
    let previous = {
        let mut core = shared.core();
        if core.sessions.get(&id).is_some_and(SessionCore::busy) {
            return Err("that session already has a running turn".to_owned());
        }
        let previous = core.sessions.remove(&id);
        core.replay = Some(Vec::new());
        core.replay_messages.clear();
        core.replay_tools.clear();
        core.replay_accepted = 0;
        core.replay_session = Some(id.clone());
        let write_ms = previous.as_ref().map_or(0, |entry| entry.write_ms);
        core.sessions.insert(
            id.clone(),
            SessionCore {
                workspace: Some(workspace.clone()),
                write_ms,
                ..SessionCore::default()
            },
        );
        previous
    };
    let response: Result<ResumeSessionResponse, _> = cx
        .send_request(ResumeSessionRequest::new(id.as_str(), workspace.clone()))
        .block_task()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            let mut core = shared.core();
            core.replay = None;
            core.replay_messages.clear();
            core.replay_tools.clear();
            core.replay_session = None;
            core.replay_accepted = 0;
            core.sessions.remove(&id);
            if let Some(previous) = previous {
                core.sessions.insert(id, previous);
            }
            drop(core);
            shared.refresh_busy();
            if err.code == AcpErrorCode::RESOURCE_NOT_FOUND {
                return Err(format!("{RESUME_MISSING}: {err}"));
            }
            return Err(err.to_string());
        }
    };
    let commands = agent_commands(&response.available_commands);
    shared.set_workspace(workspace.clone());
    let (rows, cost, running, automatic, _accepted) = {
        let mut core = shared.core();
        let rows = core.replay.take().unwrap_or_default();
        core.replay_messages.clear();
        core.replay_tools.clear();
        core.replay_session = None;
        let accepted = core.replay_accepted;
        core.replay_accepted = 0;
        core.selected = Some(id.clone());
        core.current_workspace = Some(workspace.clone());
        let mcp_applied_id = core.mcp_next_id;
        let catalog_applied_id = core.catalog_next_id;
        let values = {
            let entry = core.session_mut(&id);
            entry.workspace = Some(workspace);
            entry.options = response.config_options;
            entry.model = model_value(&entry.options);
            entry.live_visible = false;
            entry.accepted = accepted;
            (
                rows,
                entry.cost,
                entry.turn_open,
                entry.turn_automatic,
                accepted,
            )
        };
        core.draft_model = None;
        core.mcp_applied_id = mcp_applied_id;
        core.catalog_applied_id = catalog_applied_id;
        values
    };
    shared.refresh_busy();
    let resume_text = if running {
        match rows.last() {
            Some(Row::Assistant { text, .. }) => Some(text.clone()),
            _ => None,
        }
    } else {
        None
    };
    Ok(ResumedSession {
        commands,
        id,
        rows,
        cost,
        running,
        automatic,
        resume_text,
    })
}

/// Publishes a completed resume. Initial attachment also publishes the MCP
/// capability negotiated during initialize; a manual resume keeps its old
/// event sequence.
fn emit_resumed_session(shared: &Shared, resumed: ResumedSession, mcp_supported: Option<bool>) {
    let model = model_bare(shared);
    let thinking = effort_of(shared);
    shared.emit_session(
        &resumed.id,
        UiEvent::SessionLoaded {
            rows: resumed.rows,
            checkpoint: Some(PathBuf::from(&resumed.id)),
            cost: resumed.cost,
            usage: None,
            model,
            thinking,
            workspace: Some(shared.workspace()),
        },
    );
    if !resumed.commands.is_empty() {
        shared.emit_session(&resumed.id, UiEvent::AgentCommands(resumed.commands));
    }
    shared.refresh_busy();
    if resumed.running {
        // SessionLoaded clears the old spinner. Reopen the current turn only
        // after that boundary, carrying any partial answer into the live row
        // so the next delta continues the same message.
        shared.emit_session(
            &resumed.id,
            UiEvent::ResumedTurn {
                automatic: resumed.automatic,
                text: resumed.resume_text,
            },
        );
    }
    emit_backend(shared, &resumed.id);
    emit_catalog_rows(shared, Some(&resumed.id));
    if let Some(supported) = mcp_supported {
        shared.emit(UiEvent::McpSupport(supported));
    }
    let _ = shared.cmds.send(Cmd::List);
}

/// Loads a saved session: the agent replays its history as updates
/// (buffered in [`Core::replay`]) before the response lands, and the
/// response carries the session's selects. Other sessions keep running.
async fn resume_session(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    id: String,
) {
    match resume_session_request(cx, shared, id).await {
        Ok(resumed) => emit_resumed_session(shared, resumed, None),
        Err(err) => {
            #[cfg(test)]
            eprintln!("acp-test: resume failed: {err}");
            shared.emit(UiEvent::Notice(
                format!("resume failed: {err}"),
                NoticeKind::Error,
            ));
        }
    }
}

/// Switches the target session's model through its config select; the
/// response's selects refresh the picker's facts.
async fn switch_model(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    target: Option<String>,
    value: String,
) {
    let Some(session_id) = target.or_else(|| session(shared)) else {
        let value = value.strip_prefix('/').unwrap_or(&value).to_owned();
        shared.core().draft_model = Some(value.clone());
        shared.emit(UiEvent::ModelChanged(value));
        return;
    };
    let response: Result<SetSessionConfigOptionResponse, _> = cx
        .send_request(SetSessionConfigOptionRequest::new(
            session_id.clone(),
            SessionConfigId::new("model"),
            SessionConfigOptionValue::Id {
                value: SessionConfigValueId::new(value.clone()),
            },
        ))
        .block_task()
        .await;
    match response {
        Ok(response) => {
            let (current, thinking) = {
                let mut core = shared.core();
                let (current, thinking) = {
                    let entry = core.session_mut(&session_id);
                    entry.options = response.config_options;
                    // The agent can canonicalize a legacy kind/model request to
                    // instance/model. Its returned select is authoritative.
                    entry.model = model_value(&entry.options);
                    (entry.model.clone(), effort_from_options(&entry.options))
                };
                (current, thinking)
            };
            shared.emit_session(&session_id, UiEvent::ThinkingChanged(thinking));
            if let Some(current) = current {
                shared.emit_session(&session_id, UiEvent::ModelChanged(current));
            }
            emit_backend(shared, &session_id);
            emit_catalog_rows(shared, Some(&session_id));
        }
        Err(err) => shared.emit_session(
            &session_id,
            UiEvent::Notice(format!("the model switch failed: {err}"), NoticeKind::Error),
        ),
    }
}

/// Fetches every saved session, without a working-directory filter.
/// Pagination keeps the same unfiltered request on every page.
async fn fetch_sessions(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
) -> std::result::Result<Vec<SessionInfo>, String> {
    let mut infos = Vec::new();
    let mut cursor = None;
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let mut request = ListSessionsRequest::new();
        request.cursor = cursor.clone();
        let response: ListSessionsResponse = cx
            .send_request(request)
            .block_task()
            .await
            .map_err(|err| format!("session/list: {err}"))?;
        infos.extend(response.sessions);
        match response.next_cursor {
            Some(next) => {
                if !seen.insert(next.as_ref().to_owned()) {
                    return Err("session/list returned a repeated cursor".to_owned());
                }
                cursor = Some(next);
            }
            None => break,
        }
    }
    Ok(infos)
}

/// Resolves the exact directory ACP requires for a resume. A fresh broker
/// has not listed the sidebar yet, so an initial resume fetches the host-wide
/// list on demand instead of guessing the environment's default workspace.
async fn resume_workspace(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    id: &str,
) -> std::result::Result<PathBuf, String> {
    if let Some(workspace) = shared.session_workspace(id) {
        return Ok(workspace);
    }
    let infos = fetch_sessions(cx).await?;
    shared.remember_session_workspaces(&infos);
    shared.session_workspace(id).ok_or_else(|| {
        format!("session/list did not return the saved session {id}; cannot guess its workspace")
    })
}

/// The saved sessions from every workspace, the sidebar's rows. The "path"
/// carries the session id, opaque in this mode; `resume` sends it back and
/// uses the directory remembered from this listing.
async fn list_sessions(cx: &ConnectionTo<agent_client_protocol::Agent>, shared: &Shared) {
    let infos = match fetch_sessions(cx).await {
        Ok(infos) => infos,
        Err(err) => {
            shared.emit(UiEvent::Notice(err, NoticeKind::Error));
            return;
        }
    };
    shared.remember_session_workspaces(&infos);

    let active = session(shared);
    let rows: Vec<SessionRow> = infos
        .into_iter()
        .map(|info| {
            let id = id_string(&info.session_id);
            let workspace = info.cwd.0.clone();
            let reported = info
                .updated_at
                .as_deref()
                .and_then(rfc3339_to_ms)
                .unwrap_or(0);
            let saved_ms = {
                let core = shared.core();
                let previous = core.session_saved_ms.get(&id).copied();
                match (core.sessions.get(&id), previous) {
                    (Some(open), Some(old)) => {
                        if open.write_ms > 0 {
                            reported.max(open.write_ms)
                        } else {
                            old
                        }
                    }
                    _ => reported,
                }
            };
            SessionRow {
                path: PathBuf::from(&id),
                title: info.title.unwrap_or_else(|| "Saved session".to_owned()),
                saved_ms,
                active: active.as_deref() == Some(id.as_str()),
                workspace: Some(workspace),
            }
        })
        .collect();
    {
        let mut core = shared.core();
        for row in &rows {
            core.session_saved_ms
                .insert(row.path.to_string_lossy().into_owned(), row.saved_ms);
        }
    }
    shared.emit(UiEvent::Sessions(rows));
}

/// The picker's rows, read from the session's model select: the value
/// is `instance/model`, the name the model's display name, the
/// description the facts line the TUI's picker shows.
fn emit_catalog_rows(shared: &Shared, target: Option<&str>) {
    let id = target
        .map(str::to_owned)
        .or_else(|| session(shared))
        .unwrap_or_default();
    let result: Result<(Option<String>, Vec<ModelRow>), String> = {
        let core = shared.core();
        let Some(entry) = core.sessions.get(&id) else {
            return;
        };
        match entry.model.clone() {
            Some(current) => match select_of(&entry.options, "model") {
                Some(select) => {
                    let rows = select_options(&select)
                        .into_iter()
                        .map(|option| {
                            let (value, instance, card) = model_card(option);
                            ModelRow {
                                card,
                                instance,
                                selected: value == current,
                            }
                        })
                        .collect();
                    Ok((Some(current), rows))
                }
                None => Err("the agent exposes no model select".to_owned()),
            },
            None => Err("the agent exposes no model select".to_owned()),
        }
    };
    match result {
        Ok((_, rows)) => shared.emit_session(&id, UiEvent::Catalog(rows)),
        Err(message) => {
            shared.emit_session(&id, UiEvent::CatalogFailed(message));
        }
    }
}

/// Switches the target session's thinking effort through its config
/// select; the response refreshes the effort chip.
async fn switch_effort(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    target: Option<String>,
    effort: ThinkingEffort,
) {
    let Some(session_id) = target.or_else(|| session(shared)) else {
        shared.core().pending_effort = Some(effort);
        shared.emit(UiEvent::ThinkingChanged(effort));
        return;
    };
    let response: Result<SetSessionConfigOptionResponse, _> = cx
        .send_request(SetSessionConfigOptionRequest::new(
            session_id.clone(),
            SessionConfigId::new("thinking"),
            SessionConfigOptionValue::Id {
                value: SessionConfigValueId::new(effort.as_str()),
            },
        ))
        .block_task()
        .await;
    match response {
        Ok(response) => {
            let thinking = {
                let mut core = shared.core();
                let entry = core.session_mut(&session_id);
                entry.options = response.config_options;
                effort_from_options(&entry.options)
            };
            shared.emit_session(&session_id, UiEvent::ThinkingChanged(thinking));
        }
        Err(err) => shared.emit_session(
            &session_id,
            UiEvent::Notice(
                format!("the thinking effort switch failed: {err}"),
                NoticeKind::Error,
            ),
        ),
    }
}

/// Whether the ACP agent and the session's selected model both accept
/// image blocks. Unknown model metadata stays permissive, matching the
/// UI's treatment of an unspecified capability.
fn images_allowed_for_session(core: &Core, session: &str) -> Result<(), &'static str> {
    if !core.images_supported {
        return Err("the agent does not accept image prompts");
    }
    let Some(entry) = core.sessions.get(session) else {
        return Ok(());
    };
    if let Some(current) = entry.model.as_deref()
        && let Some(select) = select_of(&entry.options, "model")
        && let Some(option) = select_options(&select)
            .into_iter()
            .find(|option| option.value.0.as_ref() == current)
        && model_card(option).2.supports_vision == Some(false)
    {
        return Err("the selected model does not accept image prompts");
    }
    Ok(())
}

/// The backend chip's facts, off the session's selects.
fn emit_backend(shared: &Shared, session: &str) {
    let info = {
        let core = shared.core();
        let Some(entry) = core.sessions.get(session) else {
            return;
        };
        let vision = if core.images_supported {
            entry.model.as_deref().and_then(|current| {
                let select = select_of(&entry.options, "model")?;
                select_options(&select)
                    .into_iter()
                    .find(|option| option.value.0.as_ref() == current)
                    .and_then(|option| model_card(option).2.supports_vision)
            })
        } else {
            Some(false)
        };
        let (instance, model) = entry.model.as_deref().map_or((None, None), |value| {
            let (instance, model) = model_parts(value);
            (instance, Some(model))
        });
        crate::state::BackendInfo {
            kind: "acp".to_owned(),
            instance,
            model,
            vision,
            reasoning_levels: effort_options(&entry.options),
        }
    };
    shared.emit_session(session, UiEvent::BackendReady(info));
}

/// Both flat and grouped model selects carry the same option rows.
fn select_options(select: &SessionConfigSelect) -> Vec<SessionConfigSelectOption> {
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(rows) => rows.clone(),
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// Builds the picker's card from the agent's option and its Rhema
/// metadata. Unknown capabilities stay unknown; in particular, a model
/// without `rs.rhema/vision` is not declared vision-capable.
fn model_card(option: SessionConfigSelectOption) -> (String, String, ModelCard) {
    let value = option.value.0.as_ref().to_owned();
    let (instance, id) = model_parts(&value);
    let meta = option.meta.unwrap_or_default();
    let input_token_limit = meta
        .get("rs.rhema/context_window")
        .and_then(serde_json::Value::as_u64);
    let pricing = match (
        meta.get("rs.rhema/input_usd_per_mtok")
            .and_then(serde_json::Value::as_f64),
        meta.get("rs.rhema/output_usd_per_mtok")
            .and_then(serde_json::Value::as_f64),
    ) {
        (Some(input_per_mtok), Some(output_per_mtok)) => Some(rhema_provider::Pricing {
            input_per_mtok,
            output_per_mtok,
            cached_input_per_mtok: None,
        }),
        _ => None,
    };
    let supports_vision = meta
        .get("rs.rhema/vision")
        .and_then(serde_json::Value::as_bool);
    let card = ModelCard {
        id,
        display_name: option.name,
        description: option.description.unwrap_or_default(),
        input_token_limit,
        output_token_limit: None,
        supports_vision,
        supports_chat: true,
        pricing,
        family: None,
        release_date: None,
        reasoning_levels: Vec::new(),
    };
    (value, instance.unwrap_or_default(), card)
}

/// The selected session id, cloned out.
fn session(shared: &Shared) -> Option<String> {
    shared.core().selected.clone()
}

/// The model select's current value, `instance/model`.
fn model_value(options: &[SessionConfigOption]) -> Option<String> {
    let select = select_of(options, "model")?;
    Some(select.current_value.0.as_ref().to_owned())
}

/// The model as the UI's backend chip spells it: the bare id.
fn model_bare(shared: &Shared) -> Option<String> {
    let core = shared.core();
    let id = core.selected.as_ref()?;
    core.sessions.get(id)?.model.as_deref().and_then(bare_model)
}

pub(crate) fn bare_model(value: &str) -> Option<String> {
    Some(model_parts(value).1)
}

/// Maps the ACP `available_commands` a session response carries into the
/// desktop's rows. `Command` entries become rows with their text-input
/// hint; skill and unknown kinds stay off the list, as the protocol
/// reserves them.
fn agent_commands(
    commands: &[agent_client_protocol::v2::schema::AvailableCommand],
) -> Vec<crate::state::AgentCommand> {
    use agent_client_protocol::v2::schema::{AvailableCommand, AvailableCommandInput};
    commands
        .iter()
        .filter_map(|entry| match entry {
            AvailableCommand::Command(command) => Some(crate::state::AgentCommand {
                name: command.name.clone(),
                description: command.description.clone(),
                input: match &command.input {
                    Some(AvailableCommandInput::Text(text)) => Some(text.hint.clone()),
                    _ => None,
                },
            }),
            _ => None,
        })
        .collect()
}

/// Splits an ACP model value at its first slash. Later slashes belong to
/// the model id, as they do for OpenRouter's `vendor/model` ids.
pub(crate) fn model_parts(value: &str) -> (Option<String>, String) {
    let value = value.strip_prefix('/').unwrap_or(value);
    match value.split_once('/') {
        Some((instance, model)) if !instance.is_empty() => {
            (Some(instance.to_owned()), model.to_owned())
        }
        _ => (None, value.to_owned()),
    }
}

/// The thinking select's current level, for the UI's effort chip.
fn effort_of(shared: &Shared) -> ThinkingEffort {
    let core = shared.core();
    let Some(entry) = core.selected.as_ref().and_then(|id| core.sessions.get(id)) else {
        return ThinkingEffort::Medium;
    };
    effort_from_options(&entry.options)
}

fn effort_from_options(options: &[SessionConfigOption]) -> ThinkingEffort {
    match select_of(options, "thinking") {
        Some(select) => {
            ThinkingEffort::parse(select.current_value.0.as_ref()).unwrap_or(ThinkingEffort::Medium)
        }
        None => ThinkingEffort::Medium,
    }
}

/// The named thinking levels the session's thinking select advertises,
/// quietest first. Empty when the agent exposes no thinking select or
/// only the provider's default.
fn effort_options(options: &[SessionConfigOption]) -> Vec<ThinkingEffort> {
    let Some(select) = select_of(options, "thinking") else {
        return Vec::new();
    };
    let offered: Vec<ThinkingEffort> = select_options(&select)
        .into_iter()
        .filter_map(|option| ThinkingEffort::parse(option.value.0.as_ref()))
        .collect();
    ThinkingEffort::NAMED
        .into_iter()
        .filter(|level| offered.contains(level))
        .collect()
}

/// One config select by its id, cloned.
fn select_of(options: &[SessionConfigOption], id: &str) -> Option<SessionConfigSelect> {
    options
        .iter()
        .find(|option| option.config_id.0.as_ref() == id)
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select.clone()),
            _ => None,
        })
}

fn id_string(id: &SessionId) -> String {
    id.0.as_ref().to_owned()
}

/// Routes a session's update to its own view. Unknown sessions and
/// sessions no longer open are stale and ignored; a resume's replay is
/// routed by the same id.
fn on_session_update(shared: &Shared, id: &SessionId, update: SessionUpdate) {
    let session = id_string(id);
    let accepted = {
        let core = shared.core();
        core.replaying(&session) || core.sessions.contains_key(&session)
    };
    if accepted {
        on_update(shared, &session, update);
    }
}

/// One `session/update`, the wire's whole live surface, mapped onto
/// the UI events. The desktop draws its own prompt bubbles,
/// so the agent's `UserMessage` echo is ignored; the Running/Idle pair
/// brackets the turn; a replay buffers into rows instead of streaming.
fn on_update(shared: &Shared, session: &str, update: SessionUpdate) {
    match update {
        SessionUpdate::UserMessageChunk(chunk) => {
            if shared.core().replaying(session) {
                replay_chunk(shared, true, chunk);
            }
        }
        SessionUpdate::AgentMessageChunk(chunk) => {
            if shared.core().replaying(session) {
                replay_chunk(shared, false, chunk);
            } else {
                let text = text_of(&chunk);
                if !text.is_empty() {
                    shared.emit_session(session, UiEvent::TextDelta(text));
                }
            }
        }
        SessionUpdate::AgentThoughtChunk(chunk) => {
            // History has no thinking to replay; live only.
            if !shared.core().replaying(session) {
                shared.emit_session(session, UiEvent::ThinkingDelta(text_of(&chunk)));
            }
        }
        SessionUpdate::ToolCallUpdate(update) => tool_update(shared, session, update),
        SessionUpdate::UserMessage(message) => {
            if shared.core().replaying(session) {
                replay_user_message(shared, message);
            }
        }
        SessionUpdate::StateUpdate(StateUpdate::Running(running)) => {
            let meta = running.meta.as_ref();
            let automatic = meta
                .and_then(|meta| meta.get("rs.rhema/automatic"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let steering = meta
                .and_then(|meta| meta.get("rs.rhema/steering"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if steering {
                let replaying = {
                    let mut core = shared.core();
                    let replaying = core.replaying(session);
                    let entry = core.session_mut(session);
                    entry.turn_open = true;
                    // A steered generation born from a job or subagent
                    // notification is not a user prompt: it must not consume
                    // one of the turn's accepted prompt slots at Idle.
                    if !automatic {
                        entry.turn_steered = entry.turn_steered.saturating_add(1);
                        if !replaying {
                            entry.accepted = entry.accepted.max(1);
                        }
                    }
                    if !replaying {
                        entry.write_ms = crate::reduce::now_ms();
                    }
                    replaying
                };
                shared.refresh_busy();
                if replaying {
                    return;
                }
                shared.emit_session(session, UiEvent::Steered);
                return;
            }
            let (automatic, replaying) = {
                let mut core = shared.core();
                let replaying = core.replaying(session);
                {
                    let entry = core.session_mut(session);
                    entry.turn_open = true;
                    entry.turn_automatic = automatic;
                    if !replaying && !automatic {
                        entry.accepted = entry.accepted.max(1);
                    }
                    if !replaying {
                        entry.write_ms = crate::reduce::now_ms();
                    }
                }
                if replaying && !automatic {
                    core.replay_accepted = core.replay_accepted.max(1);
                }
                (automatic, replaying)
            };
            shared.refresh_busy();
            if replaying {
                return;
            }
            shared.emit_session(
                session,
                if automatic {
                    UiEvent::AutomaticTurnStart
                } else {
                    UiEvent::TurnStart
                },
            );
        }
        SessionUpdate::StateUpdate(StateUpdate::Idle(idle)) => {
            let (was_open, automatic, steered, cost, replaying) = {
                let mut core = shared.core();
                let replaying = core.replaying(session);
                let Some(entry) = core.sessions.get_mut(session) else {
                    return;
                };
                (
                    std::mem::take(&mut entry.turn_open),
                    std::mem::take(&mut entry.turn_automatic),
                    std::mem::take(&mut entry.turn_steered),
                    entry.cost,
                    replaying,
                )
            };
            // A current-state Idle snapshot can repeat the journal's final
            // Idle. Without an open Running it changes no acceptance count.
            if !was_open {
                shared.refresh_busy();
                return;
            }
            // One Idle closes the original prompt and every generation
            // steered into its chain. Parked prompts keep their own count.
            let consumed = steered.saturating_add(usize::from(!automatic));
            if replaying {
                let mut core = shared.core();
                core.replay_accepted = core.replay_accepted.saturating_sub(consumed);
                drop(core);
                shared.refresh_busy();
                return;
            }
            {
                let mut core = shared.core();
                if let Some(entry) = core.sessions.get_mut(session) {
                    entry.accepted = entry.accepted.saturating_sub(consumed);
                    entry.write_ms = crate::reduce::now_ms();
                }
            }
            shared.refresh_busy();
            let (ok, error) = match &idle.stop_reason {
                Some(StopReason::Error(details)) => (
                    false,
                    Some(details.error.as_ref().map_or_else(
                        || "the agent stopped with an error".to_owned(),
                        |err| err.to_string(),
                    )),
                ),
                Some(StopReason::Cancelled) => (false, None),
                _ => (true, None),
            };
            let done = |ok, error, cost| {
                if automatic && steered == 0 {
                    UiEvent::AutomaticTurnDone { ok, error, cost }
                } else {
                    UiEvent::TurnDone { ok, error, cost }
                }
            };
            shared.emit_session(session, done(ok, error, cost));
            if !shared.core().steering_supported {
                let _ = shared.cmds.send(Cmd::PromptSettled(session.to_owned()));
            }
        }
        SessionUpdate::UsageUpdate(usage) => {
            let cost = {
                let mut core = shared.core();
                let entry = core.session_mut(session);
                if let MaybeUndefined::Value(cost) = &usage.cost {
                    entry.cost = cost.amount;
                }
                entry.cost
            };
            // ACP's `used` is the tokens currently in context, not billed
            // prompt/completion counts. The desktop gauge sums input and
            // output, so carry the context figure in `input_tokens` and
            // leave the completion split at zero; `size` matches the model
            // card's `rs.rhema/context_window`, which already feeds the gauge.
            let used = into_value(usage.used).unwrap_or(0).min(u64::from(u32::MAX)) as u32;
            shared.emit_session(
                session,
                UiEvent::Usage(Usage {
                    input_tokens: used,
                    output_tokens: 0,
                    cached_input_tokens: 0,
                    cost_usd: (cost > 0.0).then_some(cost),
                }),
            );
        }
        SessionUpdate::SessionInfoUpdate(update) => {
            // The generated title arrives before (or without) a refreshed
            // list; push it now so an open sidebar row does not miss it.
            // Explicit null clears the agent title; undefined leaves it.
            match update.title {
                MaybeUndefined::Undefined => {}
                MaybeUndefined::Null => {
                    shared.emit(UiEvent::SessionTitleChanged {
                        session: session.to_owned(),
                        title: None,
                    });
                }
                MaybeUndefined::Value(title) => {
                    let title = title.trim();
                    shared.emit(UiEvent::SessionTitleChanged {
                        session: session.to_owned(),
                        title: (!title.is_empty()).then(|| title.to_owned()),
                    });
                }
            }
            // The activity stamp moved: the sidebar re-reads.
            let _ = shared.cmds.send(Cmd::List);
        }
        SessionUpdate::ConfigOptionUpdate(update) => {
            let (current, thinking) = {
                let mut core = shared.core();
                let (current, thinking) = {
                    let entry = core.session_mut(session);
                    entry.options = update.config_options;
                    entry.model = model_value(&entry.options);
                    (entry.model.clone(), effort_from_options(&entry.options))
                };
                (current, thinking)
            };
            shared.emit_session(session, UiEvent::ThinkingChanged(thinking));
            if let Some(current) = current {
                shared.emit_session(session, UiEvent::ModelChanged(current));
            }
            emit_backend(shared, session);
            emit_catalog_rows(shared, Some(session));
        }
        SessionUpdate::Notice(notice) => {
            let automatic = is_automatic_notice(&notice);
            let error = matches!(notice.severity, NoticeSeverity::Error);
            if shared.core().replaying(session) {
                let mut core = shared.core();
                if let Some(rows) = core.replay.as_mut() {
                    rows.push(if automatic {
                        Row::Automatic(notice.title)
                    } else if error {
                        Row::Meta(format!("error · {}", notice.title))
                    } else {
                        Row::Meta(notice.title)
                    });
                }
                return;
            }
            if automatic {
                shared.emit_session(session, UiEvent::Automatic(notice.title));
            } else {
                shared.emit_session(
                    session,
                    UiEvent::Notice(
                        notice.title,
                        if error {
                            NoticeKind::Error
                        } else {
                            NoticeKind::Info
                        },
                    ),
                );
            }
        }
        // The replay's rows wait for the resume response, which
        // carries the selects the SessionLoaded needs.
        SessionUpdate::ReplayComplete(_) => {}
        // A session's advertised commands arrived or changed: refresh
        // the composer's slash list.
        SessionUpdate::AvailableCommandsUpdate(update) => {
            let commands = agent_commands(&update.available_commands);
            shared.emit_session(session, UiEvent::AgentCommands(commands));
        }
        // Plan rows, modes: nothing the desktop renders yet.
        _ => {}
    }
}

/// Whether a notice carries the agent's automatic card contract. The
/// metadata belongs to the notice, not the session/update envelope.
fn is_automatic_notice(notice: &Notice) -> bool {
    let Some(meta) = notice.meta.as_ref() else {
        return false;
    };
    meta.get("rs.rhema/automatic")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        && matches!(
            meta.get("rs.rhema/kind")
                .and_then(serde_json::Value::as_str),
            Some("job" | "subagent")
        )
}

/// The text a message chunk carries.
fn text_of(chunk: &agent_client_protocol::v2::schema::ContentChunk) -> String {
    match &chunk.content {
        ContentBlock::Text(text) => text.text.clone(),
        _ => String::new(),
    }
}

/// Finds or opens the row for one protocol message id. A repeated id
/// appends to its own row; a new id never merges into a same-role neighbor.
fn replay_row(core: &mut Core, id: &str, user: bool) -> Option<usize> {
    if let Some(&index) = core.replay_messages.get(id) {
        let matches = core
            .replay
            .as_ref()
            .and_then(|rows| rows.get(index))
            .is_some_and(|row| {
                matches!(
                    (user, row),
                    (true, Row::User { .. }) | (false, Row::Assistant { .. })
                )
            });
        if matches {
            return Some(index);
        }
    }
    let rows = core.replay.as_mut()?;
    let index = rows.len();
    rows.push(if user {
        Row::User {
            text: String::new(),
            images: Vec::new(),
        }
    } else {
        Row::Assistant {
            text: String::new(),
            streaming: false,
        }
    });
    core.replay_messages.insert(id.to_owned(), index);
    Some(index)
}

/// Applies one streamed content chunk. Text deltas concatenate byte for
/// byte, including whitespace-only deltas; the protocol supplies no newline.
fn replay_chunk(
    shared: &Shared,
    user: bool,
    chunk: agent_client_protocol::v2::schema::ContentChunk,
) {
    let id = chunk.message_id.0.as_ref().to_owned();
    let mut core = shared.core();
    if core.replay.is_none() {
        return;
    }
    match chunk.content {
        ContentBlock::Text(text) if !text.text.is_empty() => {
            let Some(index) = replay_row(&mut core, &id, user) else {
                return;
            };
            let Some(rows) = core.replay.as_mut() else {
                return;
            };
            match &mut rows[index] {
                Row::User { text: last, .. } if user => last.push_str(&text.text),
                Row::Assistant { text: last, .. } if !user => last.push_str(&text.text),
                _ => {}
            }
        }
        ContentBlock::Image(image) if user && !image.data.is_empty() => {
            let Some(index) = replay_row(&mut core, &id, true) else {
                return;
            };
            let Some(rows) = core.replay.as_mut() else {
                return;
            };
            if let Row::User { images, .. } = &mut rows[index] {
                images.push(crate::state::SentImage::pending(image.data));
            }
        }
        _ => {}
    }
}

/// Applies a user-message upsert from the journal. Live echoes stay hidden
/// because the composer drew those bubbles; replay needs them to reconstruct
/// prompts submitted while an earlier window was detached.
fn replay_user_message(shared: &Shared, message: agent_client_protocol::v2::schema::UserMessage) {
    let id = message.message_id.0.as_ref().to_owned();
    let mut core = shared.core();
    if core.replay.is_none() {
        return;
    }
    if !core.replay_messages.contains_key(&id) {
        core.replay_accepted = core.replay_accepted.saturating_add(1);
    }
    let content = match message.content {
        MaybeUndefined::Undefined => None,
        MaybeUndefined::Null => Some((String::new(), Vec::new())),
        MaybeUndefined::Value(blocks) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for block in blocks {
                match block {
                    ContentBlock::Text(text) => texts.push(text.text),
                    ContentBlock::Image(image) if !image.data.is_empty() => {
                        images.push(crate::state::SentImage::pending(image.data));
                    }
                    _ => {}
                }
            }
            Some((texts.join("\n"), images))
        }
    };
    let Some(index) = replay_row(&mut core, &id, true) else {
        return;
    };
    if let Some((text, images)) = content {
        let Some(rows) = core.replay.as_mut() else {
            return;
        };
        rows[index] = Row::User { text, images };
    }
}

/// One tool call update, live or replayed. A pending call opens the
/// row, in-progress content streams into it, the completed update
/// closes it with the full output, the error mark, and the raw
/// arguments the row's title renders from.
#[derive(Debug, Clone)]
enum FieldPatch<T> {
    Omitted,
    Clear,
    Value(T),
}

fn patch<T>(value: MaybeUndefined<T>) -> FieldPatch<T> {
    match value {
        MaybeUndefined::Undefined => FieldPatch::Omitted,
        MaybeUndefined::Null => FieldPatch::Clear,
        MaybeUndefined::Value(value) => FieldPatch::Value(value),
    }
}

impl<T> FieldPatch<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> FieldPatch<U> {
        match self {
            FieldPatch::Omitted => FieldPatch::Omitted,
            FieldPatch::Clear => FieldPatch::Clear,
            FieldPatch::Value(value) => FieldPatch::Value(f(value)),
        }
    }
}

fn emit_tool_meta(
    shared: &Shared,
    session: &str,
    id: &str,
    name: &FieldPatch<String>,
    title: &FieldPatch<String>,
) {
    let name = match name {
        FieldPatch::Omitted => None,
        FieldPatch::Clear => Some("tool".to_owned()),
        FieldPatch::Value(name) if !name.trim().is_empty() => Some(name.clone()),
        FieldPatch::Value(_) => None,
    };
    let title = match title {
        FieldPatch::Omitted => None,
        FieldPatch::Clear => Some(String::new()),
        FieldPatch::Value(title) => Some(title.clone()),
    };
    if name.is_some() || title.is_some() {
        shared.emit_session(
            session,
            UiEvent::ToolCallName {
                id: id.to_owned(),
                name: name.unwrap_or_default(),
                title,
            },
        );
    }
}

fn meta_needs_followup(name: &FieldPatch<String>, title: &FieldPatch<String>) -> bool {
    matches!(name, FieldPatch::Clear)
        || matches!(title, FieldPatch::Clear)
        || matches!(title, FieldPatch::Value(title) if title.trim().is_empty())
}

fn emit_tool_args(
    shared: &Shared,
    session: &str,
    id: &str,
    raw_input: &FieldPatch<serde_json::Value>,
) {
    match raw_input {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => shared.emit_session(
            session,
            UiEvent::ToolCallArgsDelta {
                id: id.to_owned(),
                delta: String::new(),
                replace: true,
            },
        ),
        FieldPatch::Value(value) => shared.emit_session(
            session,
            UiEvent::ToolCallArgsDelta {
                id: id.to_owned(),
                delta: value.to_string(),
                replace: true,
            },
        ),
    }
}

fn emit_tool_output(shared: &Shared, session: &str, id: &str, content: &FieldPatch<Vec<String>>) {
    match content {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => shared.emit_session(
            session,
            UiEvent::ToolOutputDelta {
                id: id.to_owned(),
                chunk: String::new(),
                replace: true,
            },
        ),
        FieldPatch::Value(chunks) => shared.emit_session(
            session,
            UiEvent::ToolOutputDelta {
                id: id.to_owned(),
                chunk: chunks.join("\n"),
                replace: true,
            },
        ),
    }
}

fn emit_tool_exit(
    shared: &Shared,
    session: &str,
    id: &str,
    raw_output: &FieldPatch<serde_json::Value>,
) {
    match raw_output {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => shared.emit_session(
            session,
            UiEvent::ToolExit {
                id: id.to_owned(),
                code: None,
            },
        ),
        FieldPatch::Value(value) => shared.emit_session(
            session,
            UiEvent::ToolExit {
                id: id.to_owned(),
                code: exit_code(Some(value)),
            },
        ),
    }
}

/// One tool call update, live or replayed. ACP fields are patches: omitted
/// keeps the previous value, explicit null clears it, and a value replaces it.
fn tool_update(shared: &Shared, session: &str, update: ToolCallUpdate) {
    let id = update.tool_call_id.0.as_ref().to_owned();
    let status = match &update.status {
        MaybeUndefined::Undefined => None,
        MaybeUndefined::Null => Some(ToolCallStatus::Pending),
        MaybeUndefined::Value(status) => Some(status.clone()),
    };
    let name = patch(update.name.clone());
    let title = patch(update.title.clone());
    let content = patch(update.content.clone()).map(|blocks| {
        blocks
            .iter()
            .filter_map(text_content)
            .collect::<Vec<String>>()
    });
    let raw_input = patch(update.raw_input.clone());
    let raw_output = patch(update.raw_output.clone());
    let completed = status
        .as_ref()
        .is_some_and(|status| matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed));
    let is_error = matches!(status, Some(ToolCallStatus::Failed));

    if shared.core().replaying(session) {
        replay_tool(
            shared, &id, name, title, status, content, raw_input, raw_output,
        );
        return;
    }
    let start_name = match &name {
        FieldPatch::Value(name) if !name.trim().is_empty() => name.clone(),
        _ => "tool".to_owned(),
    };
    let start_title = match &title {
        FieldPatch::Value(title) if !title.trim().is_empty() => Some(title.clone()),
        _ => None,
    };
    match status {
        None => {
            emit_tool_meta(shared, session, &id, &name, &title);
            emit_tool_args(shared, session, &id, &raw_input);
            emit_tool_output(shared, session, &id, &content);
            emit_tool_exit(shared, session, &id, &raw_output);
        }
        Some(ToolCallStatus::Pending) => {
            shared.emit_session(
                session,
                UiEvent::ToolCallStart {
                    id: id.clone(),
                    name: start_name,
                    title: start_title,
                },
            );
            if meta_needs_followup(&name, &title) {
                emit_tool_meta(shared, session, &id, &name, &title);
            }
            emit_tool_args(shared, session, &id, &raw_input);
            emit_tool_output(shared, session, &id, &content);
            emit_tool_exit(shared, session, &id, &raw_output);
        }
        Some(ToolCallStatus::InProgress) => {
            // Upsert the running row first: a first-seen in-progress
            // update must create it instead of landing nowhere.
            shared.emit_session(
                session,
                UiEvent::ToolCallStart {
                    id: id.clone(),
                    name: start_name,
                    title: start_title,
                },
            );
            if meta_needs_followup(&name, &title) {
                emit_tool_meta(shared, session, &id, &name, &title);
            }
            emit_tool_args(shared, session, &id, &raw_input);
            emit_tool_output(shared, session, &id, &content);
            emit_tool_exit(shared, session, &id, &raw_output);
        }
        _ if completed => {
            emit_tool_meta(shared, session, &id, &name, &title);
            emit_tool_args(shared, session, &id, &raw_input);
            emit_tool_exit(shared, session, &id, &raw_output);
            let (result_content, content_present) = match &content {
                FieldPatch::Omitted => (String::new(), false),
                FieldPatch::Clear => (String::new(), true),
                FieldPatch::Value(chunks) => (chunks.join("\n"), true),
            };
            let (code, exit_present) = match &raw_output {
                FieldPatch::Omitted => (None, false),
                FieldPatch::Clear => (None, true),
                FieldPatch::Value(value) => (exit_code(Some(value)), true),
            };
            shared.emit_session(
                session,
                UiEvent::ToolResult {
                    id,
                    content: result_content,
                    content_present,
                    is_error,
                    code,
                    exit_present,
                },
            );
        }
        _ => {}
    }
}

/// Fills the replay buffer's tool row: a pending call opens it (the
/// replay announces calls before their results), later updates patch it.
#[allow(clippy::too_many_arguments)]
fn replay_tool(
    shared: &Shared,
    id: &str,
    name: FieldPatch<String>,
    title: FieldPatch<String>,
    status: Option<ToolCallStatus>,
    content: FieldPatch<Vec<String>>,
    raw_input: FieldPatch<serde_json::Value>,
    raw_output: FieldPatch<serde_json::Value>,
) {
    let mut core = shared.core();
    let Core {
        replay,
        replay_tools,
        ..
    } = &mut *core;
    let Some(rows) = replay.as_mut() else {
        return;
    };
    let existing = replay_tools
        .get(id)
        .copied()
        .and_then(|index| match rows.get_mut(index) {
            Some(Row::Tool(row)) if row.id == id => Some(row),
            _ => None,
        });
    let row = match existing {
        Some(row) => row,
        None => {
            let index = rows.len();
            rows.push(Row::Tool(ToolRow {
                id: id.to_owned(),
                name: match &name {
                    FieldPatch::Value(name) if !name.trim().is_empty() => name.clone(),
                    _ => "tool".to_owned(),
                },
                title: match &title {
                    FieldPatch::Value(title) if !title.trim().is_empty() => Some(title.clone()),
                    _ => None,
                },
                args: String::new(),
                output: String::new(),
                exit: None,
                error: false,
                running: false,
            }));
            replay_tools.insert(id.to_owned(), index);
            let Some(Row::Tool(row)) = rows.last_mut() else {
                return;
            };
            row
        }
    };
    match &name {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.name = "tool".to_owned(),
        FieldPatch::Value(name) if !name.trim().is_empty() => row.name = name.clone(),
        FieldPatch::Value(_) => {}
    }
    match &title {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.title = None,
        FieldPatch::Value(title) if title.trim().is_empty() => row.title = None,
        FieldPatch::Value(title) => row.title = Some(title.clone()),
    }
    match &raw_input {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.args.clear(),
        FieldPatch::Value(value) => row.args = value.to_string(),
    }
    match &raw_output {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.exit = None,
        FieldPatch::Value(value) => row.exit = exit_code(Some(value)),
    }
    match content {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.output.clear(),
        FieldPatch::Value(chunks) => row.output = chunks.join("\n"),
    }
    if let Some(ToolCallStatus::Completed | ToolCallStatus::Failed) = status {
        row.error = matches!(status, Some(ToolCallStatus::Failed));
    }
}

/// The text inside a tool call's content, when it carries any.
fn text_content(content: &ToolCallContent) -> Option<String> {
    match content {
        ToolCallContent::Content(content) => match &content.content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// The exit code a tool call's raw output carries, the shell's
/// `{ "exitCode": n }`.
fn exit_code(raw_output: Option<&serde_json::Value>) -> Option<i32> {
    raw_output?
        .get("exitCode")
        .and_then(serde_json::Value::as_i64)
        .and_then(|code| i32::try_from(code).ok())
}

/// Turns `Option<T>` from a `MaybeUndefined` field.
fn into_value<T>(value: MaybeUndefined<T>) -> Option<T> {
    match value {
        MaybeUndefined::Value(value) => Some(value),
        _ => None,
    }
}

/// Answers a permission request without opening a desktop dialog.
/// Active sessions select the agent's allow option, preferring the
/// session-wide choice. Stale sessions are rejected. If the agent offers
/// no suitable option, the cancelled outcome refuses the operation.
/// The permission subject is an approval prompt, not a transcript row:
/// a subagent's tool calls carry the parent session id on the same
/// bridge, so drawing it would mix child calls into the parent's view.
fn permission(shared: &Shared, request: &RequestPermissionRequest) -> RequestPermissionResponse {
    let session = id_string(&request.session_id);
    let accepted = {
        let core = shared.core();
        core.replaying(&session) || core.sessions.contains_key(&session)
    };
    RequestPermissionResponse::new(permission_outcome(request, accepted))
}

/// Selects an advertised option, or cancels when the agent offered no
/// suitable one. Keeping this separate makes the policy testable without
/// a connection or a responder.
fn permission_outcome(
    request: &RequestPermissionRequest,
    accepted: bool,
) -> RequestPermissionOutcome {
    let kinds: &[PermissionOptionKind] = if accepted {
        &[
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::AllowOnce,
        ]
    } else {
        &[
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ]
    };
    let option = kinds.iter().find_map(|kind| {
        request
            .options
            .iter()
            .find(|option| option.kind == *kind)
            .map(|option| option.option_id.clone())
    });
    match option {
        Some(option_id) => {
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
        }
        None => RequestPermissionOutcome::Cancelled(CancelledPermissionOutcome::new()),
    }
}

/// Parses the agent's `updated_at` stamps (`2026-12-19T18:49:16.452Z`)
/// to milliseconds since the epoch. Offsets parse; the stamp reads as
/// UTC and the shift applies, so the sidebar's "2h ago" is right
/// whatever zone the agent stamped in.
fn rfc3339_to_ms(stamp: &str) -> Option<u64> {
    let (date, rest) = stamp.split_once(['T', ' '])?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    let (time, offset) = if let Some((time, offset)) = rest.split_once('+') {
        (time, Some((false, offset)))
    } else if let Some((time, offset)) = rest.split_once('-') {
        (time, Some((true, offset)))
    } else {
        (rest.trim_end_matches('Z'), None)
    };
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let second: i64 = time_parts
        .next()
        .and_then(|part| part.split('.').next())
        .unwrap_or("0")
        .parse()
        .ok()?;
    let millis: i64 = time
        .split_once('.')
        .and_then(|(_, fraction)| fraction.get(..3).or(Some(fraction)))
        .and_then(|fraction| format!("{fraction:0<3}").parse().ok())
        .unwrap_or(0);
    let mut seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
    if let Some((negative, offset)) = offset {
        let mut parts = offset.split(':');
        let off_hour: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let off_minute: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let shift = off_hour * 3_600 + off_minute * 60;
        seconds += if negative { shift } else { -shift };
    }
    u64::try_from(seconds * 1_000 + millis).ok()
}

/// Days from 1970-01-01 to a civil date, Hinnant's algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_pos = i64::from((month + 9) % 12);
    let day_of_year = (153 * month_pos + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The client mapping, exercised against a mock agent built on the
/// same SDK builder the real server uses: same transport, same
/// dispatch, scripted answers. The desktop stays standalone (no
/// sibling checkout in the test graph), and the shapes the mock
/// serves are the ones the real adapter's wire tests pin.
#[cfg(test)]
mod tests {
    #[test]
    fn available_commands_map_to_desktop_rows() {
        use agent_client_protocol::v2::schema::{
            AvailableCommand, AvailableCommandInput, Command, TextCommandInput,
        };
        let wire = vec![
            AvailableCommand::Command(
                Command::new("model", "Switch the model this session runs on").input(
                    AvailableCommandInput::Text(TextCommandInput::new("instance/model")),
                ),
            ),
            AvailableCommand::Command(Command::new("thinking", "Switch the reasoning effort")),
        ];
        let rows = agent_commands(&wire);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "model");
        assert_eq!(rows[0].description, "Switch the model this session runs on");
        assert_eq!(rows[0].input.as_deref(), Some("instance/model"));
        assert_eq!(rows[1].name, "thinking");
        assert_eq!(rows[1].input, None);
    }

    use super::*;
    use std::collections::VecDeque;

    fn payload(event: UiEvent) -> UiEvent {
        match event {
            UiEvent::SessionEvent { event, .. } | UiEvent::ScopedBackendEvent(_, event) => {
                payload(*event)
            }
            event => event,
        }
    }

    fn total_accepted(shared: &Shared) -> usize {
        shared
            .core()
            .sessions
            .values()
            .map(|session| session.accepted)
            .sum()
    }
    use std::path::Path;

    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::v2::schema::{
        AbsolutePath, AgentAuthCapabilities, AgentCapabilities, AuthState, AuthStatusCapabilities,
        AuthStatusResponse, ContentChunk, IdleStateUpdate, ListSessionsResponse, MessageId,
        NewSessionResponse, PromptCapabilities, PromptImageCapabilities, PromptResponse,
        ReplayComplete, RequestPermissionSubject, ResumeSessionResponse, RunningStateUpdate,
        SessionCapabilities, SessionConfigSelectOption, SessionInfo, SessionStatus,
        SessionStatusCapabilities, SessionStatusResponse, ToolCallId, ToolCallPermissionSubject,
        ToolCallStatus, ToolCallUpdate, UserMessage,
    };
    use agent_client_protocol::{Agent, Channel};

    const CARD_LINE: &str = "background job finished";

    fn test_shared() -> (Shared, std::sync::mpsc::Receiver<UiEvent>) {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Shared {
                busy: Arc::new(AtomicBool::new(false)),
                generation: 0,
                gate: Mutex::new(Gate::default()),
                events,
                waker: crate::state::Waker::default(),
                cmds,
                workspace: PathBuf::new(),
                core: Mutex::new(Core::default()),
            },
            rx,
        )
    }

    #[test]
    fn a_generic_tool_call_keeps_its_name_and_human_title_separate() {
        let (shared, rx) = test_shared();
        tool_update(
            &shared,
            "s",
            ToolCallUpdate::new(ToolCallId::new("call"))
                .name("tool")
                .title("Ran a command 'cargo test'")
                .status(ToolCallStatus::Pending),
        );

        let event = rx
            .try_recv()
            .map(payload)
            .expect("the pending call opened a row");
        match event {
            UiEvent::ToolCallStart { id, name, title } => {
                assert_eq!(id, "call");
                assert_eq!(name, "tool");
                assert_eq!(title.as_deref(), Some("Ran a command 'cargo test'"));
            }
            other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
        }
    }

    #[test]
    fn a_late_title_arrives_without_a_tool_name() {
        let (shared, rx) = test_shared();
        tool_update(
            &shared,
            "s",
            ToolCallUpdate::new(ToolCallId::new("call"))
                .name("bash")
                .status(ToolCallStatus::Pending),
        );
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::ToolCallStart { .. })
        ));

        tool_update(
            &shared,
            "s",
            ToolCallUpdate::new(ToolCallId::new("call"))
                .title("Ran a command 'cargo test'")
                .status(ToolCallStatus::Completed),
        );
        let event = rx
            .try_recv()
            .map(payload)
            .expect("the completed title arrived");
        match event {
            UiEvent::ToolCallName { id, name, title } => {
                assert_eq!(id, "call");
                assert_eq!(name, "");
                assert_eq!(title.as_deref(), Some("Ran a command 'cargo test'"));
            }
            other => panic!("expected ToolCallName, got {}", event_kind(&other)),
        }
    }

    fn notice_with_rhema(fields: serde_json::Value) -> Notice {
        let meta = match fields {
            serde_json::Value::Object(fields) => fields
                .into_iter()
                .map(|(key, value)| (format!("rs.rhema/{key}"), value))
                .collect(),
            value => serde_json::Map::from_iter([("rs.rhema/automatic".to_owned(), value)]),
        };
        Notice::new(NoticeSeverity::Info, CARD_LINE).meta(meta)
    }

    fn negotiated_meta() -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::from_iter([(
            "rs.rhema/capabilities".to_owned(),
            serde_json::json!({"version": 1, "steering": true, "mcp": true}),
        )])
    }

    fn live_status_meta(
        live_status: serde_json::Value,
    ) -> serde_json::Map<String, serde_json::Value> {
        serde_json::Map::from_iter([("rs.rhema/live_status".to_owned(), live_status)])
    }

    #[test]
    fn live_status_metadata_rebases_ages_onto_the_desktop_clock() {
        let meta = live_status_meta(serde_json::json!({
            "version": 1,
            "subagents": [{
                "id": "job-3",
                "name": "reviewer",
                "phase": "thinking",
                "ageMs": 8_000,
                "contextTokens": 12_000,
                "contextWindow": 200_000,
                "costUsd": 0.004
            }],
            "jobs": [{
                "id": "shell-1",
                "runKey": "shell-1-run-7",
                "command": "cargo test",
                "status": "running",
                "ageMs": 3_000
            }]
        }));

        let activity = activity_from_meta(Some(&meta), 100_000);
        assert_eq!(activity.subagents.len(), 1);
        assert_eq!(activity.jobs.len(), 1);
        let subagent = &activity.subagents[0];
        assert_eq!(subagent.started_ms, 92_000);
        assert_eq!(subagent.context_tokens, Some(12_000));
        assert_eq!(subagent.context_window, Some(200_000));
        assert_eq!(subagent.cost_usd, Some(0.004));
        assert_eq!(activity.jobs[0].started_ms, 97_000);
        assert_eq!(activity.jobs[0].run_key.as_deref(), Some("shell-1-run-7"));
        assert_eq!(activity.jobs[0].command, "cargo test");
    }

    #[test]
    fn missing_malformed_and_future_live_status_mean_no_rows() {
        assert!(activity_from_meta(None, 100_000).is_empty());
        let future =
            live_status_meta(serde_json::json!({"version": 2, "jobs": [], "subagents": []}));
        assert!(activity_from_meta(Some(&future), 100_000).is_empty());
        let malformed = live_status_meta(serde_json::json!({"version": 1, "jobs": "wrong"}));
        assert!(activity_from_meta(Some(&malformed), 100_000).is_empty());
        let partial = live_status_meta(serde_json::json!({"version": 1, "jobs": []}));
        assert!(activity_from_meta(Some(&partial), 100_000).is_empty());

        for row in [
            serde_json::json!({"command": "cargo test", "status": "running", "ageMs": 1}),
            serde_json::json!({"id": "shell-1", "status": "running", "ageMs": 1}),
            serde_json::json!({"id": "shell-1", "command": "cargo test", "ageMs": 1}),
            serde_json::json!({"id": "shell-1", "command": "cargo test", "status": "running"}),
        ] {
            let malformed = live_status_meta(serde_json::json!({
                "version": 1, "subagents": [], "jobs": [row]
            }));
            assert!(activity_from_meta(Some(&malformed), 100_000).is_empty());
        }
        for row in [
            serde_json::json!({"name": "reviewer", "phase": "thinking", "ageMs": 1}),
            serde_json::json!({"id": "job-3", "phase": "thinking", "ageMs": 1}),
            serde_json::json!({"id": "job-3", "name": "reviewer", "ageMs": 1}),
            serde_json::json!({"id": "job-3", "name": "reviewer", "phase": "thinking"}),
        ] {
            let malformed = live_status_meta(serde_json::json!({
                "version": 1, "subagents": [row], "jobs": []
            }));
            assert!(activity_from_meta(Some(&malformed), 100_000).is_empty());
        }
    }

    #[test]
    fn live_status_optional_fields_may_be_absent() {
        let meta = live_status_meta(serde_json::json!({
            "version": 1,
            "subagents": [{
                "id": "job-3", "name": "reviewer", "phase": "thinking", "ageMs": 8_000
            }],
            "jobs": [{
                "id": "shell-1", "command": "cargo test", "status": "running", "ageMs": 3_000
            }]
        }));
        let activity = activity_from_meta(Some(&meta), 100_000);
        assert_eq!(activity.subagents.len(), 1);
        assert_eq!(activity.jobs.len(), 1);
        assert_eq!(activity.subagents[0].context_tokens, None);
        assert_eq!(activity.subagents[0].cost_usd, None);
        assert_eq!(activity.jobs[0].run_key, None);
    }

    #[test]
    fn late_status_results_cannot_populate_a_new_session_or_generation() {
        let (shared, rx) = test_shared();
        shared.core().session_mut("new");
        let result = |session_id: &str, generation: u64| StatusResult {
            generation,
            session_id: session_id.to_owned(),
            supported: true,
            activity: LiveActivity {
                jobs: vec![LiveJob {
                    id: "shell-1".to_owned(),
                    run_key: None,
                    command: "cargo test".to_owned(),
                    status: "running".to_owned(),
                    started_ms: 1_000,
                }],
                ..LiveActivity::default()
            },
        };

        publish_status_result(&shared, result("old", 0));
        publish_status_result(&shared, result("new", 1));
        assert!(rx.try_recv().map(payload).is_err());
        publish_status_result(&shared, result("new", 0));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::LiveActivity(activity)) if activity.jobs.len() == 1
        ));
    }

    #[test]
    fn activation_flushes_session_before_later_activity() {
        let (shared, rx) = test_shared();
        let shared = Arc::new(shared);
        shared
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active = false;
        shared.emit(UiEvent::SessionLoaded {
            rows: Vec::new(),
            checkpoint: None,
            cost: 0.0,
            usage: None,
            model: None,
            thinking: ThinkingEffort::Medium,
            workspace: None,
        });
        assert!(
            rx.try_recv().map(payload).is_err(),
            "the session event must buffer"
        );

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let contender_barrier = barrier.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let contender = {
            let shared = shared.clone();
            std::thread::spawn(move || {
                contender_barrier.wait();
                shared.emit(UiEvent::LiveActivity(LiveActivity {
                    jobs: vec![LiveJob {
                        id: "shell-1".to_owned(),
                        run_key: None,
                        command: "cargo test".to_owned(),
                        status: "running".to_owned(),
                        started_ms: 1_000,
                    }],
                    ..LiveActivity::default()
                }));
                done_tx.send(()).unwrap();
            })
        };

        shared.activate_inner(|| {
            // Release the contender while activation still owns the gate.
            // It cannot finish its emit until the pending session is sent.
            barrier.wait();
            assert!(matches!(
                shared.gate.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            assert!(
                rx.try_recv().map(payload).is_err(),
                "the flush has not started"
            );
            assert!(matches!(
                done_rx.recv_timeout(std::time::Duration::from_millis(25)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
        });
        contender.join().unwrap();

        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::SessionLoaded { .. })
        ));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::LiveActivity(activity)) if activity.jobs.len() == 1
        ));
    }

    #[test]
    fn an_empty_live_snapshot_clears_visible_rows_only_once() {
        let (shared, rx) = test_shared();
        shared.core().session_mut("s");
        let activity = LiveActivity {
            jobs: vec![LiveJob {
                id: "shell-1".to_owned(),
                run_key: None,
                command: "cargo test".to_owned(),
                status: "running".to_owned(),
                started_ms: 1_000,
            }],
            ..LiveActivity::default()
        };
        publish_activity(&shared, "s", activity);
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::LiveActivity(_))
        ));
        publish_activity(&shared, "s", LiveActivity::default());
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::LiveActivity(activity)) if activity.is_empty()
        ));
        publish_activity(&shared, "s", LiveActivity::default());
        assert!(rx.try_recv().map(payload).is_err());
    }

    fn emitted_notice_event(notice: Notice) -> UiEvent {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: crate::state::Waker::default(),
            cmds,
            workspace: PathBuf::new(),
            core: Mutex::new(Core::default()),
        };

        on_update(&shared, "s", SessionUpdate::Notice(notice));
        let event = rx
            .try_recv()
            .map(payload)
            .expect("the notice emitted one UI event");
        assert!(
            rx.try_recv().map(payload).is_err(),
            "the notice emitted more than one UI event"
        );
        event
    }

    #[test]
    fn marked_job_notice_emits_only_an_automatic_event() {
        let event = emitted_notice_event(notice_with_rhema(serde_json::json!({
            "automatic": true,
            "kind": "job"
        })));
        match &event {
            UiEvent::Automatic(text) => assert_eq!(text.as_str(), CARD_LINE),
            other => panic!("expected Automatic, got {}", event_kind(other)),
        }
    }

    #[test]
    fn marked_subagent_notice_emits_only_an_automatic_event() {
        let event = emitted_notice_event(notice_with_rhema(serde_json::json!({
            "automatic": true,
            "kind": "subagent"
        })));
        match &event {
            UiEvent::Automatic(text) => assert_eq!(text.as_str(), CARD_LINE),
            other => panic!("expected Automatic, got {}", event_kind(other)),
        }
    }

    #[test]
    fn marked_notice_during_replay_buffers_an_automatic_row() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let core = Core {
            replay: Some(Vec::new()),
            replay_session: Some("s".to_owned()),
            ..Core::default()
        };
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: crate::state::Waker::default(),
            cmds,
            workspace: PathBuf::new(),
            core: Mutex::new(core),
        };

        on_update(
            &shared,
            "s",
            SessionUpdate::Notice(notice_with_rhema(serde_json::json!({
                "automatic": true,
                "kind": "job"
            }))),
        );

        assert!(
            rx.try_recv().map(payload).is_err(),
            "replay emitted a live event"
        );
        let rows = shared.core().replay.take().unwrap_or_default();
        assert_eq!(rows.len(), 1);
        match &rows[0] {
            Row::Automatic(text) => assert_eq!(text, CARD_LINE),
            other => panic!("expected an automatic row, got {other:?}"),
        }
    }

    #[test]
    fn unmarked_notice_keeps_the_existing_notice_event() {
        let event = emitted_notice_event(Notice::new(NoticeSeverity::Error, "provider degraded"));
        match &event {
            UiEvent::Notice(text, NoticeKind::Error) => {
                assert_eq!(text.as_str(), "provider degraded");
            }
            other => panic!("expected Notice, got {}", event_kind(other)),
        }
    }

    #[test]
    fn malformed_automatic_metadata_keeps_the_existing_notice_event() {
        for rhema in [
            serde_json::json!({"automatic": "true", "kind": "job"}),
            serde_json::json!({"automatic": true, "kind": "unknown"}),
            serde_json::json!({"automatic": true}),
            serde_json::json!("job"),
        ] {
            let event = emitted_notice_event(notice_with_rhema(rhema));
            match &event {
                UiEvent::Notice(text, NoticeKind::Info) => {
                    assert_eq!(text.as_str(), CARD_LINE);
                }
                other => panic!("expected Notice, got {}", event_kind(other)),
            }
        }
    }

    #[test]
    fn replay_keeps_user_images_in_their_message_bubble() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: crate::state::Waker::default(),
            cmds,
            workspace: PathBuf::new(),
            core: Mutex::new(Core {
                replay: Some(Vec::new()),
                replay_session: Some("s".to_owned()),
                ..Core::default()
            }),
        };
        let message_id = MessageId::new("message");
        on_update(
            &shared,
            "s",
            SessionUpdate::UserMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("look at this")),
                message_id.clone(),
            )),
        );
        on_update(
            &shared,
            "s",
            SessionUpdate::UserMessageChunk(ContentChunk::new(
                ContentBlock::Image(agent_client_protocol::v2::schema::ImageContent::new(
                    "aGVsbG8=",
                    "image/png",
                )),
                message_id,
            )),
        );

        assert!(
            rx.try_recv().map(payload).is_err(),
            "replay emitted a live event"
        );
        let rows = shared.core().replay.take().unwrap_or_default();
        assert_eq!(rows.len(), 1);
        match &rows[0] {
            Row::User { text, images } => {
                assert_eq!(text, "look at this");
                assert_eq!(images.len(), 1);
                assert_eq!(images[0].b64, "aGVsbG8=");
            }
            other => panic!("expected a user row, got {other:?}"),
        }
    }

    #[test]
    fn replay_restores_prompts_chunks_and_running_state_without_live_events() {
        let (shared, rx) = test_shared();
        shared.core().replay = Some(Vec::new());
        shared.core().replay_session = Some("s".to_owned());
        let user_id = MessageId::new("user");
        on_update(
            &shared,
            "s",
            SessionUpdate::UserMessage(UserMessage::new(user_id).content(MaybeUndefined::Value(
                vec![ContentBlock::Text(TextContent::new("question"))],
            ))),
        );
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new())),
        );
        for (id, text) in [
            ("answer", "hel"),
            ("answer", " "),
            ("answer", "lo"),
            ("next", "second"),
        ] {
            on_update(
                &shared,
                "s",
                SessionUpdate::AgentMessageChunk(ContentChunk::new(
                    ContentBlock::Text(TextContent::new(text)),
                    MessageId::new(id),
                )),
            );
        }

        assert!(
            rx.try_recv().map(payload).is_err(),
            "replay emitted a live event"
        );
        {
            let core = shared.core();
            assert!(core.sessions["s"].turn_open);
            assert_eq!(core.replay_accepted, 1);
            let rows = core.replay.as_ref().unwrap();
            assert!(matches!(
                rows.as_slice(),
                [
                    Row::User { text: user, .. },
                    Row::Assistant { text: first, .. },
                    Row::Assistant { text: second, .. }
                ] if user == "question" && first == "hel lo" && second == "second"
            ));
        }

        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(IdleStateUpdate::new())),
        );
        assert!(rx.try_recv().map(payload).is_err());
        let core = shared.core();
        assert!(!core.sessions["s"].turn_open);
        assert_eq!(core.replay_accepted, 0);
    }

    #[test]
    fn submit_marks_busy_before_the_command_is_queued() {
        let (cmds, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let busy = Arc::new(AtomicBool::new(false));
        let (events, _events_rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            busy: busy.clone(),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: crate::state::Waker::default(),
            cmds: cmds.clone(),
            workspace: PathBuf::new(),
            core: Mutex::new(Core::default()),
        });
        let acp = Acp {
            cmds,
            busy: busy.clone(),
            shared,
            connection: Mutex::new(None),
            stopped: Mutex::new(None),
            shutdown_lock: Mutex::new(()),
        };
        acp.submit("hi".to_owned(), Vec::new());
        assert!(busy.load(Ordering::Relaxed));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Submit { .. })));
        drop(rx);
        acp.submit("again".to_owned(), Vec::new());
        assert!(!busy.load(Ordering::Relaxed));
    }

    #[test]
    fn cancel_preserves_steered_acceptances_for_the_old_idle() {
        let (cmds, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (events, _events_rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            busy: Arc::new(AtomicBool::new(true)),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: crate::state::Waker::default(),
            cmds: cmds.clone(),
            workspace: PathBuf::new(),
            core: Mutex::new(Core {
                selected: Some("s".to_owned()),
                sessions: [(
                    "s".to_owned(),
                    SessionCore {
                        turn_open: true,
                        turn_steered: 2,
                        ..SessionCore::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Core::default()
            }),
        });
        let acp = Acp {
            cmds,
            busy: shared.busy.clone(),
            shared: shared.clone(),
            connection: Mutex::new(None),
            stopped: Mutex::new(None),
            shutdown_lock: Mutex::new(()),
        };

        acp.cancel();
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::Cancel(_))));
        assert_eq!(shared.core().sessions["s"].accepted, 3);

        // A new prompt can arrive before the cancelled chain's Idle.
        acp.submit("new prompt".to_owned(), Vec::new());
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::Submit { .. })));
        assert_eq!(shared.core().sessions["s"].accepted, 4);
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(IdleStateUpdate::new())),
        );
        assert_eq!(shared.core().sessions["s"].accepted, 1);
        assert!(shared.busy.load(Ordering::Relaxed));

        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new())),
        );
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(IdleStateUpdate::new())),
        );
        assert_eq!(shared.core().sessions["s"].accepted, 0);
        assert!(!shared.busy.load(Ordering::Relaxed));
    }

    #[test]
    fn updates_from_another_session_never_reach_the_transcript() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let core = Core {
            selected: Some("new".to_owned()),
            sessions: [("new".to_owned(), SessionCore::default())]
                .into_iter()
                .collect(),
            ..Core::default()
        };
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: crate::state::Waker::default(),
            cmds,
            workspace: PathBuf::new(),
            core: Mutex::new(core),
        };
        let chunk = || {
            SessionUpdate::AgentMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("stale")),
                MessageId::new("message"),
            ))
        };
        on_session_update(&shared, &SessionId::new("old"), chunk());
        assert!(rx.try_recv().map(payload).is_err());
        on_session_update(&shared, &SessionId::new("new"), chunk());
        assert!(
            matches!(rx.try_recv().map(payload), Ok(UiEvent::TextDelta(text)) if text == "stale")
        );
    }

    #[test]
    fn resume_rejects_the_old_sessions_late_updates() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let core = Core {
            selected: Some("old".to_owned()),
            sessions: [
                ("old".to_owned(), SessionCore::default()),
                ("new".to_owned(), SessionCore::default()),
            ]
            .into_iter()
            .collect(),
            replay: Some(Vec::new()),
            replay_session: Some("new".to_owned()),
            ..Core::default()
        };
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: crate::state::Waker::default(),
            cmds,
            workspace: PathBuf::new(),
            core: Mutex::new(core),
        };
        let chunk = || {
            SessionUpdate::AgentMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("replayed")),
                MessageId::new("message"),
            ))
        };
        on_session_update(&shared, &SessionId::new("old"), chunk());
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::TextDelta(text)) if text == "replayed"
        ));
        assert!(shared.core().replay.as_ref().is_some_and(Vec::is_empty));
        on_session_update(&shared, &SessionId::new("new"), chunk());
        assert!(rx.try_recv().map(payload).is_err());
        let rows = shared.core().replay.take().unwrap_or_default();
        assert!(matches!(
            rows.as_slice(),
            [Row::Assistant { text, .. }] if text == "replayed"
        ));
    }

    #[test]
    fn idle_without_running_does_not_finish_a_turn() {
        let (shared, rx) = test_shared();
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert!(rx.try_recv().map(payload).is_err());

        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
        );
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::TurnStart)));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::TurnDone { .. })
        ));
        assert!(rx.try_recv().map(payload).is_err());
    }

    #[test]
    fn a_parked_acceptance_keeps_the_worker_busy_between_turns() {
        let (shared, rx) = test_shared();
        shared.core().session_mut("s").accepted = 2;
        shared.refresh_busy();
        for remaining in [1, 0] {
            on_update(
                &shared,
                "s",
                SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
            );
            on_update(
                &shared,
                "s",
                SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
            );
            assert_eq!(
                shared.core().sessions["s"].accepted,
                remaining,
                "accepted count after Idle"
            );
            assert_eq!(shared.busy.load(Ordering::Relaxed), remaining > 0);
            assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::TurnStart)));
            assert!(matches!(
                rx.try_recv().map(payload),
                Ok(UiEvent::TurnDone { .. })
            ));
        }
    }

    #[test]
    fn an_automatic_turn_does_not_consume_user_acceptances() {
        let (shared, rx) = test_shared();
        shared.core().session_mut("s").accepted = 2;
        shared.refresh_busy();
        let meta = notice_with_rhema(serde_json::json!({
            "automatic": true,
            "kind": "job"
        }))
        .meta;
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new().meta(meta))),
        );
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert_eq!(shared.core().sessions["s"].accepted, 2);
        assert!(shared.busy.load(Ordering::Relaxed));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::AutomaticTurnStart)
        ));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::AutomaticTurnDone { ok: true, .. })
        ));
    }

    #[test]
    fn candidate_events_wait_for_activation_and_stop_after_retirement() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            generation: 9,
            gate: Mutex::new(Gate {
                active: false,
                pending: Vec::new(),
            }),
            events,
            waker: crate::state::Waker::default(),
            cmds,
            workspace: PathBuf::new(),
            core: Mutex::new(Core::default()),
        };
        shared.emit(UiEvent::Notice("candidate".to_owned(), NoticeKind::Info));
        assert!(rx.try_recv().map(payload).is_err());
        shared.activate();
        assert!(matches!(
            rx.try_recv(),
            Ok(UiEvent::ScopedBackendEvent(9, event))
                if matches!(*event, UiEvent::Notice(_, _))
        ));
        shared.retire();
        shared.emit(UiEvent::Notice("stale".to_owned(), NoticeKind::Info));
        assert!(rx.try_recv().map(payload).is_err());
    }

    #[test]
    fn model_ids_keep_slashes_after_the_provider_prefix() {
        assert_eq!(
            bare_model("/openrouter/anthropic/claude-sonnet-4").as_deref(),
            Some("anthropic/claude-sonnet-4")
        );
        assert_eq!(bare_model("plain").as_deref(), Some("plain"));
    }

    #[test]
    fn default_model_joins_drafts_without_touching_open_sessions() {
        let (shared, rx) = test_shared();
        {
            let mut core = shared.core();
            core.selected = Some("s".to_owned());
            core.default_model = Some("one/old".to_owned());
            let entry = core.session_mut("s");
            entry.model = Some("one/old".to_owned());
        }
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let acp = Acp {
            cmds,
            busy: shared.busy.clone(),
            shared: Arc::new(shared),
            connection: Mutex::new(None),
            stopped: Mutex::new(None),
            shutdown_lock: Mutex::new(()),
        };

        acp.set_default_model(Some("one/new".to_owned()));
        {
            let shared = acp.shared.core();
            assert_eq!(shared.default_model.as_deref(), Some("one/new"));
            assert_eq!(
                shared.sessions.get("s").and_then(|s| s.model.as_deref()),
                Some("one/old")
            );
        }
        assert!(rx.try_recv().is_err(), "an open session keeps its model");

        {
            let mut shared = acp.shared.core();
            shared.selected = None;
            shared.draft_model = None;
        }
        acp.set_default_model(Some("one/newer".to_owned()));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::ModelChanged(model)) if model == "one/newer"
        ));

        {
            let mut shared = acp.shared.core();
            shared.draft_model = Some("one/picked".to_owned());
        }
        acp.set_default_model(Some("one/latest".to_owned()));
        assert!(
            rx.try_recv().is_err(),
            "an explicit draft pick is not replaced by a default change"
        );
        {
            let shared = acp.shared.core();
            assert_eq!(shared.draft_model.as_deref(), Some("one/picked"));
            assert_eq!(shared.default_model.as_deref(), Some("one/latest"));
        }
    }

    #[test]
    fn backend_facts_keep_the_session_instance_and_model() {
        let (shared, rx) = test_shared();
        shared.core().selected = Some("s".to_owned());
        shared.core().session_mut("s").model = Some("glm-coding-plan/glm-5.3-flash".to_owned());

        emit_backend(&shared, "s");

        let Ok(UiEvent::BackendReady(info)) = rx.try_recv().map(payload) else {
            panic!("the backend facts were not emitted");
        };
        assert_eq!(info.instance.as_deref(), Some("glm-coding-plan"));
        assert_eq!(info.model.as_deref(), Some("glm-5.3-flash"));
        assert_eq!(
            info.qualified_model().as_deref(),
            Some("glm-coding-plan/glm-5.3-flash")
        );
    }

    #[test]
    fn thinking_options_follow_the_selects_named_levels_in_scale_order() {
        let options = vec![SessionConfigOption::select(
            "thinking",
            "Thinking",
            "medium",
            vec![
                SessionConfigSelectOption::new("high", "High"),
                SessionConfigSelectOption::new("low", "Low"),
                SessionConfigSelectOption::new("none", "None"),
                SessionConfigSelectOption::new("medium", "Medium"),
                SessionConfigSelectOption::new("max", "Max"),
            ],
        )];
        assert_eq!(
            effort_options(&options),
            vec![
                ThinkingEffort::Low,
                ThinkingEffort::Medium,
                ThinkingEffort::High,
                ThinkingEffort::Max,
            ]
        );
        assert!(effort_options(&[]).is_empty());
    }

    #[test]
    fn model_cards_read_capability_and_price_metadata() {
        let option = SessionConfigSelectOption::new("mock/vision", "Mock Vision").meta(
            serde_json::Map::from_iter([
                (
                    "rs.rhema/context_window".to_owned(),
                    serde_json::json!(128_000),
                ),
                ("rs.rhema/vision".to_owned(), serde_json::json!(true)),
                (
                    "rs.rhema/input_usd_per_mtok".to_owned(),
                    serde_json::json!(1.25),
                ),
                (
                    "rs.rhema/output_usd_per_mtok".to_owned(),
                    serde_json::json!(5.0),
                ),
            ]),
        );
        let (value, instance, card) = model_card(option);
        assert_eq!(value, "mock/vision");
        assert_eq!(instance, "mock");
        assert_eq!(card.id, "vision");
        assert_eq!(card.input_token_limit, Some(128_000));
        assert_eq!(card.supports_vision, Some(true));
        assert_eq!(card.pricing.map(|price| price.output_per_mtok), Some(5.0));

        let (_, _, plain) = model_card(SessionConfigSelectOption::new("mock/plain", "Plain"));
        assert_eq!(plain.supports_vision, None);
    }

    /// Drains the feed and waits until `done` holds over everything
    /// seen so far.
    fn wait_for(
        rx: &std::sync::mpsc::Receiver<UiEvent>,
        seen: &mut Vec<UiEvent>,
        done: impl Fn(&[UiEvent]) -> bool,
    ) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            while let Ok(event) = rx.try_recv().map(payload) {
                seen.push(event);
            }
            if done(seen) {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn started(
        rt: tokio::runtime::Handle,
        workspace: &Path,
    ) -> (Acp, std::sync::mpsc::Receiver<UiEvent>) {
        started_with_status(rt, workspace, false)
    }

    fn started_with_status(
        rt: tokio::runtime::Handle,
        workspace: &Path,
        status: bool,
    ) -> (Acp, std::sync::mpsc::Receiver<UiEvent>) {
        let (events, rx) = std::sync::mpsc::channel::<UiEvent>();
        let waker = crate::state::Waker::default();
        let _client_end = spawn_mock_agent(
            vec!["hello agent".to_owned(), "again".to_owned()],
            vec![(true, "hi".to_owned()), (false, "hello agent".to_owned())],
            status,
        );
        let acp =
            Acp::start_with_transport(&rt, workspace.to_path_buf(), events, waker, _client_end, 0)
                .expect("the mock agent handshakes");
        (acp, rx)
    }

    /// One session update to the client, the mock's send.
    fn send_update(
        cx: &agent_client_protocol::v2::ConnectionTo<agent_client_protocol::Client>,
        session: &SessionId,
        update: SessionUpdate,
    ) {
        let _ = cx.send_notification(UpdateSessionNotification::new(session.clone(), update));
    }

    /// The mock agent's answers: the texts successive prompts stream,
    /// and the rows a resume replays.
    fn spawn_mock_agent(
        replies: Vec<String>,
        replay: Vec<(bool, String)>,
        status: bool,
    ) -> Channel {
        spawn_mock_agent_with_status(replies, replay, status, false).0
    }

    /// The signals let the hanging-status test prove the request arrived
    /// and that a later Cancel still reached the agent.
    fn spawn_mock_agent_with_status(
        replies: Vec<String>,
        replay: Vec<(bool, String)>,
        status: bool,
        hang_status: bool,
    ) -> (Channel, Arc<AtomicBool>, Arc<AtomicBool>) {
        let (agent_end, client_end) = Channel::duplex();
        let status_seen = Arc::new(AtomicBool::new(false));
        let cancel_seen = Arc::new(AtomicBool::new(false));
        let agent_status_seen = status_seen.clone();
        let agent_cancel_seen = cancel_seen.clone();
        tokio::spawn(async move {
            let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
            let select_for_new = SessionConfigOption::select(
                "model",
                "Model",
                "mock/mini",
                vec![SessionConfigSelectOption::new("mock/mini", "Mock Mini")],
            );
            let select_for_resume = select_for_new.clone();
            let _: Result<(), agent_client_protocol::Error> = Agent
                .v2()
                .name("mock")
                .on_receive_request(
                    async move |_request: InitializeRequest, responder, _cx| {
                        let session = SessionCapabilities::new().prompt(
                            PromptCapabilities::new().image(PromptImageCapabilities::new()),
                        );
                        let session = if status {
                            session.status(SessionStatusCapabilities::new())
                        } else {
                            session
                        };
                        let response = InitializeResponse::new(
                            ProtocolVersion::V2,
                            Implementation::new("mock", "0.0.0"),
                        )
                        .capabilities(
                            AgentCapabilities::new()
                                .auth(
                                    AgentAuthCapabilities::new()
                                        .status(AuthStatusCapabilities::new()),
                                )
                                .session(session),
                        )
                        .meta(negotiated_meta());
                        let _ = responder.respond(response);
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: AuthStatusRequest, responder, _cx| {
                        let _ =
                            responder.respond(AuthStatusResponse::new(AuthState::Authenticated));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    {
                        let status_seen = agent_status_seen.clone();
                        async move |_request: SessionStatusRequest, responder, _cx| {
                            status_seen.store(true, Ordering::Relaxed);
                            if hang_status {
                                tokio::spawn(async move {
                                    let _responder = responder;
                                    std::future::pending::<()>().await;
                                });
                                return Ok(());
                            }
                            let meta = live_status_meta(serde_json::json!({
                                "version": 1,
                                "jobs": [{
                                    "id": "shell-1",
                                    "runKey": "shell-1-run-7",
                                    "command": "cargo test",
                                    "status": "running",
                                    "ageMs": 4_000
                                }],
                                "subagents": [{
                                    "id": "job-3",
                                    "name": "reviewer",
                                    "phase": "thinking",
                                    "ageMs": 65_000,
                                    "contextTokens": 84_200,
                                    "contextWindow": 200_000,
                                    "costUsd": 0.0042
                                }]
                            }));
                            let _ = responder.respond(
                                SessionStatusResponse::new(SessionStatus::Open).meta(meta),
                            );
                            Ok(())
                        }
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: NewSessionRequest, responder, _cx| {
                        let _ = responder.respond(
                            NewSessionResponse::new(SessionId::new("mock-1"))
                                .config_options(vec![select_for_new.clone()]),
                        );
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: ListSessionsRequest, responder, _cx| {
                        assert!(
                            request.cwd.is_none(),
                            "the sidebar must span every workspace"
                        );
                        let response = if request.cursor.is_none() {
                            ListSessionsResponse::new(vec![
                                SessionInfo::new(
                                    SessionId::new("mock-1"),
                                    AbsolutePath::new(std::path::PathBuf::from("/ws")),
                                )
                                .title("Mock session"),
                            ])
                            .next_cursor("page-2")
                        } else {
                            ListSessionsResponse::new(vec![
                                SessionInfo::new(
                                    SessionId::new("mock-2"),
                                    AbsolutePath::new(std::path::PathBuf::from("/other")),
                                )
                                .title("Older session"),
                            ])
                        };
                        let _ = responder.respond(response);
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    {
                        async move |request: PromptRequest, responder, cx| {
                            let reply = replies
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .pop_front()
                                .unwrap_or_default();
                            let message_id = MessageId::new("answer");
                            let session = request.session_id.clone();
                            send_update(
                                &cx,
                                &session,
                                SessionUpdate::StateUpdate(StateUpdate::Running(
                                    RunningStateUpdate::new(),
                                )),
                            );
                            send_update(
                                &cx,
                                &session,
                                SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                    ContentBlock::Text(TextContent::new(reply)),
                                    message_id.clone(),
                                )),
                            );
                            send_update(
                                &cx,
                                &session,
                                SessionUpdate::StateUpdate(StateUpdate::Idle(
                                    IdleStateUpdate::new(),
                                )),
                            );
                            let _ = responder.respond(PromptResponse::new(message_id));
                            Ok(())
                        }
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: ResumeSessionRequest, responder, cx| {
                        assert_eq!(request.cwd, AbsolutePath::new("/ws"));
                        let session = SessionId::new("mock-1");
                        let message_id = MessageId::new("replay");
                        for (user, text) in &replay {
                            let text = text.clone();
                            let user = *user;
                            let update = if user {
                                SessionUpdate::UserMessageChunk(ContentChunk::new(
                                    ContentBlock::Text(TextContent::new(text)),
                                    message_id.clone(),
                                ))
                            } else {
                                SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                    ContentBlock::Text(TextContent::new(text)),
                                    message_id.clone(),
                                ))
                            };
                            let _ = cx.send_notification(UpdateSessionNotification::new(
                                session.clone(),
                                update,
                            ));
                        }
                        let _ = cx.send_notification(UpdateSessionNotification::new(
                            session,
                            SessionUpdate::ReplayComplete(ReplayComplete::new()),
                        ));
                        let _ = responder.respond(
                            ResumeSessionResponse::new()
                                .config_options(vec![select_for_resume.clone()]),
                        );
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_notification(
                    {
                        let cancel_seen = agent_cancel_seen.clone();
                        async move |_notification: CancelSessionNotification, _cx| {
                            cancel_seen.store(true, Ordering::Relaxed);
                            Ok(())
                        }
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .connect_to(agent_end)
                .await;
        });
        (client_end, status_seen, cancel_seen)
    }

    #[test]
    fn missing_and_unknown_extension_metadata_disables_only_rhema_features() {
        assert_eq!(rhema_capabilities(None), RhemaCapabilities::default());
        let meta =
            |value| serde_json::Map::from_iter([("rs.rhema/capabilities".to_owned(), value)]);
        assert_eq!(
            rhema_capabilities(Some(&meta(serde_json::json!({
                "version": 1,
                "steering": true,
                "mcp": false
            })))),
            RhemaCapabilities {
                steering: true,
                mcp: false
            }
        );
        for value in [
            serde_json::json!({"version": 2, "steering": true, "mcp": true}),
            serde_json::json!({"version": 1, "steering": "yes", "mcp": 1}),
            serde_json::json!(true),
        ] {
            assert_eq!(
                rhema_capabilities(Some(&meta(value))),
                RhemaCapabilities::default()
            );
        }
    }

    #[test]
    fn stamps_parse_to_millis() {
        assert_eq!(rfc3339_to_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(
            rfc3339_to_ms("2024-01-01T00:00:00.000Z"),
            Some(1_704_067_200_000)
        );
        assert_eq!(
            rfc3339_to_ms("2026-12-19T18:49:16.452Z"),
            Some(1_797_638_400_000 + 18 * 3_600_000 + 49 * 60_000 + 16_452)
        );
        // An offset shifts the instant: east of UTC is earlier, west is later.
        assert_eq!(
            rfc3339_to_ms("2026-12-19T00:00:00.000+01:00"),
            Some(1_797_638_400_000 - 3_600_000)
        );
        assert_eq!(
            rfc3339_to_ms("2026-12-19T00:00:00.000-05:00"),
            Some(1_797_638_400_000 + 5 * 3_600_000)
        );
        assert_eq!(rfc3339_to_ms("not a stamp"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn live_status_polling_follows_the_advertised_capability() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();

        let (without_status, _rx) =
            started_with_status(tokio::runtime::Handle::current(), &workspace, false);
        assert!(!without_status.shared.core().status_supported);

        let (acp, rx) = started_with_status(tokio::runtime::Handle::current(), &workspace, true);
        assert!(acp.shared.core().status_supported);
        let mut seen = Vec::new();
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter().any(|event| {
                    matches!(
                        event,
                        UiEvent::ScopedBackendEvent(_, inner)
                            if matches!(
                                inner.as_ref(),
                                UiEvent::LiveActivity(activity)
                                    if activity.jobs.first().and_then(|job| job.run_key.as_deref())
                                        == Some("shell-1-run-7")
                                        && activity.subagents.first().map(|job| job.context_tokens)
                                        == Some(Some(84_200))
                            )
                    ) || matches!(
                        event,
                        UiEvent::LiveActivity(activity)
                            if activity.jobs.first().and_then(|job| job.run_key.as_deref())
                                == Some("shell-1-run-7")
                                && activity.subagents.first().map(|job| job.context_tokens)
                                == Some(Some(84_200))
                    )
                })
            }),
            "the advertised status snapshot never landed: {:?}",
            seen.iter()
                .map(|event| event_kind(event))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_mcp_method_disables_settings_without_closing_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let (acp, rx) = started(tokio::runtime::Handle::current(), &workspace);
        assert!(acp.shared.core().mcp_supported);

        acp.mcp(crate::mcp::Command::List);
        let mut seen = Vec::new();
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter()
                    .any(|event| matches!(event, UiEvent::McpSupport(false)))
            }),
            "the missing vendor method was not reported as unsupported"
        );
        assert!(!acp.shared.core().mcp_supported);
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, UiEvent::McpFailed { .. }))
        );

        acp.submit("hi".to_owned(), Vec::new());
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter()
                    .any(|event| matches!(event, UiEvent::TurnDone { ok: true, .. }))
            }),
            "the baseline connection did not survive the missing extension"
        );
        acp.shutdown();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unresponsive_status_poll_does_not_block_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let (client_end, status_seen, cancel_seen) =
            spawn_mock_agent_with_status(Vec::new(), Vec::new(), true, true);
        let (events, _rx) = std::sync::mpsc::channel();
        let acp = Acp::start_with_transport(
            &tokio::runtime::Handle::current(),
            workspace,
            events,
            crate::state::Waker::default(),
            client_end,
            0,
        )
        .expect("the mock agent handshakes");

        tokio::time::timeout(Duration::from_secs(2), async {
            while !status_seen.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the status request arrived");
        acp.cancel();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !cancel_seen.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Cancel passed the unresponsive status request");
        acp.shutdown();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn initial_resume_replays_the_saved_session_and_publishes_handshake_events() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let client_end = spawn_mock_agent(
            Vec::new(),
            vec![
                (true, "saved question".to_owned()),
                (false, "saved answer".to_owned()),
            ],
            false,
        );
        let (events, rx) = std::sync::mpsc::channel();
        let acp = Acp::start_with_transport_resume(
            &tokio::runtime::Handle::current(),
            workspace,
            events,
            crate::state::Waker::default(),
            client_end,
            0,
            Some("mock-1".to_owned()),
        )
        .expect("the saved session resumes");

        assert_eq!(acp.session_id().as_deref(), Some("mock-1"));
        assert_eq!(acp.shared.workspace(), PathBuf::from("/ws"));
        let mut seen = Vec::new();
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter().any(|event| {
                    matches!(
                        event,
                        UiEvent::SessionLoaded { rows, .. }
                            if rows.iter().any(|row| matches!(
                                row,
                                Row::User { text, .. } if text == "saved question"
                            ))
                    )
                }) && seen
                    .iter()
                    .any(|event| matches!(event, UiEvent::BackendReady(_)))
                    && seen
                        .iter()
                        .any(|event| matches!(event, UiEvent::McpSupport(true)))
                    && seen
                        .iter()
                        .any(|event| matches!(event, UiEvent::Sessions(_)))
            }),
            "the initial resume did not publish the normal handshake events: {:?}",
            seen.iter()
                .map(|event| event_kind(event))
                .collect::<Vec<_>>()
        );
        acp.shutdown();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_initial_resume_does_not_create_a_new_session() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let (agent_end, client_end) = Channel::duplex();
        let new_called = Arc::new(AtomicBool::new(false));
        let agent_new_called = new_called.clone();
        tokio::spawn(async move {
            let _: Result<(), agent_client_protocol::Error> = Agent
                .v2()
                .name("resume-failure")
                .on_receive_request(
                    async move |_request: InitializeRequest, responder, _cx| {
                        let _ = responder.respond(InitializeResponse::new(
                            ProtocolVersion::V2,
                            Implementation::new("resume-failure", "0.0.0"),
                        ));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: ListSessionsRequest, responder, _cx| {
                        let _ =
                            responder.respond(ListSessionsResponse::new(vec![SessionInfo::new(
                                SessionId::new("missing"),
                                AbsolutePath::new("/ws"),
                            )]));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: ResumeSessionRequest, responder, _cx| {
                        let _ = responder.respond_with_internal_error("saved session is missing");
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: NewSessionRequest, responder, _cx| {
                        agent_new_called.store(true, Ordering::Relaxed);
                        let _ = responder.respond(NewSessionResponse::new(SessionId::new("new")));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_end)
                .await;
        });
        let (events, _rx) = std::sync::mpsc::channel();
        let result = Acp::start_with_transport_resume(
            &tokio::runtime::Handle::current(),
            workspace,
            events,
            crate::state::Waker::default(),
            client_end,
            0,
            Some("missing".to_owned()),
        );

        assert!(result.is_err(), "the candidate handshake must fail");
        assert!(
            !new_called.load(Ordering::Relaxed),
            "session/new must not be a fallback for a failed resume"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_client_runs_a_v2_session_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let (acp, rx) = started(tokio::runtime::Handle::current(), &workspace);

        // The handshake: the backend is up, the picker has rows, the
        // sidebar lists the fresh session.
        let mut seen = Vec::new();
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter()
                    .any(|event| matches!(event, UiEvent::BackendReady(_)))
                    && seen
                        .iter()
                        .any(|event| matches!(event, UiEvent::Catalog(_)))
                    && seen
                        .iter()
                        .any(|event| matches!(event, UiEvent::Sessions(_)))
            }),
            "the handshake events never landed: {:?}",
            seen.iter()
                .map(|event| event_kind(event))
                .collect::<Vec<_>>()
        );

        let listed = seen
            .iter()
            .rev()
            .find_map(|event| match event {
                UiEvent::Sessions(rows) => Some(rows),
                _ => None,
            })
            .expect("the sidebar listed");
        assert_eq!(listed.len(), 2, "the client followed the list cursor");
        assert_eq!(listed[0].workspace.as_deref(), Some(Path::new("/ws")));
        assert_eq!(listed[1].workspace.as_deref(), Some(Path::new("/other")));

        // One turn: the stream brackets the turn, the text lands.
        acp.submit("hi".to_owned(), Vec::new());
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                acp.busy.load(Ordering::Relaxed)
                    || seen
                        .iter()
                        .any(|event| matches!(event, UiEvent::TurnDone { .. }))
            }),
            "submitting neither marked the connection busy nor finished"
        );
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter().any(|event| {
                    matches!(
                        event,
                        UiEvent::TextDelta(text) if text == "hello agent"
                    )
                }) && seen
                    .iter()
                    .any(|event| matches!(event, UiEvent::TurnDone { ok: true, .. }))
            }),
            "the first turn never finished: {:?}",
            seen.iter()
                .map(|event| event_kind(event))
                .collect::<Vec<_>>()
        );

        // A second turn on the same session.
        acp.submit("more".to_owned(), Vec::new());
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter().any(|event| {
                    matches!(
                        event,
                        UiEvent::TextDelta(text) if text == "again"
                    )
                })
            }),
            "the second turn never streamed: {:?}",
            seen.iter()
                .map(|event| event_kind(event))
                .collect::<Vec<_>>()
        );

        // The live session lists as active; resuming it replays both
        // turns as rows.
        let rows = seen
            .iter()
            .rev()
            .find_map(|event| match event {
                UiEvent::Sessions(rows) => Some(rows.clone()),
                _ => None,
            })
            .expect("the sidebar listed");
        let active = rows
            .iter()
            .find(|row| row.active)
            .expect("the live session lists as active");
        acp.resume(active.path.to_string_lossy().into_owned());
        assert!(
            wait_for(&rx, &mut seen, |seen| {
                seen.iter().any(|event| {
                    matches!(
                        event,
                        UiEvent::SessionLoaded { rows, .. }
                            if rows.iter().any(|row| matches!(
                                row,
                                Row::User { text, .. } if text == "hi"
                            )) && rows.iter().any(|row| matches!(
                                row,
                                Row::Assistant { text, .. } if text == "hello agent"
                            ))
                    )
                })
            }),
            "the resume never replayed: {:?}",
            seen.iter()
                .map(|event| event_kind(event))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_without_extensions_gets_local_prompt_queuing() {
        type PendingPrompt = (
            String,
            agent_client_protocol::v2::Responder<PromptResponse>,
            agent_client_protocol::v2::ConnectionTo<agent_client_protocol::Client>,
        );

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let (agent_end, client_end) = Channel::duplex();
        let (prompt_tx, mut prompt_rx) = tokio::sync::mpsc::unbounded_channel::<PendingPrompt>();
        tokio::spawn(async move {
            let result: Result<(), agent_client_protocol::Error> = Agent
                .v2()
                .name("plain")
                .on_receive_request(
                    async move |_request: InitializeRequest, responder, _cx| {
                        let _ = responder.respond(InitializeResponse::new(
                            ProtocolVersion::V2,
                            Implementation::new("plain", "0.0.0"),
                        ));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: NewSessionRequest, responder, _cx| {
                        let _ =
                            responder.respond(NewSessionResponse::new(SessionId::new("plain-1")));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: ListSessionsRequest, responder, _cx| {
                        let _ = responder.respond(ListSessionsResponse::new(Vec::new()));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest, responder, cx| {
                        let text = request
                            .prompt
                            .iter()
                            .find_map(|block| match block {
                                ContentBlock::Text(text) => Some(text.text.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        if prompt_tx.send((text, responder, cx)).is_err() {
                            return Err(agent_client_protocol::Error::internal_error());
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_end)
                .await;
            let _ = result;
        });

        let (events, ui_rx) = std::sync::mpsc::channel();
        let acp = Acp::start_with_transport(
            &tokio::runtime::Handle::current(),
            workspace,
            events,
            crate::state::Waker::default(),
            client_end,
            0,
        )
        .expect("a baseline agent needs no Rhema extension to handshake");
        assert!(!acp.shared.core().steering_supported);
        assert!(!acp.shared.core().mcp_supported);
        assert!(!acp.shared.core().images_supported);
        let session = SessionId::new("plain-1");

        acp.submit("first".to_owned(), Vec::new());
        let (text, responder, cx) = tokio::time::timeout(Duration::from_secs(2), prompt_rx.recv())
            .await
            .expect("the first prompt arrived")
            .expect("the prompt channel stayed open");
        assert_eq!(text, "first");
        send_update(
            &cx,
            &session,
            SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new())),
        );
        send_update(
            &cx,
            &session,
            SessionUpdate::AgentMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("first answer")),
                MessageId::new("first-answer"),
            )),
        );

        acp.submit("second".to_owned(), Vec::new());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), prompt_rx.recv())
                .await
                .is_err(),
            "the second prompt reached an agent before the first turn ended"
        );

        send_update(
            &cx,
            &session,
            SessionUpdate::StateUpdate(StateUpdate::Idle(IdleStateUpdate::new())),
        );
        let _ = responder.respond(PromptResponse::new(MessageId::new("first")));
        let (text, responder, cx) = tokio::time::timeout(Duration::from_secs(2), prompt_rx.recv())
            .await
            .expect("Idle released the locally parked prompt")
            .expect("the prompt channel stayed open");
        assert_eq!(text, "second");
        send_update(
            &cx,
            &session,
            SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new())),
        );
        send_update(
            &cx,
            &session,
            SessionUpdate::AgentMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("second answer")),
                MessageId::new("second-answer"),
            )),
        );
        send_update(
            &cx,
            &session,
            SessionUpdate::StateUpdate(StateUpdate::Idle(IdleStateUpdate::new())),
        );
        let _ = responder.respond(PromptResponse::new(MessageId::new("second")));

        let mut seen = Vec::new();
        assert!(
            wait_for(&ui_rx, &mut seen, |seen| {
                seen.iter()
                    .filter(|event| matches!(event, UiEvent::TurnDone { .. }))
                    .count()
                    == 2
            }),
            "both baseline turns did not finish: {:?}",
            seen.iter()
                .map(|event| event_kind(event))
                .collect::<Vec<_>>()
        );
        let answers: Vec<&str> = seen
            .iter()
            .filter_map(|event| match event {
                UiEvent::TextDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(answers, ["first answer", "second answer"]);
        assert!(!seen.iter().any(|event| matches!(event, UiEvent::Steered)));
        assert!(
            seen.iter()
                .any(|event| matches!(event, UiEvent::McpSupport(false)))
        );
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, UiEvent::McpFailed { .. }))
        );

        // Cancel drops the local parked queue as well as the active turn.
        acp.submit("third".to_owned(), Vec::new());
        let (text, responder, cx) = tokio::time::timeout(Duration::from_secs(2), prompt_rx.recv())
            .await
            .expect("the third prompt arrived")
            .expect("the prompt channel stayed open");
        assert_eq!(text, "third");
        send_update(
            &cx,
            &session,
            SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new())),
        );
        acp.submit("cancelled".to_owned(), Vec::new());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), prompt_rx.recv())
                .await
                .is_err()
        );
        acp.cancel();
        send_update(
            &cx,
            &session,
            SessionUpdate::StateUpdate(StateUpdate::Idle(
                IdleStateUpdate::new().stop_reason(StopReason::Cancelled),
            )),
        );
        let _ = responder.respond(PromptResponse::new(MessageId::new("third")));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), prompt_rx.recv())
                .await
                .is_err(),
            "Cancel released a locally parked prompt"
        );
        let mut cancelled_seen = Vec::new();
        assert!(wait_for(&ui_rx, &mut cancelled_seen, |seen| {
            seen.iter().any(|event| {
                matches!(
                    event,
                    UiEvent::TurnDone {
                        ok: false,
                        error: None,
                        ..
                    }
                )
            })
        }));
        assert_eq!(total_accepted(&acp.shared), 0);

        acp.submit(
            "image".to_owned(),
            vec![rhema_core::message::Image::new(
                rhema_core::message::ImageMediaType::Png,
                "aGVsbG8=".to_owned(),
            )],
        );
        let mut image_seen = Vec::new();
        assert!(wait_for(&ui_rx, &mut image_seen, |seen| {
            seen.iter().any(|event| {
                matches!(
                    event,
                    UiEvent::PromptFailed { error, .. }
                        if error.contains("does not accept image prompts")
                )
            })
        }));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), prompt_rx.recv())
                .await
                .is_err(),
            "an unsupported image reached the agent"
        );
        assert_eq!(total_accepted(&acp.shared), 0);
        acp.shutdown();
    }

    fn permission_request(kinds: &[PermissionOptionKind]) -> RequestPermissionRequest {
        let options = kinds
            .iter()
            .enumerate()
            .map(|(index, kind)| {
                agent_client_protocol::v2::schema::PermissionOption::new(
                    format!("option-{index}"),
                    "choice",
                    kind.clone(),
                )
            })
            .collect();
        RequestPermissionRequest::new(SessionId::new("session"), "Run command", options)
    }

    fn selected_option(outcome: RequestPermissionOutcome) -> String {
        match outcome {
            RequestPermissionOutcome::Selected(selected) => selected.option_id.0.to_string(),
            other => panic!("expected a selected option, got {other:?}"),
        }
    }

    #[test]
    fn permissions_use_the_agents_advertised_options() {
        let request = permission_request(&[
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
        ]);
        assert_eq!(
            selected_option(permission_outcome(&request, true)),
            "option-1",
            "the session-wide allow wins regardless of option order"
        );

        let request = permission_request(&[
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::AllowOnce,
        ]);
        assert_eq!(
            selected_option(permission_outcome(&request, true)),
            "option-1"
        );
        assert_eq!(
            selected_option(permission_outcome(&request, false)),
            "option-0"
        );
    }

    #[test]
    fn permissions_cancel_when_no_suitable_option_is_advertised() {
        let request = permission_request(&[PermissionOptionKind::RejectOnce]);
        assert!(matches!(
            permission_outcome(&request, true),
            RequestPermissionOutcome::Cancelled(_)
        ));
    }

    #[test]
    fn a_permission_subject_never_becomes_a_transcript_tool_call() {
        let (shared, rx) = test_shared();
        shared.core().session_mut("session");
        let request = permission_request(&[PermissionOptionKind::AllowAlways]).subject(Some(
            RequestPermissionSubject::ToolCall(Box::new(ToolCallPermissionSubject::new(
                ToolCallUpdate::new(ToolCallId::new("child-call"))
                    .name("bash")
                    .title("cat a-file")
                    .status(ToolCallStatus::Pending)
                    .raw_input(serde_json::json!({"command": "cat a-file"})),
            ))),
        ));
        let response = permission(&shared, &request);
        assert_eq!(selected_option(response.outcome), "option-0");
        assert!(
            rx.try_recv().map(payload).is_err(),
            "a permission subject must not open a tool row in the parent transcript"
        );
    }

    #[test]
    fn a_steered_chain_releases_only_its_own_acceptances() {
        let (shared, rx) = test_shared();
        // The original prompt, one steered prompt, and one prompt parked
        // behind the chain are all accepted.
        shared.core().session_mut("s").accepted = 3;
        shared.refresh_busy();
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
        );
        assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::TurnStart)));

        let steering = RunningStateUpdate::new().meta(serde_json::Map::from_iter([(
            "rs.rhema/steering".to_owned(),
            serde_json::json!(true),
        )]));
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(steering)),
        );
        assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::Steered)));
        assert!(shared.busy.load(Ordering::Relaxed));

        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert_eq!(shared.core().sessions["s"].accepted, 1);
        assert!(shared.busy.load(Ordering::Relaxed));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::TurnDone { .. })
        ));

        // The parked prompt still gets its own balanced pair.
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
        );
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert_eq!(shared.core().sessions["s"].accepted, 0);
        assert!(!shared.busy.load(Ordering::Relaxed));
        assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::TurnStart)));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::TurnDone { .. })
        ));
        assert!(rx.try_recv().map(payload).is_err());
    }

    #[test]
    fn automatic_steering_does_not_consume_a_user_acceptance() {
        let (shared, rx) = test_shared();
        // The original user prompt and one parked prompt are accepted.
        shared.core().session_mut("s").accepted = 2;
        shared.refresh_busy();
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
        );
        assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::TurnStart)));

        // A job or subagent notification steered into the live turn is
        // not a user prompt and must not release the parked prompt.
        let steering = RunningStateUpdate::new().meta(serde_json::Map::from_iter([
            ("rs.rhema/steering".to_owned(), serde_json::json!(true)),
            ("rs.rhema/automatic".to_owned(), serde_json::json!(true)),
        ]));
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(steering)),
        );
        assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::Steered)));

        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert_eq!(shared.core().sessions["s"].accepted, 1);
        assert!(shared.busy.load(Ordering::Relaxed));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::TurnDone { .. })
        ));
    }

    #[test]
    fn steering_an_automatic_turn_releases_the_user_prompt() {
        let (shared, rx) = test_shared();
        shared.core().session_mut("s").accepted = 1;
        shared.refresh_busy();
        let automatic = RunningStateUpdate::new().meta(serde_json::Map::from_iter([(
            "rs.rhema/automatic".to_owned(),
            serde_json::json!(true),
        )]));
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(automatic)),
        );
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::AutomaticTurnStart)
        ));

        let steering = RunningStateUpdate::new().meta(serde_json::Map::from_iter([(
            "rs.rhema/steering".to_owned(),
            serde_json::json!(true),
        )]));
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Running(steering)),
        );
        assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::Steered)));
        on_update(
            &shared,
            "s",
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );

        assert_eq!(total_accepted(&shared), 0);
        assert!(!shared.busy.load(Ordering::Relaxed));
        assert!(matches!(
            rx.try_recv().map(payload),
            Ok(UiEvent::TurnDone { .. })
        ));
        assert!(rx.try_recv().map(payload).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn new_session_and_other_session_prompts_run_during_a_pending_turn() {
        type PendingPrompt = (
            String,
            String,
            agent_client_protocol::v2::Responder<PromptResponse>,
            agent_client_protocol::v2::ConnectionTo<agent_client_protocol::Client>,
        );

        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let (agent_end, client_end) = Channel::duplex();
        let (prompt_tx, mut prompt_rx) = tokio::sync::mpsc::unbounded_channel::<PendingPrompt>();
        let next_session = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let next_session_ids = next_session.clone();
        tokio::spawn(async move {
            let result: Result<(), agent_client_protocol::Error> = Agent
                .v2()
                .name("plain")
                .on_receive_request(
                    async move |_request: InitializeRequest, responder, _cx| {
                        let _ = responder.respond(InitializeResponse::new(
                            ProtocolVersion::V2,
                            Implementation::new("plain", "0.0.0"),
                        ));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: NewSessionRequest, responder, _cx| {
                        let number = next_session_ids.fetch_add(1, Ordering::Relaxed);
                        let _ = responder.respond(NewSessionResponse::new(SessionId::new(
                            format!("plain-{number}"),
                        )));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_request: ListSessionsRequest, responder, _cx| {
                        let _ = responder.respond(ListSessionsResponse::new(Vec::new()));
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest, responder, cx| {
                        let text = request
                            .prompt
                            .iter()
                            .find_map(|block| match block {
                                ContentBlock::Text(text) => Some(text.text.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        let session = request.session_id.0.as_ref().to_owned();
                        send_update(
                            &cx,
                            &request.session_id,
                            SessionUpdate::StateUpdate(StateUpdate::Running(
                                RunningStateUpdate::new(),
                            )),
                        );
                        if prompt_tx.send((session, text, responder, cx)).is_err() {
                            return Err(agent_client_protocol::Error::internal_error());
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_end)
                .await;
            let _ = result;
        });

        let (events, ui_rx) = std::sync::mpsc::channel();
        let acp = Acp::start_with_transport(
            &tokio::runtime::Handle::current(),
            workspace,
            events,
            crate::state::Waker::default(),
            client_end,
            0,
        )
        .expect("the transport hands the connection back");
        let mut seen = Vec::new();
        assert!(wait_for(&ui_rx, &mut seen, |seen| {
            seen.iter()
                .any(|event| matches!(event, UiEvent::BackendReady(_)))
                && seen.iter().any(|event| {
                    matches!(
                        event,
                        UiEvent::SessionLoaded { checkpoint: Some(path), .. }
                            if path == &PathBuf::from("plain-1")
                    )
                })
        }));
        assert_eq!(next_session.load(Ordering::Relaxed), 2);

        // A new conversation is only a draft: no agent session yet.
        acp.new_session();
        assert!(wait_for(&ui_rx, &mut seen, |seen| {
            seen.iter()
                .any(|event| matches!(event, UiEvent::SessionDraft { .. }))
        }));
        assert_eq!(acp.session_id(), None);
        assert_eq!(next_session.load(Ordering::Relaxed), 2);

        // The draft creates its session when the first prompt arrives.
        acp.submit("first".to_owned(), Vec::new());
        let (session_one, text_one, responder_one, cx_one) =
            tokio::time::timeout(Duration::from_secs(2), prompt_rx.recv())
                .await
                .expect("the first prompt reached the agent")
                .expect("the prompt channel stayed open");
        assert_eq!(session_one, "plain-2");
        assert_eq!(text_one, "first");
        assert_eq!(next_session.load(Ordering::Relaxed), 3);
        assert!(wait_for(&ui_rx, &mut seen, |seen| {
            seen.iter().any(|event| {
                matches!(
                    event,
                    UiEvent::SessionLoaded { checkpoint: Some(path), rows, .. }
                        if path == &PathBuf::from("plain-2")
                            && rows.iter().any(|row| matches!(
                                row,
                                Row::User { text, .. } if text == "first"
                            ))
                )
            })
        }));

        // The first turn is still pending. A new conversation stays a
        // draft and creates no session until its prompt arrives.
        acp.new_session();
        assert_eq!(acp.session_id(), None);
        assert_eq!(next_session.load(Ordering::Relaxed), 3);

        // A prompt on the new draft creates its session concurrently
        // with the first turn.
        acp.submit("second".to_owned(), Vec::new());
        let (session_two, text_two, responder_two, cx_two) =
            tokio::time::timeout(Duration::from_secs(2), prompt_rx.recv())
                .await
                .expect("the second session's prompt reached the agent")
                .expect("the prompt channel stayed open");
        assert_eq!(session_two, "plain-3");
        assert_eq!(text_two, "second");
        assert_eq!(next_session.load(Ordering::Relaxed), 4);

        for (session, responder, cx) in [
            (SessionId::new("plain-2"), responder_one, cx_one),
            (SessionId::new("plain-3"), responder_two, cx_two),
        ] {
            send_update(
                &cx,
                &session,
                SessionUpdate::StateUpdate(StateUpdate::Idle(IdleStateUpdate::new())),
            );
            let _ = responder.respond(PromptResponse::new(MessageId::new("answer")));
        }
        acp.shutdown();
    }

    /// The test failure print: a UiEvent has no Debug (the answer
    /// channel resists it), so events reduce to a short tag.
    fn event_kind(event: &UiEvent) -> &'static str {
        match event {
            UiEvent::PromptSubmitted { .. } => "PromptSubmitted",
            UiEvent::PromptsCancelled => "PromptsCancelled",
            UiEvent::TurnStart => "TurnStart",
            UiEvent::Steered => "Steered",
            UiEvent::AutomaticTurnStart => "AutomaticTurnStart",
            UiEvent::ResumedTurn { .. } => "ResumedTurn",
            UiEvent::ThinkingChanged(_) => "ThinkingChanged",
            UiEvent::PromptFailed { .. } => "PromptFailed",
            UiEvent::TextDelta(_) => "TextDelta",
            UiEvent::ThinkingDelta(_) => "ThinkingDelta",
            UiEvent::ToolCallStart { .. } => "ToolCallStart",
            UiEvent::ToolCallName { .. } => "ToolCallName",
            UiEvent::ToolCallArgsDelta { .. } => "ToolCallArgsDelta",
            UiEvent::ToolOutputDelta { .. } => "ToolOutputDelta",
            UiEvent::ToolStatusNote { .. } => "ToolStatusNote",
            UiEvent::ToolResult { .. } => "ToolResult",
            UiEvent::ToolExit { .. } => "ToolExit",
            UiEvent::Usage(_) => "Usage",
            UiEvent::RetryWait { .. } => "RetryWait",
            UiEvent::StepEnd { .. } => "StepEnd",
            UiEvent::TurnDone { .. } => "TurnDone",
            UiEvent::AutomaticTurnDone { .. } => "AutomaticTurnDone",
            UiEvent::BackendGeneration(_) => "BackendGeneration",
            UiEvent::ScopedBackendEvent(_, _) => "ScopedBackendEvent",
            UiEvent::Booted(_) => "Booted",
            UiEvent::Catalog(_) => "Catalog",
            UiEvent::ModelChanged(_) => "ModelChanged",
            UiEvent::CatalogFailed(_) => "CatalogFailed",
            UiEvent::ProviderAllowances(_) => "ProviderAllowances",
            UiEvent::McpSupport(_) => "McpSupport",
            UiEvent::Mcp { .. } => "Mcp",
            UiEvent::McpFailed { .. } => "McpFailed",
            UiEvent::Notice(_, _) => "Notice",
            UiEvent::ImageData { .. } => "ImageData",
            UiEvent::Automatic(_) => "Automatic",
            UiEvent::LiveActivity(_) => "LiveActivity",
            UiEvent::BackendReady(_) => "BackendReady",
            UiEvent::BackendFailed(_) => "BackendFailed",
            UiEvent::BackendSnapshot(_) => "BackendSnapshot",
            UiEvent::EnvironmentsChanged(_) => "EnvironmentsChanged",
            UiEvent::EnvironmentConnecting(_) => "EnvironmentConnecting",
            UiEvent::EnvironmentChanged { .. } => "EnvironmentChanged",
            UiEvent::EnvironmentFailed { .. } => "EnvironmentFailed",
            UiEvent::SessionDraft { .. } => "SessionDraft",
            UiEvent::SessionLoaded { .. } => "SessionLoaded",
            UiEvent::SessionLoadedBackground { .. } => "SessionLoadedBackground",
            UiEvent::Sessions(_) => "Sessions",
            UiEvent::SessionTitleChanged { .. } => "SessionTitleChanged",
            UiEvent::SessionEvent { event, .. } => event_kind(event),
            UiEvent::StepStart { .. } => "StepStart",
            UiEvent::AgentCommands(_) => "AgentCommands",
        }
    }
}

#[cfg(test)]
mod probe {
    //! A manual probe of the SDK's subprocess transport against the
    //! real binary: `cargo test probe_subprocess -- --ignored`
    //! (RHEMA_DESKTOP_ACP_COMMAND set).

    use super::*;
    use agent_client_protocol::v2::schema::{InitializeResponse, RequestPermissionResponse};
    use agent_client_protocol::{AcpAgent, Client};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn probe_subprocess() {
        let command =
            std::env::var("RHEMA_DESKTOP_ACP_COMMAND").unwrap_or_else(|_| "rhema".to_owned());
        let config = AcpAgentConfig::new(command.clone()).args(["acp", "--protocol", "v2"]);
        let agent = AcpAgent::new(config);
        let started = std::time::Instant::now();
        let result: Result<(), agent_client_protocol::Error> = Client
            .v2()
            .on_receive_notification(
                async |_notification: UpdateSessionNotification, _cx| Ok(()),
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async |request: RequestPermissionRequest, responder, _cx| {
                    let _ = responder.respond(RequestPermissionResponse::new(permission_outcome(
                        &request, true,
                    )));
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |cx| {
                let _: InitializeResponse = cx
                    .send_request(InitializeRequest::new(
                        ProtocolVersion::V2,
                        Implementation::new("probe", "0.0.0"),
                    ))
                    .block_task()
                    .await?;
                eprintln!("probe: initialize answered in {:?}", started.elapsed());
                Ok(())
            })
            .await;
        eprintln!(
            "probe: connect_with returned {result:?} after {:?}",
            started.elapsed()
        );
    }
}
