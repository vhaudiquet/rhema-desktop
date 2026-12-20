//! The ACP backend: the desktop drives a `rhema acp` subprocess as an
//! ACP client, over protocol v2. The agent owns the session store, the
//! providers, and the turn engine; the desktop renders what the wire
//! carries. This is the remote-environment shape: the same client can
//! one day attach over SSH to an agent on another machine, and the
//! process outlives the window.
//!
//! The contract is protocol v2's: `session/prompt` answers as soon as
//! the agent accepts the message, the turn streams entirely through
//! `session/update` (state flips, message chunks, tool calls, usage),
//! and queuing needs no client machinery. The session surface is
//! `session/list` for the sidebar, `session/resume` for restore (the
//! agent replays the history as updates), and `session/new` with the
//! config selects carrying the model choices.
//!
//! The spawn is the default backend. `RHEMA_DESKTOP_ACP_COMMAND`
//! overrides the binary (default `rhema` on the PATH) and
//! `RHEMA_DESKTOP_ACP_ARGS` the argument string. The embedded agent
//! (src/agent.rs, the `embedded` feature) serves when
//! `RHEMA_DESKTOP_ACP=0` asks for it and takes over with a notice
//! when the subprocess cannot be started or does not speak v2 (a
//! rhema older than 0.6.5 rejects `--protocol v2`); a build without
//! the embedded agent reports the failure instead.
//!
//! Approvals ride the wire: the agent's `session/request_permission`
//! is forwarded to the UI as the same approval card the embedded gate
//! raises, and the choice maps back onto the request's option ids. The
//! handler hands the responder to a blocking task instead of parking:
//! request handlers run on the SDK's dispatch loop, and a parked one
//! would hold the whole connection.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::{MaybeUndefined, ProtocolVersion};
use agent_client_protocol::v2::ConnectionTo;
use agent_client_protocol::v2::schema::{
    AbsolutePath, AuthStatusRequest, AuthStatusResponse, CancelSessionNotification, ContentBlock,
    ImageContent, Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, NewSessionRequest, NewSessionResponse, Notice, NoticeSeverity,
    PermissionOptionId, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, RequestPermissionSubject, ResumeSessionRequest,
    ResumeSessionResponse, SelectedPermissionOutcome, SessionConfigId, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionValue, SessionConfigSelect, SessionConfigSelectOption,
    SessionConfigSelectOptions, SessionConfigValueId, SessionId, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StateUpdate, StopReason,
    TextContent, ToolCallContent, ToolCallStatus, ToolCallUpdate, UpdateSessionNotification,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client, ConnectTo, Error as AcpError};
use anyhow::Result;
use rhema_core::output::Usage;
use rhema_core::request::ThinkingEffort;
use rhema_provider::ModelCard;

use crate::state::wake;
use crate::state::{ModelRow, NoticeKind, PermissionChoice, Row, SessionRow, ToolRow, UiEvent};

/// Seconds the handshake gets before the spawn gives up.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether the desktop should run its agent as an ACP subprocess:
/// the default. `RHEMA_DESKTOP_ACP=0` serves the embedded agent
/// instead, when this build carries the `embedded` feature.
pub fn enabled() -> bool {
    #[cfg(feature = "embedded")]
    if std::env::var("RHEMA_DESKTOP_ACP").is_ok_and(|value| value == "0") {
        return false;
    }
    true
}

/// The subprocess to spawn: the command path and its arguments. The
/// argument string splits on whitespace; quoting is not supported, the
/// two defaults need none.
fn command_line() -> (PathBuf, Vec<String>) {
    let command = std::env::var("RHEMA_DESKTOP_ACP_COMMAND").unwrap_or_else(|_| "rhema".to_owned());
    let args = std::env::var("RHEMA_DESKTOP_ACP_ARGS")
        .unwrap_or_else(|_| "acp --protocol v2".to_owned())
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    (PathBuf::from(command), args)
}

/// The worker-side commands the handle forwards into the connection.
enum Cmd {
    Submit {
        prompt: String,
        images: Vec<rhema_core::message::Image>,
    },
    Cancel,
    Resume(String),
    NewSession,
    SetModel(String),
    Catalog,
    List,
    Mcp(crate::mcp::Command),
    Shutdown,
}

/// The mutable half of the connection's state, behind the shared
/// mutex: which session is live, its selects, and the replay buffer a
/// resume fills.
#[derive(Default)]
struct Core {
    session_id: Option<String>,
    /// The model select's current value, `kind/model`.
    model: Option<String>,
    /// The session's config selects; the picker reads the model one.
    options: Vec<SessionConfigOption>,
    /// Rows a `session/resume` replay accumulates, sent once the
    /// response lands (it carries the selects).
    replay: Option<Vec<Row>>,
    /// The session those buffered notifications belong to. Updates from
    /// the previously displayed session are discarded during the swap.
    replay_session: Option<String>,
    /// The last cost the agent reported, cumulative for the session.
    cost: f64,
    /// Whether Running opened a turn that Idle still needs to close.
    turn_open: bool,
    /// Whether that open turn came from a job or subagent notification.
    turn_automatic: bool,
    /// MCP requests are concurrent; only the newest response may render.
    mcp_next_id: u64,
    mcp_applied_id: u64,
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
    /// Whether a turn is live, the Running/Idle pair's mirror. The
    /// worker reads it to gate the actions that refuse mid-turn.
    busy: Arc<AtomicBool>,
    /// Accepted prompts not yet closed, including parked prompts.
    accepted: AtomicUsize,
    /// Zero means an unscoped test or embedded-era connection.
    generation: u64,
    gate: Mutex<Gate>,
    events: Sender<UiEvent>,
    waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
    cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    workspace: PathBuf,
    /// The agent's display name (its binary), for the backend chip.
    label: String,
    core: Mutex<Core>,
}

impl Shared {
    fn core(&self) -> std::sync::MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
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
        let pending = {
            let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            gate.active = true;
            std::mem::take(&mut gate.pending)
        };
        for event in pending {
            self.send(event);
        }
    }

    fn retire(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = false;
        gate.pending.clear();
        drop(gate);
        self.accepted.store(0, Ordering::Relaxed);
        self.busy.store(false, Ordering::Relaxed);
    }

    fn fail(&self, message: String) {
        self.accepted.store(0, Ordering::Relaxed);
        self.busy.store(false, Ordering::Relaxed);
        self.emit(UiEvent::BackendFailed(message));
    }
}

/// The worker-side handle: sends commands into the connection task.
pub struct Acp {
    cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    pub busy: Arc<AtomicBool>,
    shared: Arc<Shared>,
}

