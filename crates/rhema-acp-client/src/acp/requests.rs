//! Request handlers the command loop drives: prompts, status and catalog
//! polls, MCP probes, and the session lifecycle.

use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::ErrorCode as AcpErrorCode;
use agent_client_protocol::v2::ConnectionTo;
use agent_client_protocol::v2::schema::{
    BlobResourceContents, ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent,
    ListSessionsRequest, ListSessionsResponse, NewSessionRequest, NewSessionResponse,
    PromptRequest, ResourceLink, ResumeSessionRequest, ResumeSessionResponse, SessionConfigId,
    SessionConfigOption, SessionConfigOptionValue, SessionConfigValueId, SessionInfo,
    SessionStatusRequest, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
    TextContent,
};
use anyhow::Result;
use rhema_core::request::ThinkingEffort;

use crate::state::{LiveActivity, ModelRow, NoticeKind, Row, SessionRow, UiEvent};

use super::connection::{RESUME_MISSING, STATUS_POLL_TIMEOUT};
use super::parsing::{
    activity_from_meta, agent_commands, bare_model, effort_from_options, id_string, model_card,
    rfc3339_to_ms, select_of, select_options,
};
use super::state::{
    ParkedPrompts, SessionCore, Shared, effort_of, images_allowed_for_session, model_bare,
    model_value, session,
};
use super::updates::{emit_backend, emit_catalog_rows, publish_activity};

/// The transcript chips for a prompt's files.
fn sent_files(files: &[crate::state::PromptFile]) -> Vec<crate::state::SentFile> {
    files
        .iter()
        .map(|file| crate::state::SentFile {
            name: file.name.clone(),
            mime: file.mime.clone(),
            size: file.size,
        })
        .collect()
}

/// Runs one prompt request off the command loop, so session changes,
/// cancellation, and other sessions' prompts are handled while a turn
/// streams. The outcome comes back through `done`.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_prompt(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Arc<Shared>,
    session: String,
    prompt: String,
    images: Vec<rhema_core::message::Image>,
    files: Vec<crate::state::PromptFile>,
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
        match prompt_blocks(&prompt, &images, &files) {
            Ok(blocks) => Ok(cx
                .send_request(PromptRequest::new(session.clone(), blocks))
                .block_task()),
            Err(error) => Err(error),
        }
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

/// The content blocks for one prompt. An image whose bytes cannot be read
/// fails the prompt instead of sending an empty image. A file with bytes
/// embeds as a `resource` blob, which agents turn into their native
/// document or text form; a file without bytes only links its path as a
/// `resource_link`, and an agent sharing the filesystem reads it.
fn prompt_blocks(
    prompt: &str,
    images: &[rhema_core::message::Image],
    files: &[crate::state::PromptFile],
) -> std::result::Result<Vec<ContentBlock>, String> {
    let mut blocks = Vec::new();
    if !prompt.is_empty() {
        blocks.push(ContentBlock::Text(TextContent::new(prompt.to_owned())));
    }
    for image in images {
        blocks.push(ContentBlock::Image(ImageContent::new(
            crate::state::image_base64(image)?,
            image.media_type.as_str(),
        )));
    }
    for file in files {
        match &file.b64 {
            Some(b64) => blocks.push(ContentBlock::Resource(EmbeddedResource::new(
                EmbeddedResourceResource::BlobResourceContents(
                    BlobResourceContents::new(
                        b64.clone(),
                        crate::files::file_uri(std::path::Path::new(&file.path)),
                    )
                    .mime_type(file.mime.clone()),
                ),
            ))),
            None => blocks.push(ContentBlock::ResourceLink(
                ResourceLink::new(
                    file.name.clone(),
                    crate::files::file_uri(std::path::Path::new(&file.path)),
                )
                .mime_type(file.mime.clone())
                .size(file.size),
            )),
        }
    }
    Ok(blocks)
}

/// Starts the next parked prompt for a non-steering session when both the
/// previous turn and its prompt response are finished. A failed prompt
/// releases the queue via its completion outcome.
pub(super) fn start_parked_prompt(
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
    let Some((prompt, images, files, prompt_id)) = next else {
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
        files,
        prompt_id,
        done,
    );
}

/// One completed poll. The command loop checks both identities before
/// publishing so a late answer cannot populate a newer session.
pub(super) struct StatusResult {
    pub(super) generation: u64,
    pub(super) session_id: String,
    pub(super) activity: LiveActivity,
    pub(super) supported: bool,
}

