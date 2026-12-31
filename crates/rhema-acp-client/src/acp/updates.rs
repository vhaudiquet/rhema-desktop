//! Maps `session/update` notifications and tool call updates onto desktop
//! events and transcript rows.

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::v2::schema::{
    NoticeSeverity, SessionId, SessionUpdate, StateUpdate, StopReason, ToolCallStatus,
    ToolCallUpdate,
};
use anyhow::Result;
use rhema_core::output::Usage;

use crate::state::{LiveActivity, ModelRow, NoticeKind, Row, UiEvent};

use super::connection::Cmd;
use super::parsing::{
    FieldPatch, agent_commands, air_content_text, air_tool_badge, effort_from_options,
    effort_options, exit_code, id_string, into_value, is_automatic_notice, model_card, model_parts,
    patch, select_of, select_options, text_of,
};
use super::replay::{replay_chunk, replay_tool, replay_user_message};
use super::state::{Shared, model_value, session};

/// Publishes non-empty snapshots on every poll so their ages redraw.
/// Empty snapshots emit only once, when they clear rows already shown.
pub(super) fn publish_activity(shared: &Shared, session: &str, activity: LiveActivity) {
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

/// The picker's rows, read from the session's model select: the value
/// is `instance/model`, the name the model's display name, the
/// description the facts line the TUI's picker shows.
pub(super) fn emit_catalog_rows(shared: &Shared, target: Option<&str>) {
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

/// The backend chip's facts, off the session's selects.
pub(super) fn emit_backend(shared: &Shared, session: &str) {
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

/// Routes a session's update to its own view. Unknown sessions and
/// sessions no longer open are stale and ignored; a resume's replay is
/// routed by the same id.
pub(super) fn on_session_update(shared: &Shared, id: &SessionId, update: SessionUpdate) {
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
pub(super) fn on_update(shared: &Shared, session: &str, update: SessionUpdate) {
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

            // AIR session-info payloads: agentFileChangeReport and
            // sessionFailure ride on `_meta.jetbrains.air`.
            if let MaybeUndefined::Value(meta) = &update.meta {
                let air = shared.core().air;
                if air.agent_file_change_report
                    && let Some(value) = super::air::air_meta(Some(meta), "agentFileChangeReport")
                    && let Some(report) = super::air::parse_file_change_report(value)
                    && !report.files.is_empty()
                {
                    shared.emit_session(
                        session,
                        UiEvent::Notice(
                            format!("changed: {}", report.files.join(", ")),
                            NoticeKind::Info,
                        ),
                    );
                }
                if air.session_failure
                    && let Some(value) = super::air::air_meta(Some(meta), "sessionFailure")
                    && let Some(failure) = super::air::parse_session_failure(value)
                {
                    let kind = if failure.severity == "error" {
                        NoticeKind::Error
                    } else {
                        NoticeKind::Info
                    };
                    shared.emit_session(session, UiEvent::Notice(failure.message, kind));
                }
            }

            // The activity stamp moved: the sidebar re-reads.
            shared.request_list();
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

pub(super) fn emit_tool_meta(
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

pub(super) fn meta_needs_followup(name: &FieldPatch<String>, title: &FieldPatch<String>) -> bool {
    matches!(name, FieldPatch::Clear)
        || matches!(title, FieldPatch::Clear)
        || matches!(title, FieldPatch::Value(title) if title.trim().is_empty())
}

pub(super) fn emit_tool_args(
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

pub(super) fn emit_tool_output(
    shared: &Shared,
    session: &str,
    id: &str,
    content: &FieldPatch<Vec<String>>,
) {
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

pub(super) fn emit_tool_exit(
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
pub(super) fn tool_update(shared: &Shared, session: &str, update: ToolCallUpdate) {
    let id = update.tool_call_id.0.as_ref().to_owned();
    let status = match &update.status {
        MaybeUndefined::Undefined => None,
        MaybeUndefined::Null => Some(ToolCallStatus::Pending),
        MaybeUndefined::Value(status) => Some(status.clone()),
    };

    // AIR tool-call metadata: commandTitle, subagent, skill, mcp.
    // These ride on the update's own `_meta.jetbrains.air` namespace.
    let air_diff_patch_active = shared.core().air.diff_patch;
    let (air_command_title, air_badge) = match &update.meta {
        MaybeUndefined::Value(meta) => {
            let command_title = super::air::air_meta(Some(meta), "commandTitle")
                .and_then(super::air::parse_command_title);
            let badge = air_tool_badge(Some(meta));
            (command_title, badge)
        }
        _ => (None, None),
    };

    let name = patch(update.name.clone());
    let mut title = patch(update.title.clone());
    // AIR commandTitle is a fallback when the standard title is absent
    // or blank: it carries the shell command's description.
    if let Some(command_title) = air_command_title {
        let needs_title = match &title {
            FieldPatch::Omitted => true,
            FieldPatch::Value(t) => t.trim().is_empty(),
            FieldPatch::Clear => true,
        };
        if needs_title {
            title = FieldPatch::Value(command_title);
        }
    }
    // AIR metadata badges (subagent, skill, mcp) are appended to the
    // title so they surface in the existing tool row rendering without
    // struct changes. Only applied when a title value is present or
    // being established; an explicit clear stays clear.
    if let Some(badge) = air_badge {
        title = match title {
            FieldPatch::Value(t) if !t.trim().is_empty() => {
                FieldPatch::Value(format!("{t} {badge}"))
            }
            FieldPatch::Omitted => FieldPatch::Value(badge),
            other => other,
        };
    }

    let content = patch(update.content.clone()).map(|blocks| {
        blocks
            .iter()
            .filter_map(|block| air_content_text(block, air_diff_patch_active))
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