impl Acp {
    /// Spawns the agent and runs the client connection on `rt`.
    /// Returns once the handshake is through (initialize, the
    /// credential check, the first session) or after
    /// [`HANDSHAKE_TIMEOUT`]; a failure before the session came up is
    /// the `Err` the worker falls back from.
    #[allow(clippy::too_many_lines)]
    /// Starts a candidate whose events stay buffered until `activate`.
    pub fn start_generated(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
        generation: u64,
    ) -> Result<Acp> {
        let (command, args) = command_line();
        let label = command
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "rhema".to_owned());
        let mut config = AcpAgentConfig::new(command);
        if !args.is_empty() {
            config = config.args(args);
        }
        Self::start_with_transport(
            handle,
            workspace,
            events,
            waker,
            AcpAgent::new(config),
            label,
            generation,
        )
    }

    /// The spawn with the transport injected: the tests drive the
    /// same client against an in-process mock agent on a channel pair.
    fn start_with_transport<T: ConnectTo<Client> + 'static>(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
        transport: T,
        label: String,
        generation: u64,
    ) -> Result<Acp> {
        start_body(
            handle, workspace, events, waker, transport, label, generation,
        )
    }

    /// Sends a prompt. The agent parks it behind a running turn; the
    /// UI holds its bubble until this prompt's own Running update.
    pub fn submit(&self, prompt: String, images: Vec<rhema_core::message::Image>) {
        // Mark the turn before queuing it. The worker can otherwise
        // process a resume immediately after this call, before the
        // connection task handles the prompt and sees a Running update.
        self.shared.accepted.fetch_add(1, Ordering::Relaxed);
        self.busy.store(true, Ordering::Relaxed);
        if self.cmds.send(Cmd::Submit { prompt, images }).is_err() {
            self.shared.accepted.store(0, Ordering::Relaxed);
            self.busy.store(false, Ordering::Relaxed);
        }
    }

    /// Cancels the running turn; prompts parked behind it are
    /// dropped, the agent's queue discipline.
    pub fn cancel(&self) {
        // The UI drops every parked bubble on Cancel. Keep only the
        // foreground acceptance in the worker's count; a prompt caught
        // before Running raises the count again when its cancelled
        // Running/Idle pair arrives.
        let (open, automatic) = {
            let core = self.shared.core();
            (core.turn_open, core.turn_automatic)
        };
        self.shared
            .accepted
            .store(usize::from(open && !automatic), Ordering::Relaxed);
        self.busy.store(open, Ordering::Relaxed);
        let _ = self.cmds.send(Cmd::Cancel);
    }

    /// Loads a saved session, the id the sidebar listed. In ACP mode
    /// the sidebar's "path" is the agent's session id, opaque here.
    pub fn resume(&self, id: String) {
        let _ = self.cmds.send(Cmd::Resume(id));
    }

    /// Starts a fresh conversation.
    pub fn new_session(&self) {
        let _ = self.cmds.send(Cmd::NewSession);
    }

    /// Switches the model. The picker's qualified spelling for an ACP
    /// row is `/<select value>` (the rows carry an empty instance), so
    /// the prefix strips off here.
    pub fn set_model(&self, qualified: String) {
        let value = qualified.strip_prefix('/').unwrap_or(&qualified).to_owned();
        let _ = self.cmds.send(Cmd::SetModel(value));
    }

    /// Reads or changes the live session's MCP settings.
    pub fn mcp(&self, command: crate::mcp::Command) {
        let _ = self.cmds.send(Cmd::Mcp(command));
    }

    /// Re-emits the picker rows from the session's model select.
    pub fn catalog(&self) {
        let _ = self.cmds.send(Cmd::Catalog);
    }

    /// Ends the connection; the agent process is shut down with it.
    pub fn shutdown(&self) {
        self.shared.retire();
        let _ = self.cmds.send(Cmd::Shutdown);
    }

    /// Publishes a successfully handshaken candidate and its buffered
    /// backend, catalog, session, and session-list events.
    pub fn activate(&self) {
        self.shared.activate();
    }
}

/// The spawn's body, split from the associated function so the impl
/// block stays readable.
fn start_body<T: ConnectTo<Client> + 'static>(
    handle: &tokio::runtime::Handle,
    workspace: PathBuf,
    events: Sender<UiEvent>,
    waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
    transport: T,
    label: String,
    generation: u64,
) -> Result<Acp> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
    let busy = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    let shared = Arc::new(Shared {
        busy: busy.clone(),
        accepted: AtomicUsize::new(0),
        generation,
        gate: Mutex::new(Gate {
            active: false,
            pending: Vec::new(),
        }),
        events: events.clone(),
        waker: waker.clone(),
        cmds: tx.clone(),
        workspace,
        label,
        core: Mutex::new(Core::default()),
    });

    // The connection runs for the app's whole life on the worker's
    // runtime; nothing joins it. A death after the handshake reports
    // through the same feed.
    let loop_shared = shared.clone();
    let connection = handle.spawn(async move {
        let connect_shared = loop_shared.clone();
        let result: Result<(), AcpError> = Client
            .v2()
            .on_receive_request(
                {
                    let shared = loop_shared.clone();
                    async move |request: RequestPermissionRequest, responder, _cx| {
                        permission(&shared, request, responder);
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
                    if let Err(report) = handshake(&cx, &connect_shared).await {
                        let _ = ready_tx.send(Err(anyhow::anyhow!("{report}")));
                        return Err(AcpError::internal_error());
                    }
                    let _ = ready_tx.send(Ok(()));
                    run_loop(&cx, &connect_shared, rx).await
                },
            )
            .await;
        if let Err(err) = result {
            loop_shared.fail(format!("the ACP agent closed the connection: {err}"));
        }
    });

    let acp = Acp {
        cmds: tx,
        busy,
        shared: shared.clone(),
    };
    match ready_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
        Ok(Ok(())) => {
            // Generation zero is the direct/test API. Worker-owned
            // candidates are activated only after the old connection
            // has a generation boundary in the UI event queue.
            if generation == 0 {
                acp.activate();
            }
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

/// The startup sequence: the version handshake, the credential check
/// (its failure is the fallback message), and the first session. The
/// session's selects feed the picker; the saved list feeds the
/// sidebar.
async fn handshake(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
) -> std::result::Result<(), String> {
    let _: InitializeResponse = cx
        .send_request(InitializeRequest::new(
            ProtocolVersion::V2,
            Implementation::new("rhema-desktop", env!("CARGO_PKG_VERSION")),
        ))
        .block_task()
        .await
        .map_err(|err| format!("initialize: {err}"))?;
    let _: AuthStatusResponse = cx
        .send_request(AuthStatusRequest::new())
        .block_task()
        .await
        .map_err(|err| format!("the agent has no credentials to serve on: {err}"))?;
    let session: NewSessionResponse = cx
        .send_request(NewSessionRequest::new(shared.workspace.clone()))
        .block_task()
        .await
        .map_err(|err| format!("session/new: {err}"))?;
    let loaded = {
        let mut core = shared.core();
        core.session_id = Some(id_string(&session.session_id));
        core.options = session.config_options;
        core.model = model_value(&core.options);
        core.cost = 0.0;
        core.turn_open = false;
        core.turn_automatic = false;
        let checkpoint = core.session_id.clone().map(PathBuf::from);
        let model = core.model.as_deref().and_then(bare_model);
        let thinking = effort_from_options(&core.options);
        (checkpoint, model, thinking)
    };
    // SessionLoaded precedes BackendReady, as it does for new and
    // resumed sessions. The UI can therefore accept its first prompt
    // only after the initial empty-session boundary has passed.
    shared.emit(UiEvent::SessionLoaded {
        rows: Vec::new(),
        checkpoint: loaded.0,
        cost: 0.0,
        usage: None,
        model: loaded.1,
        thinking: loaded.2,
    });
    emit_backend(shared);
    emit_catalog_rows(shared);
    let _ = shared.cmds.send(Cmd::List);
    Ok(())
}

/// The session's whole life: one command at a time, answers awaited,
/// updates streamed in by the notification handler on other threads.
async fn run_loop(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Arc<Shared>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Cmd>,
) -> Result<(), AcpError> {
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Submit { prompt, images } => prompt_request(cx, shared, prompt, images).await,
            Cmd::Cancel => {
                if let Some(session_id) = session(shared) {
                    let _ = cx.send_notification(CancelSessionNotification::new(session_id));
                }
            }
            Cmd::Resume(id) => resume_session(cx, shared, id).await,
            Cmd::NewSession => fresh_session(cx, shared).await,
            Cmd::SetModel(value) => switch_model(cx, shared, value).await,
            Cmd::Catalog => emit_catalog_rows(shared),
            Cmd::List => list_sessions(cx, shared).await,
            Cmd::Mcp(command) => {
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
                    mcp_request(&cx, &shared, command, request_id).await;
                });
            }
            Cmd::Shutdown => return Ok(()),
        }
    }
    Ok(())
}

