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
//! rhema built without the `acp-v2` feature rejects `--protocol v2`);
//! a build without the feature reports the failure instead.
//!
//! Approvals ride the wire: the agent's `session/request_permission`
//! is forwarded to the UI as the same approval card the embedded gate
//! raises, and the choice maps back onto the request's option ids. The
//! handler hands the responder to a blocking task instead of parking:
//! request handlers run on the SDK's dispatch loop, and a parked one
//! would hold the whole connection.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::{MaybeUndefined, ProtocolVersion};
use agent_client_protocol::v2::ConnectionTo;
use agent_client_protocol::v2::schema::{
    AbsolutePath, AuthStatusRequest, AuthStatusResponse, CancelSessionNotification, ContentBlock,
    ImageContent, Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, NewSessionRequest, NewSessionResponse, PermissionOptionId, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    RequestPermissionSubject, ResumeSessionRequest, ResumeSessionResponse,
    SelectedPermissionOutcome, SessionConfigId, SessionConfigKind, SessionConfigOption,
    SessionConfigOptionValue, SessionConfigSelect, SessionConfigSelectOptions,
    SessionConfigValueId, SessionId, SessionUpdate, SetSessionConfigOptionRequest,
    SetSessionConfigOptionResponse, StateUpdate, StopReason, TextContent, ToolCallContent,
    ToolCallStatus, ToolCallUpdate, UpdateSessionNotification,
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
    /// The last cost the agent reported, cumulative for the session.
    cost: f64,
}

/// Everything the handlers share: the UI feed and the mutable core.
struct Shared {
    /// Whether a turn is live, the Running/Idle pair's mirror. The
    /// worker reads it to gate the actions that refuse mid-turn.
    busy: AtomicBool,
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
        // Unbounded send: cannot block, cannot fail while the UI lives.
        let _ = self.events.send(event);
        wake(&self.waker);
    }

    fn fail(&self, message: String) {
        self.emit(UiEvent::BackendFailed(message));
    }
}

/// The worker-side handle: sends commands into the connection task.
pub struct Acp {
    cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    pub busy: Arc<AtomicBool>,
}

impl Acp {
    /// Spawns the agent and runs the client connection on `rt`.
    /// Returns once the handshake is through (initialize, the
    /// credential check, the first session) or after
    /// [`HANDSHAKE_TIMEOUT`]; a failure before the session came up is
    /// the `Err` the worker falls back from.
    #[allow(clippy::too_many_lines)]
    pub fn start(
        handle: &tokio::runtime::Handle,
        workspace: PathBuf,
        events: Sender<UiEvent>,
        waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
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
    ) -> Result<Acp> {
        start_body(handle, workspace, events, waker, transport, label)
    }

    /// Sends a prompt. The agent parks it behind a running turn; the
    /// UI already drew the bubble, the stream brackets the turn.
    pub fn submit(&self, prompt: String, images: Vec<rhema_core::message::Image>) {
        let _ = self.cmds.send(Cmd::Submit { prompt, images });
    }

