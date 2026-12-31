//! Subprocess launch, transport wiring, handshake, command loop, and
//! permission answers.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::ConnectionTo;
use agent_client_protocol::v2::schema::{
    AuthStatusRequest, CancelSessionNotification, CancelledPermissionOutcome, Implementation,
    InitializeRequest, InitializeResponse, NewSessionRequest, NewSessionResponse,
    PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome, UpdateSessionNotification,
};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Client, ConnectTo, Error as AcpError, ErrorCode as AcpErrorCode,
};
use anyhow::Result;
use rhema_core::request::ThinkingEffort;

use crate::state::UiEvent;

use super::parsing::{agent_commands, bare_model, effort_from_options, id_string};
use super::requests::{
    StatusResult, catalog_request, draft_session, emit_resumed_session, list_sessions, mcp_request,
    prompt_failed, publish_status_result, resume_session, resume_session_request, spawn_prompt,
    start_parked_prompt, start_session_for_prompt, status_request, switch_effort, switch_model,
};
use super::state::{Core, DraftSeed, Gate, ParkedPrompts, Shared, model_value, session};
use super::updates::{emit_backend, emit_catalog_rows, on_session_update};

/// Seconds the handshake gets before the spawn gives up.
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// A close acknowledges the transport after its SSH forward has dropped.
pub(super) const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Live rows refresh once a second. Their ages advance on the desktop's
/// own clock between snapshots, so a remote agent's clock is irrelevant.
pub(super) const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// A status read is local bookkeeping on the agent. Never let an
/// unresponsive agent hold Cancel, prompts, or session commands hostage.
pub(super) const STATUS_POLL_TIMEOUT: Duration = Duration::from_secs(2);

/// The subprocess to spawn: the command path and its arguments. The
/// argument string splits on whitespace; quoting is not supported, the
/// two defaults need none. A named profile appends `--profile` unless
/// the argument string already names one.
pub(super) fn command_line(profile: Option<&str>) -> (PathBuf, Vec<String>) {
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
pub(super) enum Cmd {
    Submit {
        session: String,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        files: Vec<crate::state::PromptFile>,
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

/// The worker-side handle: sends commands into the connection task.
pub struct Acp {
    pub(super) cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    pub busy: Arc<AtomicBool>,
    pub(super) shared: Arc<Shared>,
    pub(super) connection: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(super) stopped: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    pub(super) shutdown_lock: Mutex<()>,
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
    pub(super) fn start_with_transport<T: ConnectTo<Client> + 'static>(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: crate::state::Waker,
        transport: T,
        generation: u64,
    ) -> Result<Acp> {
        start_body(handle, workspace, events, waker, transport, generation)
    }

    /// The injected-transport start in draft mode, for the rebuild that
    /// keeps an unsent draft alive across a provider change.
    #[cfg(test)]
    pub(super) fn start_with_transport_draft<T: ConnectTo<Client> + 'static>(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: crate::state::Waker,
        transport: T,
        generation: u64,
        draft_seed: DraftSeed,
    ) -> Result<Acp> {
        start_body_with_options(
            handle,
            workspace,
            events,
            waker,
            transport,
            generation,
            None,
            None,
            Some(draft_seed),
        )
    }

    /// The injected-transport start with an optional initial resume. Keeping
    /// this beside the original helper leaves the existing test calls intact.
    #[cfg(test)]
    pub(super) fn start_with_transport_resume<T: ConnectTo<Client> + 'static>(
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
    pub fn submit(
        &self,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        files: Vec<crate::state::PromptFile>,
    ) {
        self.submit_with_id(prompt, images, files, crate::state::next_prompt_id());
    }

    pub fn submit_with_id(
        &self,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        files: Vec<crate::state::PromptFile>,
        prompt_id: u64,
    ) {
        self.submit_in_with_id(None, prompt, images, files, prompt_id);
    }

    /// Sends a prompt to a named session, or the selected one when the
    /// command did not carry an id. Other sessions' turns keep running.
    pub fn submit_in(
        &self,
        session: Option<String>,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        files: Vec<crate::state::PromptFile>,
    ) {
        self.submit_in_with_id(
            session,
            prompt,
            images,
            files,
            crate::state::next_prompt_id(),
        );
    }

    pub fn submit_in_with_id(
        &self,
        session: Option<String>,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        files: Vec<crate::state::PromptFile>,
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
                    files,
                    prompt_id,
                })
                .is_err()
            {
                // The worker is gone: no prompt can ever settle, so retire
                // the connection and clear every busy count.
                self.shared.retire();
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
                files,
                prompt_id,
            })
            .is_err()
        {
            // Same as the draft branch: a closed channel means the worker
            // is gone and no event will close any acceptance.
            self.shared.retire();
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
    pub(super) fn begin_draft(&self, workspace: PathBuf) {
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
pub(super) fn signal_ready(
    slot: &Mutex<Option<std::sync::mpsc::Sender<Result<()>>>>,
    result: Result<()>,
) {
    let sender = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(sender) = sender {
        let _ = sender.send(result);
    }
}

/// The spawn's body, split from the associated function so the impl
/// block stays readable.
#[cfg(test)]
pub(super) fn start_body<T: ConnectTo<Client> + 'static>(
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
pub(super) fn start_body_with_resume<T: ConnectTo<Client> + 'static>(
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
pub(super) fn start_body_with_options<T: ConnectTo<Client> + 'static>(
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
pub(super) struct RhemaCapabilities {
    pub(super) steering: bool,
    pub(super) mcp: bool,
}

pub(super) fn rhema_capabilities(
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
pub(super) async fn handshake(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    resume_on_start: Option<&str>,
    draft_seed: Option<&DraftSeed>,
) -> std::result::Result<(), String> {
    let client_capabilities = agent_client_protocol::v2::schema::ClientCapabilities::new().meta(
        super::air::air_client_meta(),
    );
    let initialize: InitializeResponse = cx
        .send_request(
            InitializeRequest::new(
                ProtocolVersion::V2,
                Implementation::new("rhema-desktop", env!("CARGO_PKG_VERSION")),
            )
            .capabilities(client_capabilities),
        )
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
    let air = super::air::air_capabilities(initialize.meta.as_ref());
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
        core.air = air;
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
        shared.request_list();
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
    shared.request_list();
    Ok(())
}

/// The connection's whole life: one command at a time, answers awaited,
/// updates streamed in by the notification handler on other threads.
/// Status polls run alongside the commands with their own deadline.
pub(super) async fn run_loop(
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
                        files,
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
                                        cx, shared, &prompt, &images, &files, prompt_id,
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
                                .push_back((prompt, images, files, prompt_id));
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
                                files,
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
                    Cmd::List => {
                        shared.core().list_pending = false;
                        list_sessions(cx, shared).await;
                    }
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

/// Answers a permission request without opening a desktop dialog.
/// Active sessions select the agent's allow option, preferring the
/// session-wide choice. Stale sessions are rejected. If the agent offers
/// no suitable option, the cancelled outcome refuses the operation.
/// The permission subject is an approval prompt, not a transcript row:
/// a subagent's tool calls carry the parent session id on the same
/// bridge, so drawing it would mix child calls into the parent's view.
pub(super) fn permission(
    shared: &Shared,
    request: &RequestPermissionRequest,
) -> RequestPermissionResponse {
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
pub(super) fn permission_outcome(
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