/// Reads or changes MCP settings on the live session. The agent
/// answers with the whole snapshot, so a mutation and its rendered
/// rows cannot drift apart.
async fn mcp_request(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    command: crate::mcp::Command,
    request_id: u64,
) {
    let action = command.action();
    let result = match session(shared) {
        Some(session_id) => {
            let request = crate::mcp::Request {
                session_id,
                command,
            };
            cx.send_request(request)
                .block_task()
                .await
                .map_err(|err| format!("MCP settings: {err}"))
        }
        None => Err("no session is open".to_owned()),
    };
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
        Err(error) => shared.emit(UiEvent::McpFailed { error, action }),
    }
}

/// One prompt: acceptance is the response, the turn is the stream. An
/// error response (a bad image, an unknown session) is that prompt's
/// failure, not the connection's, so the loop stays.
async fn prompt_request(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    prompt: String,
    images: Vec<rhema_core::message::Image>,
) {
    let Some(session_id) = session(shared) else {
        return;
    };
    let mut blocks = Vec::new();
    if !prompt.is_empty() {
        blocks.push(ContentBlock::Text(TextContent::new(prompt.clone())));
    }
    for image in images {
        blocks.push(ContentBlock::Image(ImageContent::new(
            image.inline_data().unwrap_or_default().to_owned(),
            image.media_type.as_str(),
        )));
    }
    if let Err(err) = cx
        .send_request(PromptRequest::new(session_id, blocks))
        .block_task()
        .await
    {
        let running = shared.core().turn_open;
        let remaining = shared
            .accepted
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                Some(count.saturating_sub(1))
            })
            .map(|count| count.saturating_sub(1))
            .unwrap_or(0);
        shared
            .busy
            .store(running || remaining > 0, Ordering::Relaxed);
        shared.emit(UiEvent::PromptFailed {
            prompt,
            error: format!("the agent refused the prompt: {err}"),
        });
    }
}

/// Starts a fresh conversation; the old session stays in the agent's
/// store and lists in the sidebar.
async fn fresh_session(cx: &ConnectionTo<agent_client_protocol::Agent>, shared: &Shared) {
    let session: NewSessionResponse = match cx
        .send_request(NewSessionRequest::new(shared.workspace.clone()))
        .block_task()
        .await
    {
        Ok(session) => session,
        Err(err) => {
            shared.emit(UiEvent::Notice(
                format!("session/new failed: {err}"),
                NoticeKind::Error,
            ));
            return;
        }
    };
    {
        let mut core = shared.core();
        core.session_id = Some(id_string(&session.session_id));
        core.options = session.config_options;
        core.model = model_value(&core.options);
        core.cost = 0.0;
        core.replay = None;
        core.replay_session = None;
        core.turn_open = false;
        core.turn_automatic = false;
        core.mcp_applied_id = core.mcp_next_id;
    }
    shared.emit(UiEvent::SessionLoaded {
        rows: Vec::new(),
        checkpoint: session_path(shared),
        cost: 0.0,
        usage: None,
        model: model_bare(shared),
        thinking: effort_of(shared),
    });
    emit_backend(shared);
    emit_catalog_rows(shared);
    let _ = shared.cmds.send(Cmd::List);
}

/// Loads a saved session: the agent replays its history as updates
/// (buffered in [`Core::replay`]) before the response lands, and the
/// response carries the session's selects.
async fn resume_session(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    id: String,
) {
    {
        let mut core = shared.core();
        core.replay = Some(Vec::new());
        core.replay_session = Some(id.clone());
        core.cost = 0.0;
    }
    let response: Result<ResumeSessionResponse, _> = cx
        .send_request(ResumeSessionRequest::new(
            id.as_str(),
            shared.workspace.clone(),
        ))
        .block_task()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            #[cfg(test)]
            eprintln!("acp-test: resume failed: {err}");
            {
                let mut core = shared.core();
                core.replay = None;
                core.replay_session = None;
            }
            shared.emit(UiEvent::Notice(
                format!("resume failed: {err}"),
                NoticeKind::Error,
            ));
            return;
        }
    };
    let (rows, cost) = {
        let mut core = shared.core();
        let rows = core.replay.take().unwrap_or_default();
        core.replay_session = None;
        core.session_id = Some(id.clone());
        core.options = response.config_options;
        core.model = model_value(&core.options);
        core.turn_open = false;
        core.turn_automatic = false;
        core.mcp_applied_id = core.mcp_next_id;
        (rows, core.cost)
    };
    let model = model_bare(shared);
    let thinking = effort_of(shared);
    shared.emit(UiEvent::SessionLoaded {
        rows,
        checkpoint: Some(PathBuf::from(&id)),
        cost,
        usage: None,
        model,
        thinking,
    });
    emit_backend(shared);
    emit_catalog_rows(shared);
    let _ = shared.cmds.send(Cmd::List);
}