/// A status failure is not a transcript error: a poll can fail while the
/// turn connection stays healthy. Clear stale rows and try again next tick.
pub(super) async fn status_request(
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

pub(super) fn publish_status_result(shared: &Shared, result: StatusResult) {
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
pub(super) async fn catalog_request(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Arc<Shared>,
    target: Option<String>,
    request_id: u64,
) {
    let selected = session(shared);
    let draft = target.as_deref().is_none_or(str::is_empty) && selected.is_none();
    let session_id = match target
        .filter(|id| !id.is_empty())
        .or(selected)
        .or_else(|| shared.core().catalog_session())
    {
        Some(id) => id,
        // A rebuilt connection can open on a draft with no open session.
        // The vendor catalog method needs a live session id, so create the
        // draft's anchor session for this request instead of refusing.
        None => match catalog_anchor_session(cx, shared).await {
            Ok(id) => id,
            Err(message) => {
                shared.emit(UiEvent::CatalogFailed(message));
                return;
            }
        },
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

/// Creates a hidden session for a draft's catalog request. A connection
/// rebuilt while a draft is open has no session yet, and the agent's
/// catalog refresh requires one. The session stays unselected so the draft
/// keeps behaving as a draft until its first prompt.
async fn catalog_anchor_session(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
) -> std::result::Result<String, String> {
    if let Some(id) = shared.core().catalog_session() {
        return Ok(id);
    }
    let workspace = shared.workspace();
    let response: NewSessionResponse = cx
        .send_request(NewSessionRequest::new(workspace.clone()))
        .block_task()
        .await
        .map_err(|err| {
            format!("the model catalog needs a session and session/new failed: {err}")
        })?;
    let id = id_string(&response.session_id);
    let mut core = shared.core();
    if let Some(existing) = core.catalog_session() {
        return Ok(existing);
    }
    let entry = core.session_mut(&id);
    entry.workspace = Some(workspace);
    entry.options = response.config_options;
    entry.model = model_value(&entry.options);
    Ok(id)
}

/// Picker rows from one model select, marking `selected` when it matches.
pub(super) fn model_rows(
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
pub(super) async fn mcp_request(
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
pub(super) fn prompt_failed(
    shared: &Shared,
    session: &str,
    prompt: String,
    error: String,
    prompt_id: u64,
) {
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
pub(super) async fn draft_session(shared: &Shared, workspace: Option<PathBuf>) {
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
pub(super) async fn start_session_for_prompt(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
    prompt: &str,
    images: &[rhema_core::message::Image],
    files: &[crate::state::PromptFile],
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
    let sent = match crate::state::sent_images(images) {
        Ok(sent) => sent,
        Err(error) => {
            prompt_failed(shared, "", prompt.to_owned(), error, prompt_id);
            return None;
        }
    };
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
    let rows = vec![Row::User {
        text: prompt.to_owned(),
        images: sent,
        files: sent_files(files),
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
    shared.request_list();
    Some(id)
}

/// The response and replay rows from one completed resume.
pub(super) struct ResumedSession {
    pub(super) id: String,
    pub(super) rows: Vec<Row>,
    pub(super) cost: f64,
    pub(super) running: bool,
    pub(super) automatic: bool,
    pub(super) resume_text: Option<String>,
    /// The slash commands the response advertises for the session.
    pub(super) commands: Vec<crate::state::AgentCommand>,
}

/// Performs the resume request and installs its response in the shared core.
/// The caller decides whether a failure is a handshake error or a notice on
/// an already-running connection. Other open sessions are untouched.
pub(super) async fn resume_session_request(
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
pub(super) fn emit_resumed_session(
    shared: &Shared,
    resumed: ResumedSession,
    mcp_supported: Option<bool>,
) {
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
    shared.request_list();
}

/// Loads a saved session: the agent replays its history as updates
/// (buffered in [`Core::replay`]) before the response lands, and the
/// response carries the session's selects. Other sessions keep running.
pub(super) async fn resume_session(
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
pub(super) async fn switch_model(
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
pub(super) async fn fetch_sessions(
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
pub(super) async fn resume_workspace(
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
pub(super) async fn list_sessions(
    cx: &ConnectionTo<agent_client_protocol::Agent>,
    shared: &Shared,
) {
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

/// Switches the target session's thinking effort through its config
/// select; the response refreshes the effort chip.
pub(super) async fn switch_effort(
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

#[cfg(test)]
mod file_blocks_tests {
    use super::*;

    #[test]
    fn an_embedded_file_becomes_a_resource_blob() {
        let files = vec![crate::state::PromptFile {
            name: "report.pdf".to_owned(),
            path: "/home/u/report.pdf".to_owned(),
            mime: "application/pdf".to_owned(),
            size: 4,
            b64: Some("aGVsbG8=".to_owned()),
        }];
        let blocks = prompt_blocks("summarize", &[], &files).unwrap();
        assert_eq!(blocks.len(), 2, "the text and the file");
        let ContentBlock::Resource(resource) = &blocks[1] else {
            panic!("expected an embedded resource, got {:?}", blocks[1]);
        };
        let EmbeddedResourceResource::BlobResourceContents(blob) = &resource.resource else {
            panic!("expected blob contents");
        };
        assert_eq!(blob.blob, "aGVsbG8=");
        assert_eq!(
            blob.mime_type.as_ref().map(AsRef::as_ref),
            Some("application/pdf")
        );
        assert_eq!(blob.uri, "file:///home/u/report.pdf");
    }

    #[test]
    fn a_path_only_file_becomes_a_resource_link() {
        let files = vec![crate::state::PromptFile {
            name: "demo.mp4".to_owned(),
            path: "/home/u/demo.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            size: 4_000_000,
            b64: None,
        }];
        let blocks = prompt_blocks("", &[], &files).unwrap();
        assert_eq!(blocks.len(), 1);
        let ContentBlock::ResourceLink(link) = &blocks[0] else {
            panic!("expected a resource link");
        };
        assert_eq!(link.name, "demo.mp4");
        assert_eq!(link.uri, "file:///home/u/demo.mp4");
        assert_eq!(
            link.mime_type.as_ref().map(AsRef::as_ref),
            Some("video/mp4")
        );
        assert_eq!(link.size, Some(4_000_000));
    }

    #[test]
    fn file_blocks_follow_the_text_and_images() {
        let image =
            rhema_core::message::Image::new(rhema_core::message::ImageMediaType::Png, "aGVsbG8=");
        let files = vec![crate::state::PromptFile {
            name: "notes.txt".to_owned(),
            path: "/notes.txt".to_owned(),
            mime: "text/plain".to_owned(),
            size: 4,
            b64: Some("aGVsbG8=".to_owned()),
        }];
        let blocks = prompt_blocks("look", &[image], &files).unwrap();
        assert!(matches!(&blocks[0], ContentBlock::Text(_)));
        assert!(matches!(&blocks[1], ContentBlock::Image(_)));
        assert!(matches!(&blocks[2], ContentBlock::Resource(_)));
    }
}