    /// Cancels the running turn; prompts parked behind it are
    /// dropped, the agent's queue discipline.
    pub fn cancel(&self) {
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

    /// Re-emits the picker rows from the session's model select.
    pub fn catalog(&self) {
        let _ = self.cmds.send(Cmd::Catalog);
    }

    /// Ends the connection; the agent process is shut down with it.
    pub fn shutdown(&self) {
        let _ = self.cmds.send(Cmd::Shutdown);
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
) -> Result<Acp> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Cmd>();
    let busy = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    let shared = Arc::new(Shared {
        busy: AtomicBool::new(false),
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
    handle.spawn(async move {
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
                        on_update(&shared, notification.update);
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

    match ready_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
        Ok(Ok(())) => Ok(Acp { cmds: tx, busy }),
        Ok(Err(err)) => Err(err),
        Err(_) => Err(anyhow::anyhow!(
            "the ACP agent did not answer within {}s",
            HANDSHAKE_TIMEOUT.as_secs()
        )),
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
    {
        let mut core = shared.core();
        core.session_id = Some(id_string(&session.session_id));
        core.options = session.config_options;
        core.model = model_value(&core.options);
    }
    emit_backend(shared);
    emit_catalog_rows(shared);
    let _ = shared.cmds.send(Cmd::List);
    Ok(())
}

/// The session's whole life: one command at a time, answers awaited,
/// updates streamed in by the notification handler on other threads.
async fn run_loop(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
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
            Cmd::Shutdown => return Ok(()),
        }
    }
    Ok(())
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
        blocks.push(ContentBlock::Text(TextContent::new(prompt)));
    }
    for image in images {
        blocks.push(ContentBlock::Image(ImageContent::new(
            image.inline_data().unwrap_or_default().to_owned(),
            image.media_type.as_str(),
        )));
    }
    let cost = shared.core().cost;
    if let Err(err) = cx
        .send_request(PromptRequest::new(session_id, blocks))
        .block_task()
        .await
    {
        shared.emit(UiEvent::Notice(
            format!("the agent refused the prompt: {err}"),
            NoticeKind::Error,
        ));
        shared.emit(UiEvent::TurnDone {
            ok: false,
            error: Some(err.to_string()),
            cost,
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
            shared.core().replay = None;
            shared.emit(UiEvent::Notice(
                format!("resume failed: {err}"),
                NoticeKind::Error,
            ));
            return;
        }
    };
    let rows = shared.core().replay.take().unwrap_or_default();
    {
        let mut core = shared.core();
        core.session_id = Some(id.clone());
        core.options = response.config_options;
        core.model = model_value(&core.options);
    }
    let cost = shared.core().cost;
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
            {
                let mut core = shared.core();
                core.options = response.config_options;
                core.model = Some(value.clone());
            }
            // The picker's qualified spelling for an ACP row.
            shared.emit(UiEvent::ModelChanged(format!("/{value}")));
            emit_backend(shared);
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
    let mut request = ListSessionsRequest::new();
    request.cwd = Some(AbsolutePath::new(shared.workspace.clone()));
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
    let active = session(shared);
    let rows: Vec<SessionRow> = response
        .sessions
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
    let ungrouped = match &options.options {
        SessionConfigSelectOptions::Ungrouped(rows) => rows.clone(),
        _ => Vec::new(),
    };
    let rows: Vec<ModelRow> = ungrouped
        .into_iter()
        .map(|option| {
            let value = option.value.0.as_ref().to_owned();
            ModelRow {
                card: ModelCard {
                    id: value.clone(),
                    display_name: option.name,
                    description: option.description.unwrap_or_default(),
                    input_token_limit: None,
                    output_token_limit: None,
                    supports_vision: None,
                    supports_chat: true,
                    pricing: None,
                    family: None,
                    release_date: None,
                    reasoning_levels: Vec::new(),
                },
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
    shared.emit(UiEvent::BackendReady(crate::state::BackendInfo {
        kind: "acp".to_owned(),
        instance: Some(shared.label.clone()),
        model: core.model.as_deref().and_then(bare_model),
        // The agent advertises image prompts; a vision-less model
        // fails the turn, same as the embedded path.
        vision: Some(true),
    }));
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

fn bare_model(value: &str) -> Option<String> {
    Some(value.rsplit('/').next().unwrap_or(value).to_owned())
}

/// The thinking select's current level, for the UI's effort chip.
fn effort_of(shared: &Shared) -> ThinkingEffort {
    let core = shared.core();
    match select_of(&core.options, "thinking") {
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

/// One `session/update`, the wire's whole live surface, mapped onto
/// the embedded path's events. The desktop drew its own prompt bubble
/// at submit, so the agent's `UserMessage` echo is ignored; the
/// Running/Idle pair brackets the turn; a replay buffers into rows
/// instead of streaming.
fn on_update(shared: &Shared, update: SessionUpdate) {
    match update {
        SessionUpdate::UserMessageChunk(chunk) => replay_text(shared, true, text_of(&chunk)),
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
        SessionUpdate::StateUpdate(StateUpdate::Running(_)) => {
            shared.busy.store(true, Ordering::Relaxed);
            shared.emit(UiEvent::TurnStart);
        }
        SessionUpdate::StateUpdate(StateUpdate::Idle(idle)) => {
            shared.busy.store(false, Ordering::Relaxed);
            let ok = !matches!(idle.stop_reason, Some(StopReason::Error(_)));
            shared.emit(UiEvent::TurnDone {
                ok,
                error: None,
                cost: shared.core().cost,
            });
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
            let current = {
                let mut core = shared.core();
                core.options = update.config_options;
                core.model = model_value(&core.options);
                core.model.clone()
            };
            if let Some(current) = current {
                // The picker's qualified spelling for an ACP row.
                shared.emit(UiEvent::ModelChanged(format!("/{current}")));
            }
            emit_backend(shared);
        }
        SessionUpdate::Notice(notice) => {
            let error = matches!(
                notice.severity,
                agent_client_protocol::v2::schema::NoticeSeverity::Error
            );
            shared.emit(UiEvent::Notice(
                notice.title,
                if error {
                    NoticeKind::Error
                } else {
                    NoticeKind::Info
                },
            ));
        }
        // The replay's rows wait for the resume response, which
        // carries the selects the SessionLoaded needs.
        SessionUpdate::ReplayComplete(_) => {}
        // Plan rows, command lists, modes: nothing the desktop
        // renders yet.
        _ => {}
    }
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
            last.push('\n');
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
    let completed = matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed);
    let is_error = matches!(status, ToolCallStatus::Failed);

    if shared.core().replay.is_some() {
        replay_tool(shared, &id, name, status, content, raw_input, raw_output);
        return;
    }
    match status {
        ToolCallStatus::Pending => {
            let name = name
                .or(into_value(update.title.clone()))
                .unwrap_or_else(|| "tool".to_owned());
            shared.emit(UiEvent::ToolCallStart { id, name });
        }
        ToolCallStatus::InProgress => {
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
            if let Some(title) = into_value(update.title.clone()) {
                shared.emit(UiEvent::ToolCallName {
                    id: id.clone(),
                    name: title,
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
                    async move |_request: ListSessionsRequest, responder, _cx| {
                        let _ = responder.respond(ListSessionsResponse::new(vec![
                            SessionInfo::new(
                                SessionId::new("mock-1"),
                                AbsolutePath::new(std::path::PathBuf::from("/ws")),
                            )
                            .title("Mock session"),
                        ]));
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

        // One turn: the stream brackets the turn, the text lands.
        acp.submit("hi".to_owned(), Vec::new());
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
            UiEvent::Booted(_) => "Booted",
            UiEvent::Catalog(_) => "Catalog",
            UiEvent::ModelChanged(_) => "ModelChanged",
            UiEvent::CatalogFailed(_) => "CatalogFailed",
            UiEvent::Notice(_, _) => "Notice",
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