/// Switches the model through the session's config select; the
/// response's selects refresh the picker's facts.
async fn switch_model(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    value: String,
) {
    let Some(session_id) = session(shared) else {
        return;
    };
    let response: Result<SetSessionConfigOptionResponse, _> = cx
        .send_request(SetSessionConfigOptionRequest::new(
            session_id,
            SessionConfigId::new("model"),
            SessionConfigOptionValue::Id {
                value: SessionConfigValueId::new(value.clone()),
            },
        ))
        .block_task()
        .await;
    match response {
        Ok(response) => {
            let thinking = {
                let mut core = shared.core();
                core.options = response.config_options;
                core.model = Some(value.clone());
                effort_from_options(&core.options)
            };
            shared.emit(UiEvent::ThinkingChanged(thinking));
            // The picker's qualified spelling for an ACP row.
            shared.emit(UiEvent::ModelChanged(format!("/{value}")));
            emit_backend(shared);
            emit_catalog_rows(shared);
        }
        Err(err) => shared.emit(UiEvent::Notice(
            format!("the model switch failed: {err}"),
            NoticeKind::Error,
        )),
    }
}

/// The saved sessions, the sidebar's rows. The "path" carries the
/// session id, opaque in this mode; `resume` sends it back.
async fn list_sessions(cx: &ConnectionTo<agent_client_protocol::Agent>, shared: &Shared) {
    let mut infos = Vec::new();
    let mut cursor = None;
    loop {
        let mut request = ListSessionsRequest::new();
        request.cwd = Some(AbsolutePath::new(shared.workspace.clone()));
        request.cursor = cursor.clone();
        let response: ListSessionsResponse = match cx.send_request(request).block_task().await {
            Ok(response) => response,
            Err(err) => {
                shared.emit(UiEvent::Notice(
                    format!("session/list failed: {err}"),
                    NoticeKind::Error,
                ));
                return;
            }
        };
        infos.extend(response.sessions);
        match response.next_cursor {
            Some(next) => {
                if cursor.as_ref() == Some(&next) {
                    shared.emit(UiEvent::Notice(
                        "session/list returned a repeated cursor".to_owned(),
                        NoticeKind::Error,
                    ));
                    return;
                }
                cursor = Some(next);
            }
            None => break,
        }
    }

    let active = session(shared);
    let rows: Vec<SessionRow> = infos
        .into_iter()
        .map(|info| {
            let id = id_string(&info.session_id);
            SessionRow {
                path: PathBuf::from(&id),
                title: info.title.unwrap_or_else(|| "Saved session".to_owned()),
                saved_ms: info
                    .updated_at
                    .as_deref()
                    .and_then(rfc3339_to_ms)
                    .unwrap_or(0),
                active: active.as_deref() == Some(id.as_str()),
            }
        })
        .collect();
    shared.emit(UiEvent::Sessions(rows));
}

/// The picker's rows, read from the session's model select: the value
/// is `kind/model`, the name the model's display name, the
/// description the facts line the TUI's picker shows.
fn emit_catalog_rows(shared: &Shared) {
    let core = shared.core();
    let Some(current) = core.model.clone() else {
        shared.emit(UiEvent::CatalogFailed(
            "the agent exposes no model select".to_owned(),
        ));
        return;
    };
    let options = match select_of(&core.options, "model") {
        Some(select) => select,
        None => {
            shared.emit(UiEvent::CatalogFailed(
                "the agent exposes no model select".to_owned(),
            ));
            return;
        }
    };
    let rows: Vec<ModelRow> = select_options(&options)
        .into_iter()
        .map(|option| {
            let (value, card) = model_card(option);
            ModelRow {
                card,
                // The instance column stays empty: the qualified
                // spelling of an ACP row is `/<value>`.
                instance: String::new(),
                selected: value == current,
            }
        })
        .collect();
    drop(core);
    shared.emit(UiEvent::Catalog(rows));
}

/// The backend chip's facts, off the session's selects.
fn emit_backend(shared: &Shared) {
    let core = shared.core();
    let vision = core.model.as_deref().and_then(|current| {
        let select = select_of(&core.options, "model")?;
        select_options(&select)
            .into_iter()
            .find(|option| option.value.0.as_ref() == current)
            .and_then(|option| model_card(option).1.supports_vision)
    });
    let info = crate::state::BackendInfo {
        kind: "acp".to_owned(),
        instance: Some(shared.label.clone()),
        model: core.model.as_deref().and_then(bare_model),
        vision,
    };
    drop(core);
    shared.emit(UiEvent::BackendReady(info));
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
/// without `rhema/vision` is not declared vision-capable.
fn model_card(option: SessionConfigSelectOption) -> (String, ModelCard) {
    let value = option.value.0.as_ref().to_owned();
    let meta = option.meta.unwrap_or_default();
    let input_token_limit = meta
        .get("rhema/context_window")
        .and_then(serde_json::Value::as_u64);
    let pricing = match (
        meta.get("rhema/input_usd_per_mtok")
            .and_then(serde_json::Value::as_f64),
        meta.get("rhema/output_usd_per_mtok")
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
        .get("rhema/vision")
        .and_then(serde_json::Value::as_bool);
    let card = ModelCard {
        id: value.clone(),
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
    (value, card)
}

/// The live session id, cloned out.
fn session(shared: &Shared) -> Option<String> {
    shared.core().session_id.clone()
}

/// The checkpoint path the UI tracks, the session id as an opaque
/// "path".
fn session_path(shared: &Shared) -> Option<PathBuf> {
    session(shared).map(PathBuf::from)
}

/// The model select's current value, `kind/model`.
fn model_value(options: &[SessionConfigOption]) -> Option<String> {
    let select = select_of(options, "model")?;
    Some(select.current_value.0.as_ref().to_owned())
}

/// The model as the UI's backend chip spells it: the bare id.
fn model_bare(shared: &Shared) -> Option<String> {
    let core = shared.core();
    core.model.as_deref().and_then(bare_model)
}

pub(crate) fn bare_model(value: &str) -> Option<String> {
    let value = value.strip_prefix('/').unwrap_or(value);
    Some(
        value
            .split_once('/')
            .map(|(_, model)| model)
            .unwrap_or(value)
            .to_owned(),
    )
}

/// The thinking select's current level, for the UI's effort chip.
fn effort_of(shared: &Shared) -> ThinkingEffort {
    effort_from_options(&shared.core().options)
}

fn effort_from_options(options: &[SessionConfigOption]) -> ThinkingEffort {
    match select_of(options, "thinking") {
        Some(select) => {
            ThinkingEffort::parse(select.current_value.0.as_ref()).unwrap_or(ThinkingEffort::Medium)
        }
        None => ThinkingEffort::Medium,
    }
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

/// Whether an update belongs to the session the window is showing.
/// During resume only the incoming session is accepted; at every other
/// time only the active one is. This keeps a late chunk from an old turn
/// out of the transcript the user just switched to.
fn session_accepted(shared: &Shared, id: &SessionId) -> bool {
    let core = shared.core();
    let id = id_string(id);
    match core.replay_session.as_deref() {
        Some(replay) => id == replay,
        None => core.session_id.as_deref() == Some(id.as_str()),
    }
}

fn on_session_update(shared: &Shared, id: &SessionId, update: SessionUpdate) {
    if session_accepted(shared, id) {
        on_update(shared, update);
    }
}

/// One `session/update`, the wire's whole live surface, mapped onto
/// the embedded path's events. The desktop draws its own prompt bubbles,
/// so the agent's `UserMessage` echo is ignored; the Running/Idle pair
/// brackets the turn; a replay buffers into rows instead of streaming.
fn on_update(shared: &Shared, update: SessionUpdate) {
    match update {
        SessionUpdate::UserMessageChunk(chunk) => match &chunk.content {
            ContentBlock::Text(text) => replay_text(shared, true, text.text.clone()),
            ContentBlock::Image(image) => replay_image(shared, image.data.clone()),
            _ => {}
        },
        SessionUpdate::AgentMessageChunk(chunk) => {
            let text = text_of(&chunk);
            if text.is_empty() {
                return;
            }
            if shared.core().replay.is_some() {
                replay_text(shared, false, text);
            } else {
                shared.emit(UiEvent::TextDelta(text));
            }
        }
        SessionUpdate::AgentThoughtChunk(chunk) => {
            // History has no thinking to replay; live only.
            if shared.core().replay.is_none() {
                shared.emit(UiEvent::ThinkingDelta(text_of(&chunk)));
            }
        }
        SessionUpdate::ToolCallUpdate(update) => tool_update(shared, update),
        SessionUpdate::UserMessage(_) => {}
        SessionUpdate::StateUpdate(StateUpdate::Running(running)) => {
            let automatic = running
                .meta
                .as_ref()
                .and_then(|meta| meta.get("rhema"))
                .and_then(|meta| meta.get("automatic"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            {
                let mut core = shared.core();
                core.turn_open = true;
                core.turn_automatic = automatic;
            }
            if !automatic {
                shared.accepted.fetch_max(1, Ordering::Relaxed);
            }
            shared.busy.store(true, Ordering::Relaxed);
            shared.emit(if automatic {
                UiEvent::AutomaticTurnStart
            } else {
                UiEvent::TurnStart
            });
        }
        SessionUpdate::StateUpdate(StateUpdate::Idle(idle)) => {
            let (was_open, automatic, cost) = {
                let mut core = shared.core();
                (
                    std::mem::take(&mut core.turn_open),
                    std::mem::take(&mut core.turn_automatic),
                    core.cost,
                )
            };
            let remaining = if automatic {
                shared.accepted.load(Ordering::Relaxed)
            } else {
                shared
                    .accepted
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                        Some(count.saturating_sub(1))
                    })
                    .map(|count| count.saturating_sub(1))
                    .unwrap_or(0)
            };
            shared.busy.store(remaining > 0, Ordering::Relaxed);
            // Idle snapshots without a preceding Running do not finish
            // somebody else's turn.
            if !was_open {
                return;
            }
            let error = match &idle.stop_reason {
                Some(StopReason::Error(details)) => Some(details.error.as_ref().map_or_else(
                    || "the agent stopped with an error".to_owned(),
                    |err| err.to_string(),
                )),
                _ => None,
            };
            let done = |ok, error, cost| {
                if automatic {
                    UiEvent::AutomaticTurnDone { ok, error, cost }
                } else {
                    UiEvent::TurnDone { ok, error, cost }
                }
            };
            shared.emit(done(error.is_none(), error, cost));
        }
        SessionUpdate::UsageUpdate(usage) => {
            let mut core = shared.core();
            if let MaybeUndefined::Value(cost) = &usage.cost {
                core.cost = cost.amount;
            }
            let used = into_value(usage.used).unwrap_or(0).min(u64::from(u32::MAX)) as u32;
            let cost = core.cost;
            drop(core);
            shared.emit(UiEvent::Usage(Usage {
                input_tokens: used,
                output_tokens: 0,
                cached_input_tokens: 0,
                cost_usd: (cost > 0.0).then_some(cost),
            }));
        }
        SessionUpdate::SessionInfoUpdate(_) => {
            // A title was earned or the activity stamp moved: the
            // sidebar re-reads.
            let _ = shared.cmds.send(Cmd::List);
        }
        SessionUpdate::ConfigOptionUpdate(update) => {
            let (current, thinking) = {
                let mut core = shared.core();
                core.options = update.config_options;
                core.model = model_value(&core.options);
                (core.model.clone(), effort_from_options(&core.options))
            };
            shared.emit(UiEvent::ThinkingChanged(thinking));
            if let Some(current) = current {
                // The picker's qualified spelling for an ACP row.
                shared.emit(UiEvent::ModelChanged(format!("/{current}")));
            }
            emit_backend(shared);
            emit_catalog_rows(shared);
        }
        SessionUpdate::Notice(notice) => {
            if is_automatic_notice(&notice) {
                let replayed = {
                    let mut core = shared.core();
                    if let Some(rows) = core.replay.as_mut() {
                        rows.push(Row::Automatic(notice.title.clone()));
                        true
                    } else {
                        false
                    }
                };
                if !replayed {
                    shared.emit(UiEvent::Automatic(notice.title));
                }
            } else {
                let error = matches!(notice.severity, NoticeSeverity::Error);
                shared.emit(UiEvent::Notice(
                    notice.title,
                    if error {
                        NoticeKind::Error
                    } else {
                        NoticeKind::Info
                    },
                ));
            }
        }
        // The replay's rows wait for the resume response, which
        // carries the selects the SessionLoaded needs.
        SessionUpdate::ReplayComplete(_) => {}
        // Plan rows, command lists, modes: nothing the desktop
        // renders yet.
        _ => {}
    }
}

/// Whether a notice carries the agent's automatic card contract. The
/// metadata belongs to the notice, not the session/update envelope.
fn is_automatic_notice(notice: &Notice) -> bool {
    let Some(rhema) = notice.meta.as_ref().and_then(|meta| meta.get("rhema")) else {
        return false;
    };
    rhema.get("automatic").and_then(serde_json::Value::as_bool) == Some(true)
        && matches!(
            rhema.get("kind").and_then(serde_json::Value::as_str),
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

/// Appends replay text to the buffered rows: same-role neighbors
/// merge, a role change opens a row, matching the history's shape.
fn replay_text(shared: &Shared, user: bool, text: String) {
    if text.trim().is_empty() {
        return;
    }
    let mut core = shared.core();
    let Some(rows) = core.replay.as_mut() else {
        return;
    };
    match rows.last_mut() {
        Some(Row::User { text: last, .. }) if user => {
            if !last.is_empty() {
                last.push('\n');
            }
            last.push_str(&text);
        }
        Some(Row::Assistant { text: last, .. }) if !user => {
            last.push('\n');
            last.push_str(&text);
        }
        _ => {
            rows.push(if user {
                Row::User {
                    text,
                    images: Vec::new(),
                }
            } else {
                Row::Assistant {
                    text,
                    streaming: false,
                }
            });
        }
    }
}

/// A replayed user image joins the preceding user bubble. Live user
/// echoes are ignored here because the composer already drew the row.
fn replay_image(shared: &Shared, data: String) {
    if data.is_empty() {
        return;
    }
    let mut core = shared.core();
    let Some(rows) = core.replay.as_mut() else {
        return;
    };
    let image = crate::state::SentImage::pending(data);
    match rows.last_mut() {
        Some(Row::User { images, .. }) => images.push(image),
        _ => rows.push(Row::User {
            text: String::new(),
            images: vec![image],
        }),
    }
}

/// One tool call update, live or replayed. A pending call opens the
/// row, in-progress content streams into it, the completed update
/// closes it with the full output, the error mark, and the raw
/// arguments the row's title renders from.
fn tool_update(shared: &Shared, update: ToolCallUpdate) {
    let id = update.tool_call_id.0.as_ref().to_owned();
    let status = match into_value(update.status.clone()) {
        Some(status) => status,
        None => return,
    };
    let name = into_value(update.name.clone());
    let content: Vec<String> = match into_value(update.content.clone()) {
        Some(blocks) => blocks.iter().filter_map(text_content).collect(),
        None => Vec::new(),
    };
    let raw_input = into_value(update.raw_input.clone());
    let raw_output = into_value(update.raw_output.clone());
    let title = into_value(update.title.clone());
    // The protocol's name is the tool identifier; its title is the
    // human-readable command. Prefer the identifier so bash intents and
    // elevated-command styling still work when the result arrives.
    let display_name = name
        .clone()
        .or(title)
        .filter(|name| !name.trim().is_empty());
    let completed = matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed);
    let is_error = matches!(status, ToolCallStatus::Failed);

    if shared.core().replay.is_some() {
        replay_tool(shared, &id, name, status, content, raw_input, raw_output);
        return;
    }
    match status {
        ToolCallStatus::Pending => {
            shared.emit(UiEvent::ToolCallStart {
                id,
                name: display_name.unwrap_or_else(|| "tool".to_owned()),
            });
        }
        ToolCallStatus::InProgress => {
            if let Some(name) = display_name {
                shared.emit(UiEvent::ToolCallName {
                    id: id.clone(),
                    name,
                });
            }
            for chunk in content {
                shared.emit(UiEvent::ToolOutputDelta {
                    id: id.clone(),
                    chunk,
                });
            }
        }
        _ if completed => {
            // The row's display line lands first: the wire names a
            // call in its completed update, the announce may have had
            // no name at all (a permission subject carries none).
            if let Some(name) = display_name {
                shared.emit(UiEvent::ToolCallName {
                    id: id.clone(),
                    name,
                });
            }
            // The row's arguments land once, complete, before the
            // result closes it.
            if let Some(args) = raw_input.as_ref() {
                shared.emit(UiEvent::ToolCallArgsDelta {
                    id: id.clone(),
                    delta: args.to_string(),
                });
            }
            shared.emit(UiEvent::ToolResult {
                id,
                content: content.join("\n"),
                is_error,
                code: exit_code(raw_output.as_ref()),
            });
        }
        _ => {}
    }
}

/// Fills the replay buffer's tool row: a pending call opens it (the
/// replay announces calls before their results), later updates close
/// it.
#[allow(clippy::too_many_arguments)]
fn replay_tool(
    shared: &Shared,
    id: &str,
    name: Option<String>,
    status: ToolCallStatus,
    content: Vec<String>,
    raw_input: Option<serde_json::Value>,
    raw_output: Option<serde_json::Value>,
) {
    let mut core = shared.core();
    let Some(rows) = core.replay.as_mut() else {
        return;
    };
    let row = rows.iter_mut().rev().find_map(|row| match row {
        Row::Tool(tool) if tool.id == id => Some(tool),
        _ => None,
    });
    let row = match row {
        Some(row) => row,
        None => {
            rows.push(Row::Tool(ToolRow {
                id: id.to_owned(),
                name: name.clone().unwrap_or_else(|| "tool".to_owned()),
                args: String::new(),
                output: String::new(),
                output_lines: 0,
                exit: None,
                error: false,
                running: false,
                expanded: false,
            }));
            let Some(Row::Tool(row)) = rows.last_mut() else {
                return;
            };
            row
        }
    };
    if let Some(name) = name {
        row.name = name;
    }
    if let Some(args) = &raw_input {
        row.args = args.to_string();
        if row.name == "tool"
            && let Some(command) = args.get("command").and_then(serde_json::Value::as_str)
        {
            row.name = command.to_owned();
        }
    }
    match status {
        ToolCallStatus::Completed | ToolCallStatus::Failed => {
            row.output = content.join("\n");
            row.output_lines = row.output.lines().count();
            row.error = matches!(status, ToolCallStatus::Failed);
            row.exit = exit_code(raw_output.as_ref());
        }
        ToolCallStatus::InProgress => {
            row.output.push_str(&content.join("\n"));
            row.output_lines = row.output.lines().count();
        }
        ToolCallStatus::Pending => {}
        _ => {}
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

/// The permission card: forward the request to the UI and answer from
/// a blocking task, so the dispatch loop keeps flowing while the card
/// waits for a human.
fn permission(
    shared: &Shared,
    request: RequestPermissionRequest,
    responder: agent_client_protocol::v2::Responder<RequestPermissionResponse>,
) {
    if !session_accepted(shared, &request.session_id) {
        let _ = responder.respond(RequestPermissionResponse::new(
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                PermissionOptionId::new("reject-once"),
            )),
        ));
        return;
    }
    let command = permission_command(&request);
    // The pending call shows in the transcript while the card waits,
    // exactly as a client-side tool_call upsert should.
    if let Some(RequestPermissionSubject::ToolCall(subject)) = request.subject.as_ref() {
        tool_update(shared, subject.tool_call.clone());
    }
    let (answer_tx, answer_rx) = std::sync::mpsc::channel::<PermissionChoice>();
    // RHEMA_DESKTOP_ACP_ALLOW=1 answers every request with the
    // agent's "always allow": headless runs and fully trusted agents.
    let auto_allow = std::env::var("RHEMA_DESKTOP_ACP_ALLOW").is_ok_and(|v| v != "0");
    if !auto_allow {
        shared.emit(UiEvent::Approval {
            command: command.clone(),
            answer: answer_tx,
        });
    }
    // The answer parks a blocking task: this handler runs on the
    // SDK's dispatch loop, and a parked one holds the whole
    // connection — the stream would freeze for as long as the card
    // sits unanswered.
    tokio::task::spawn_blocking(move || {
        let choice = if auto_allow {
            PermissionChoice::AllowAlways
        } else {
            answer_rx.recv().unwrap_or(PermissionChoice::Deny)
        };
        let option_id = match choice {
            // The agent's own option ids: "always" is remembered
            // agent-side, the session keeps the decision.
            PermissionChoice::Deny => "reject-once",
            PermissionChoice::Allow => "allow-once",
            PermissionChoice::AllowAlways => "allow-always",
        };
        let _ = responder.respond(RequestPermissionResponse::new(
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                PermissionOptionId::new(option_id),
            )),
        ));
    });
}

/// The command the card shows: the subject's raw input when it names
/// one, the request's title otherwise (the agent's title is the
/// command for bash-shaped calls, the tool name for the rest).
fn permission_command(request: &RequestPermissionRequest) -> String {
    if let Some(RequestPermissionSubject::ToolCall(subject)) = request.subject.as_ref()
        && let MaybeUndefined::Value(args) = &subject.tool_call.raw_input
        && let Some(command) = args.get("command").and_then(serde_json::Value::as_str)
    {
        return command.to_owned();
    }
    request.title.clone()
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
    let (time, offset) = match rest.split_once(['+', '-']) {
        Some((time, offset)) => (time, Some((rest.starts_with('-'), offset))),
        None => (rest.trim_end_matches('Z'), None),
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
    use super::*;
    use std::collections::VecDeque;
    use std::path::Path;

    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::v2::schema::{
        AuthState, AuthStatusResponse, ContentChunk, IdleStateUpdate, ListSessionsResponse,
        MessageId, NewSessionResponse, PromptResponse, ReplayComplete, ResumeSessionResponse,
        RunningStateUpdate, SessionConfigSelectOption, SessionInfo,
    };
    use agent_client_protocol::{Agent, Channel};

    const CARD_LINE: &str = "background job finished";

    fn test_shared() -> (Shared, std::sync::mpsc::Receiver<UiEvent>) {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Shared {
                busy: Arc::new(AtomicBool::new(false)),
                accepted: AtomicUsize::new(0),
                generation: 0,
                gate: Mutex::new(Gate::default()),
                events,
                waker: Arc::new(Mutex::new(None)),
                cmds,
                workspace: PathBuf::new(),
                label: "mock".to_owned(),
                core: Mutex::new(Core::default()),
            },
            rx,
        )
    }

    fn notice_with_rhema(rhema: serde_json::Value) -> Notice {
        Notice::new(NoticeSeverity::Info, CARD_LINE)
            .meta(serde_json::Map::from_iter([("rhema".to_owned(), rhema)]))
    }

    fn emitted_notice_event(notice: Notice) -> UiEvent {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            accepted: AtomicUsize::new(0),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: Arc::new(Mutex::new(None)),
            cmds,
            workspace: PathBuf::new(),
            label: "mock".to_owned(),
            core: Mutex::new(Core::default()),
        };

        on_update(&shared, SessionUpdate::Notice(notice));
        let event = rx.try_recv().expect("the notice emitted one UI event");
        assert!(
            rx.try_recv().is_err(),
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
            ..Core::default()
        };
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            accepted: AtomicUsize::new(0),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: Arc::new(Mutex::new(None)),
            cmds,
            workspace: PathBuf::new(),
            label: "mock".to_owned(),
            core: Mutex::new(core),
        };

        on_update(
            &shared,
            SessionUpdate::Notice(notice_with_rhema(serde_json::json!({
                "automatic": true,
                "kind": "job"
            }))),
        );

        assert!(rx.try_recv().is_err(), "replay emitted a live event");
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
            accepted: AtomicUsize::new(0),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: Arc::new(Mutex::new(None)),
            cmds,
            workspace: PathBuf::new(),
            label: "mock".to_owned(),
            core: Mutex::new(Core {
                replay: Some(Vec::new()),
                ..Core::default()
            }),
        };
        let message_id = MessageId::new("message");
        on_update(
            &shared,
            SessionUpdate::UserMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("look at this")),
                message_id.clone(),
            )),
        );
        on_update(
            &shared,
            SessionUpdate::UserMessageChunk(ContentChunk::new(
                ContentBlock::Image(agent_client_protocol::v2::schema::ImageContent::new(
                    "aGVsbG8=",
                    "image/png",
                )),
                message_id,
            )),
        );

        assert!(rx.try_recv().is_err(), "replay emitted a live event");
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
    fn submit_marks_busy_before_the_command_is_queued() {
        let (cmds, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let busy = Arc::new(AtomicBool::new(false));
        let (events, _events_rx) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            busy: busy.clone(),
            accepted: AtomicUsize::new(0),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: Arc::new(Mutex::new(None)),
            cmds: cmds.clone(),
            workspace: PathBuf::new(),
            label: "mock".to_owned(),
            core: Mutex::new(Core::default()),
        });
        let acp = Acp {
            cmds,
            busy: busy.clone(),
            shared,
        };
        acp.submit("hi".to_owned(), Vec::new());
        assert!(busy.load(Ordering::Relaxed));
        assert!(matches!(rx.try_recv(), Ok(Cmd::Submit { .. })));
        drop(rx);
        acp.submit("again".to_owned(), Vec::new());
        assert!(!busy.load(Ordering::Relaxed));
    }

    #[test]
    fn updates_from_another_session_never_reach_the_transcript() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let core = Core {
            session_id: Some("new".to_owned()),
            ..Core::default()
        };
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            accepted: AtomicUsize::new(0),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: Arc::new(Mutex::new(None)),
            cmds,
            workspace: PathBuf::new(),
            label: "mock".to_owned(),
            core: Mutex::new(core),
        };
        let chunk = || {
            SessionUpdate::AgentMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("stale")),
                MessageId::new("message"),
            ))
        };
        on_session_update(&shared, &SessionId::new("old"), chunk());
        assert!(rx.try_recv().is_err());
        on_session_update(&shared, &SessionId::new("new"), chunk());
        assert!(matches!(rx.try_recv(), Ok(UiEvent::TextDelta(text)) if text == "stale"));
    }

    #[test]
    fn resume_rejects_the_old_sessions_late_updates() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let core = Core {
            session_id: Some("old".to_owned()),
            replay: Some(Vec::new()),
            replay_session: Some("new".to_owned()),
            ..Core::default()
        };
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            accepted: AtomicUsize::new(0),
            generation: 0,
            gate: Mutex::new(Gate::default()),
            events,
            waker: Arc::new(Mutex::new(None)),
            cmds,
            workspace: PathBuf::new(),
            label: "mock".to_owned(),
            core: Mutex::new(core),
        };
        let chunk = || {
            SessionUpdate::AgentMessageChunk(ContentChunk::new(
                ContentBlock::Text(TextContent::new("replayed")),
                MessageId::new("message"),
            ))
        };
        on_session_update(&shared, &SessionId::new("old"), chunk());
        assert!(rx.try_recv().is_err());
        assert!(shared.core().replay.as_ref().is_some_and(Vec::is_empty));
        on_session_update(&shared, &SessionId::new("new"), chunk());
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
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert!(rx.try_recv().is_err());

        on_update(
            &shared,
            SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
        );
        on_update(
            &shared,
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert!(matches!(rx.try_recv(), Ok(UiEvent::TurnStart)));
        assert!(matches!(rx.try_recv(), Ok(UiEvent::TurnDone { .. })));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_parked_acceptance_keeps_the_worker_busy_between_turns() {
        let (shared, rx) = test_shared();
        shared.accepted.store(2, Ordering::Relaxed);
        for remaining in [1, 0] {
            on_update(
                &shared,
                SessionUpdate::StateUpdate(StateUpdate::Running(Default::default())),
            );
            on_update(
                &shared,
                SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
            );
            assert_eq!(
                shared.accepted.load(Ordering::Relaxed),
                remaining,
                "accepted count after Idle"
            );
            assert_eq!(shared.busy.load(Ordering::Relaxed), remaining > 0);
            assert!(matches!(rx.try_recv(), Ok(UiEvent::TurnStart)));
            assert!(matches!(rx.try_recv(), Ok(UiEvent::TurnDone { .. })));
        }
    }

    #[test]
    fn an_automatic_turn_does_not_consume_user_acceptances() {
        let (shared, rx) = test_shared();
        shared.accepted.store(2, Ordering::Relaxed);
        let meta = notice_with_rhema(serde_json::json!({
            "automatic": true,
            "kind": "job"
        }))
        .meta;
        on_update(
            &shared,
            SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new().meta(meta))),
        );
        on_update(
            &shared,
            SessionUpdate::StateUpdate(StateUpdate::Idle(Default::default())),
        );
        assert_eq!(shared.accepted.load(Ordering::Relaxed), 2);
        assert!(shared.busy.load(Ordering::Relaxed));
        assert!(matches!(rx.try_recv(), Ok(UiEvent::AutomaticTurnStart)));
        assert!(matches!(
            rx.try_recv(),
            Ok(UiEvent::AutomaticTurnDone { ok: true, .. })
        ));
    }

    #[test]
    fn candidate_events_wait_for_activation_and_stop_after_retirement() {
        let (events, rx) = std::sync::mpsc::channel();
        let (cmds, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Shared {
            busy: Arc::new(AtomicBool::new(false)),
            accepted: AtomicUsize::new(0),
            generation: 9,
            gate: Mutex::new(Gate {
                active: false,
                pending: Vec::new(),
            }),
            events,
            waker: Arc::new(Mutex::new(None)),
            cmds,
            workspace: PathBuf::new(),
            label: "mock".to_owned(),
            core: Mutex::new(Core::default()),
        };
        shared.emit(UiEvent::Notice("candidate".to_owned(), NoticeKind::Info));
        assert!(rx.try_recv().is_err());
        shared.activate();
        assert!(matches!(
            rx.try_recv(),
            Ok(UiEvent::ScopedBackendEvent(9, event))
                if matches!(*event, UiEvent::Notice(_, _))
        ));
        shared.retire();
        shared.emit(UiEvent::Notice("stale".to_owned(), NoticeKind::Info));
        assert!(rx.try_recv().is_err());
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
    fn model_cards_read_capability_and_price_metadata() {
        let option = SessionConfigSelectOption::new("mock/vision", "Mock Vision").meta(
            serde_json::Map::from_iter([
                (
                    "rhema/context_window".to_owned(),
                    serde_json::json!(128_000),
                ),
                ("rhema/vision".to_owned(), serde_json::json!(true)),
                (
                    "rhema/input_usd_per_mtok".to_owned(),
                    serde_json::json!(1.25),
                ),
                (
                    "rhema/output_usd_per_mtok".to_owned(),
                    serde_json::json!(5.0),
                ),
            ]),
        );
        let (value, card) = model_card(option);
        assert_eq!(value, "mock/vision");
        assert_eq!(card.input_token_limit, Some(128_000));
        assert_eq!(card.supports_vision, Some(true));
        assert_eq!(card.pricing.map(|price| price.output_per_mtok), Some(5.0));

        let (_, plain) = model_card(SessionConfigSelectOption::new("mock/plain", "Plain"));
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
            while let Ok(event) = rx.try_recv() {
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
        let (events, rx) = std::sync::mpsc::channel::<UiEvent>();
        let waker = Arc::new(Mutex::new(None));
        let _client_end = spawn_mock_agent(
            vec!["hello agent".to_owned(), "again".to_owned()],
            vec![(true, "hi".to_owned()), (false, "hello agent".to_owned())],
        );
        let acp = Acp::start_with_transport(
            &rt,
            workspace.to_path_buf(),
            events,
            waker,
            _client_end,
            "mock".to_owned(),
            0,
        )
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
    fn spawn_mock_agent(replies: Vec<String>, replay: Vec<(bool, String)>) -> Channel {
        let (agent_end, client_end) = Channel::duplex();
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
                        let _ = responder.respond(InitializeResponse::new(
                            ProtocolVersion::V2,
                            Implementation::new("mock", "0.0.0"),
                        ));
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
                                    AbsolutePath::new(std::path::PathBuf::from("/ws")),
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
                    async move |_request: ResumeSessionRequest, responder, cx| {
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
                    async move |_notification: CancelSessionNotification, _cx| Ok(()),
                    agent_client_protocol::on_receive_notification!(),
                )
                .connect_to(agent_end)
                .await;
        });
        client_end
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
        // An offset shifts the instant.
        assert_eq!(
            rfc3339_to_ms("2026-12-19T00:00:00.000+01:00"),
            Some(1_797_638_400_000 - 3_600_000)
        );
        assert_eq!(rfc3339_to_ms("not a stamp"), None);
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

        // One turn: the stream brackets the turn, the text lands.
        acp.submit("hi".to_owned(), Vec::new());
        assert!(
            acp.busy.load(Ordering::Relaxed)
                || seen
                    .iter()
                    .any(|event| matches!(event, UiEvent::TurnDone { .. })),
            "submitting did not mark the connection busy"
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

    /// The test failure print: a UiEvent has no Debug (the answer
    /// channel resists it), so events reduce to a short tag.
    fn event_kind(event: &UiEvent) -> &'static str {
        match event {
            UiEvent::TurnStart => "TurnStart",
            UiEvent::AutomaticTurnStart => "AutomaticTurnStart",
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
            UiEvent::Mcp { .. } => "Mcp",
            UiEvent::McpFailed { .. } => "McpFailed",
            UiEvent::Notice(_, _) => "Notice",
            UiEvent::Automatic(_) => "Automatic",
            UiEvent::BackendReady(_) => "BackendReady",
            UiEvent::BackendFailed(_) => "BackendFailed",
            UiEvent::SessionLoaded { .. } => "SessionLoaded",
            UiEvent::Sessions(_) => "Sessions",
            UiEvent::Approval { .. } => "Approval",
            UiEvent::StepStart { .. } => "StepStart",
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
                async |_request: RequestPermissionRequest, responder, _cx| {
                    let _ = responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                            PermissionOptionId::new("reject-once"),
                        )),
                    ));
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
