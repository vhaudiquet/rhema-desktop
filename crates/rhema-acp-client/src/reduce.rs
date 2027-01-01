//! Transcript reduction shared by desktop windows and headless brokers.

use crate::state;
use crate::state::{
    BackendSnapshot, BackendState, CatalogState, LivePhase, LiveTurn, McpUi, Notice, NoticeKind,
    Row, SessionView, ToolRow, TurnOutcome, UiEvent,
};

pub fn resume_live_turn(
    rows: &mut Vec<Row>,
    live: &mut Option<LiveTurn>,
    running: &mut bool,
    awaiting_turn: &mut bool,
    text: Option<String>,
) {
    if let Some(text) = text {
        if matches!(
            rows.last(),
            Some(Row::Assistant { text: last, .. }) if last == &text
        ) {
            rows.pop();
        }
        *live = Some(LiveTurn {
            text,
            started_ms: now_ms(),
            phase: LivePhase::Thinking,
            ..LiveTurn::default()
        });
    } else {
        *live = Some(LiveTurn {
            started_ms: now_ms(),
            phase: LivePhase::Thinking,
            ..LiveTurn::default()
        });
    }
    *running = true;
    *awaiting_turn = false;
}

fn begin_turn(s: &mut SessionView, automatic: bool) {
    // Running is a state snapshot as well as an edge. A repeated one
    // must not close the live row or reset its spinner.
    if s.running {
        return;
    }
    s.outcome = None;
    if !automatic {
        reveal_user_bubble(&mut s.rows, &mut s.awaiting_turn, &mut s.queued);
        s.awaiting_prompt_id = 0;
    }
    if s.live.is_some() {
        s.running = true;
        return;
    }
    s.live = Some(LiveTurn {
        started_ms: now_ms(),
        phase: LivePhase::Thinking,
        ..LiveTurn::default()
    });
    s.running = true;
}

/// Moves the bubble whose own Running generation arrived into the
/// permanent rows. Later prompts stay visible in the pending queue.
pub fn reveal_user_bubble(
    rows: &mut Vec<Row>,
    awaiting_turn: &mut bool,
    queued: &mut Vec<state::QueuedPrompt>,
) {
    if *awaiting_turn {
        // The first prompt's bubble was drawn at submit time.
        *awaiting_turn = false;
    } else if !queued.is_empty() {
        let next = queued.remove(0);
        rows.push(Row::User {
            text: next.prompt,
            images: next.sent,
            files: next.files,
        });
    }
}

/// Folds the interrupted generation before the accepted steering bubble.
/// The agent's repeated Running carries this marker only when the old
/// generation has stopped, so later chunks belong below the new bubble.
fn steer_turn(s: &mut SessionView) {
    if steer_transcript(
        &mut s.rows,
        &mut s.live,
        &mut s.awaiting_turn,
        &mut s.queued,
    ) {
        s.awaiting_prompt_id = 0;
        s.running = true;
    }
}

pub fn steer_transcript(
    rows: &mut Vec<Row>,
    live: &mut Option<LiveTurn>,
    awaiting_turn: &mut bool,
    queued: &mut Vec<state::QueuedPrompt>,
) -> bool {
    let first_pending = *awaiting_turn;
    let next = (!queued.is_empty()).then(|| queued.remove(0));
    // A cancel may have removed the bubble while the marker was in flight.
    if !first_pending && next.is_none() {
        return false;
    }
    if let Some(previous) = live.take() {
        fold_live_text(rows, previous);
    }
    *awaiting_turn = false;
    if let Some(next) = next {
        rows.push(Row::User {
            text: next.prompt,
            images: next.sent,
            files: next.files,
        });
    }
    *live = Some(LiveTurn {
        started_ms: now_ms(),
        phase: LivePhase::Thinking,
        ..LiveTurn::default()
    });
    true
}

fn finish_turn(s: &mut SessionView, ok: bool, error: Option<String>, cost: f64, automatic: bool) {
    s.running = false;
    s.cancel = None;
    if let Some(live) = s.live.take() {
        finish_live_text(s, live);
    }
    if !automatic {
        s.awaiting_turn = false;
        s.awaiting_prompt_id = 0;
    }
    s.cost = cost;
    s.outcome = Some(if let Some(err) = error {
        s.rows.push(Row::TurnError(err));
        TurnOutcome::Failed
    } else if ok {
        TurnOutcome::Done
    } else {
        TurnOutcome::Interrupted
    });
}

pub fn set_qualified_model(backend: &mut state::BackendInfo, qualified: &str) {
    let (instance, model) = crate::acp::model_parts(qualified);
    backend.instance = instance;
    backend.model = Some(model);
}

pub fn apply_backend_snapshot(s: &mut BackendState, snapshot: BackendSnapshot) {
    let BackendSnapshot {
        workspace,
        backend,
        default_model,
        catalog,
        mcp_snapshot,
        mcp_supported,
        mcp_error,
        notices,
        rows,
        live,
        activity,
        running,
        awaiting_turn,
        awaiting_prompt_id,
        queued,
        active_saved_ms,
        active_write_ms,
        thinking,
        cost,
        last_usage,
        context_window,
        checkpoint,
        sessions,
        providers,
        profiles,
        capabilities,
        profile_name,
        provider_allowances,
        restore_model: _,
        commands,
        active_session,
        open_sessions,
    } = snapshot;
    s.cfg.workspace = workspace.clone();
    s.default_model = default_model;
    s.provider_rows = providers;
    s.profiles = profiles;
    s.capabilities = capabilities;
    s.profile_name = profile_name;
    s.provider_allowances = provider_allowances;
    s.backend = backend.clone();
    s.catalog = catalog;
    s.mcp.snapshot = mcp_snapshot;
    s.mcp.supported = mcp_supported;
    s.mcp.loading = false;
    s.mcp.error = mcp_error;
    s.mcp.remove = None;
    s.notices = notices;
    s.active = SessionView {
        workspace,
        title: None,
        outcome: None,
        rows,
        live,
        activity,
        running,
        awaiting_turn,
        awaiting_prompt_id,
        queued,
        cancel: None,
        saved_ms: active_saved_ms,
        write_ms: active_write_ms,
        thinking,
        cost,
        last_usage,
        context_window,
        checkpoint,
        backend,
        commands,
    };
    s.sessions = sessions;
    s.open_sessions = open_sessions;
    s.active_session = active_session;
    s.multi_session = s.active_session.is_some() || !s.open_sessions.is_empty();
    s.loading_session = false;
    s.loading_session_target = None;
    s.environment_connecting = false;
    s.environment_connecting_target = None;
    if s.multi_session {
        s.sync_session_rows();
    }
}

/// Records the transcript side of an accepted prompt. The composer and the
/// broker share this so a snapshot contains the same bubbles as the window
/// that submitted the prompt.
pub fn record_submission(
    s: &mut BackendState,
    prompt: String,
    sent: Vec<state::SentImage>,
    files: Vec<state::SentFile>,
    defer: bool,
) {
    let id = state::next_prompt_id();
    record_submission_with_id(s, prompt, sent, files, defer, id);
}

pub fn record_submission_with_id(
    s: &mut BackendState,
    prompt: String,
    sent: Vec<state::SentImage>,
    files: Vec<state::SentFile>,
    defer: bool,
    id: u64,
) {
    let now = now_ms();
    s.active.saved_ms = now;
    s.active.write_ms = now;
    let active = &mut s.active;
    submit_transcript_with_id(
        &mut active.rows,
        &mut active.awaiting_turn,
        &mut active.awaiting_prompt_id,
        &mut active.queued,
        prompt,
        sent,
        files,
        defer,
        id,
    );
}

pub fn submit_transcript(
    rows: &mut Vec<Row>,
    awaiting_turn: &mut bool,
    queued: &mut Vec<state::QueuedPrompt>,
    prompt: String,
    sent: Vec<state::SentImage>,
    files: Vec<state::SentFile>,
    defer: bool,
) {
    let mut awaiting_id = 0;
    submit_transcript_with_id(
        rows,
        awaiting_turn,
        &mut awaiting_id,
        queued,
        prompt,
        sent,
        files,
        defer,
        0,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn submit_transcript_with_id(
    rows: &mut Vec<Row>,
    awaiting_turn: &mut bool,
    awaiting_prompt_id: &mut u64,
    queued: &mut Vec<state::QueuedPrompt>,
    prompt: String,
    sent: Vec<state::SentImage>,
    files: Vec<state::SentFile>,
    defer: bool,
    id: u64,
) {
    let next = state::QueuedPrompt {
        prompt,
        sent,
        files,
        id,
    };
    if defer {
        queued.push(next);
    } else {
        rows.push(Row::User {
            text: next.prompt,
            images: next.sent,
            files: next.files,
        });
        *awaiting_turn = true;
        *awaiting_prompt_id = id;
    }
}

pub fn apply_event(s: &mut BackendState, event: UiEvent) {
    apply_event_with_options(s, event, false);
}

pub fn apply_event_with_options(s: &mut BackendState, event: UiEvent, preserve_catalog: bool) {
    match event {
        UiEvent::ScopedBackendEvent(generation, event) => {
            if generation == s.backend_generation {
                apply_event_with_options(s, *event, preserve_catalog);
            }
        }
        UiEvent::SessionEvent { session, event } => {
            apply_scoped_event(s, &session, *event, preserve_catalog);
        }
        event => apply_active_event(s, event, preserve_catalog),
    }
}

/// Applies one event that belongs to `session`. A load makes that session
/// the shown one; every other event keeps reducing into its own stored
/// view when the window is showing a different session.
fn apply_scoped_event(s: &mut BackendState, session: &str, event: UiEvent, preserve_catalog: bool) {
    s.multi_session = true;
    if let UiEvent::SessionLoadedBackground {
        rows,
        checkpoint,
        cost,
        usage,
        model,
        thinking,
        workspace,
    } = event
    {
        let saved_ms = s
            .sessions
            .iter()
            .find(|row| row.path.to_string_lossy() == session)
            .map_or(0, |row| row.saved_ms);
        let workspace_default = s.cfg.workspace.clone();
        let default_thinking = s.active.thinking;
        let view = s
            .open_sessions
            .entry(session.to_owned())
            .or_insert_with(|| SessionView {
                workspace: workspace_default,
                thinking: default_thinking,
                saved_ms,
                ..SessionView::default()
            });
        apply_view_event(
            view,
            UiEvent::SessionLoaded {
                rows,
                checkpoint,
                cost,
                usage,
                model,
                thinking,
                workspace,
            },
        );
        s.sync_session_rows();
        return;
    }
    if matches!(&event, UiEvent::SessionLoaded { .. }) {
        let from_draft =
            s.active_session.is_none() && !s.loading_session && s.loading_session_target.is_none();
        let draft_awaiting = from_draft && s.active.awaiting_turn;
        let draft_awaiting_id = s.active.awaiting_prompt_id;
        let mut draft_queued = if from_draft {
            std::mem::take(&mut s.active.queued)
        } else {
            Vec::new()
        };
        ensure_active_session(s, session);
        apply_active_event(s, event, preserve_catalog);
        if from_draft {
            if draft_awaiting {
                s.active.awaiting_turn = true;
                s.active.awaiting_prompt_id = draft_awaiting_id;
            } else if let Some(first) = draft_queued.first() {
                // The load's rows can already contain the next queued
                // prompt when the first draft prompt failed before this
                // session was created: consume that queue entry so it is
                // not drawn twice.
                let loaded_prompt = s.active.rows.iter().find_map(|row| match row {
                    Row::User { text, .. } => Some(text.as_str()),
                    _ => None,
                });
                if loaded_prompt == Some(first.prompt.as_str()) {
                    draft_queued.remove(0);
                }
            }
            if !draft_queued.is_empty() {
                s.active.queued = draft_queued;
            }
        }
        s.loading_session = false;
        if s.loading_session_target.as_deref() == Some(session) {
            s.loading_session_target = None;
        }
        s.sync_session_rows();
        return;
    }
    if s.active_session.as_deref() == Some(session) {
        apply_active_event(s, event, preserve_catalog);
        return;
    }
    if !s.open_sessions.contains_key(session) {
        let saved_ms = s
            .sessions
            .iter()
            .find(|row| row.path.to_string_lossy() == session)
            .map_or(0, |row| row.saved_ms);
        let view = SessionView {
            workspace: s.cfg.workspace.clone(),
            thinking: s.active.thinking,
            saved_ms,
            ..SessionView::default()
        };
        s.open_sessions.insert(session.to_owned(), view);
    }
    if let Some(view) = s.open_sessions.get_mut(session) {
        apply_view_event(view, event);
    }
}

/// Makes `session` the shown session, moving the previously shown view
/// into the open map so its running turn keeps accumulating there.
fn ensure_active_session(s: &mut BackendState, session: &str) {
    s.multi_session = true;
    if s.active_session.as_deref() == Some(session) {
        return;
    }
    if let Some(old_id) = s.active_session.take() {
        let mut old = std::mem::take(&mut s.active);
        if old.workspace.as_os_str().is_empty() {
            old.workspace = s.cfg.workspace.clone();
        }
        s.open_sessions.insert(old_id, old);
    } else {
        s.active = SessionView::default();
    }
    let existing = s.open_sessions.remove(session);
    let mut saved_ms = existing.as_ref().map_or(0, |view| view.saved_ms);
    let write_ms = existing.as_ref().map_or(0, |view| view.write_ms);
    if saved_ms == 0 {
        saved_ms = s
            .sessions
            .iter()
            .find(|row| row.path.to_string_lossy() == session)
            .map_or(0, |row| row.saved_ms);
    }
    s.active_session = Some(session.to_owned());
    s.active = SessionView {
        saved_ms,
        write_ms,
        ..SessionView::default()
    };
}

/// Applies a session-local event to one stored view, with no global side
/// effects. Used both for the shown session and for hidden ones.
pub fn apply_view_event(v: &mut SessionView, event: UiEvent) {
    match event {
        UiEvent::ScopedBackendEvent(_, event) | UiEvent::SessionEvent { event, .. } => {
            apply_view_event(v, *event);
        }
        UiEvent::PromptSubmitted {
            prompt,
            sent,
            files,
            defer,
            id,
        } => {
            submit_transcript_with_id(
                &mut v.rows,
                &mut v.awaiting_turn,
                &mut v.awaiting_prompt_id,
                &mut v.queued,
                prompt,
                sent,
                files,
                defer,
                id,
            );
            let now = now_ms();
            v.saved_ms = now;
            v.write_ms = now;
        }
        UiEvent::PromptsCancelled => v.queued.clear(),
        UiEvent::TurnStart => begin_turn(v, false),
        UiEvent::Steered => {
            steer_turn(v);
            let now = now_ms();
            v.saved_ms = now;
            v.write_ms = now;
        }
        UiEvent::AutomaticTurnStart => begin_turn(v, true),
        UiEvent::ResumedTurn { automatic: _, text } => {
            v.outcome = None;
            resume_live_turn(
                &mut v.rows,
                &mut v.live,
                &mut v.running,
                &mut v.awaiting_turn,
                text,
            );
            v.awaiting_prompt_id = 0;
        }
        UiEvent::PromptFailed { prompt, error, id } => {
            // A refusal for the awaited first prompt must not pop a later
            // queued prompt that happens to carry the same text. Matching by
            // submission id also distinguishes identical in-flight prompts.
            let matches_awaiting = v.awaiting_turn
                && if id != 0 {
                    v.awaiting_prompt_id == id
                } else {
                    matches!(v.rows.last(), Some(Row::User { text, .. }) if text == &prompt)
                };
            let mut matched = false;
            if matches_awaiting {
                v.awaiting_turn = false;
                v.awaiting_prompt_id = 0;
                matched = true;
                if matches!(v.rows.last(), Some(Row::User { text, .. }) if text == &prompt) {
                    v.rows.pop();
                }
            } else if let Some(index) = if id != 0 {
                v.queued.iter().position(|queued| queued.id == id)
            } else {
                v.queued.iter().position(|queued| queued.prompt == prompt)
            } {
                v.queued.remove(index);
                matched = true;
            }
            if matched {
                v.rows.push(Row::TurnError(error));
                v.outcome = Some(TurnOutcome::Failed);
            }
        }
        UiEvent::StepStart { iteration: _ } => {
            if let Some(live) = v.live.as_mut() {
                live.phase = LivePhase::Thinking;
            }
        }
        UiEvent::ThinkingDelta(text) => {
            if let Some(live) = v.live.as_mut() {
                live.thinking_raw.push_str(&text);
                let tail = live
                    .thinking_raw
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("")
                    .chars()
                    .rev()
                    .take(140)
                    .collect::<String>();
                live.thinking_tail = tail.chars().rev().collect();
            }
        }
        UiEvent::TextDelta(text) => push_text_delta(&mut v.rows, &mut v.live, text),
        UiEvent::ToolCallStart { id, name, title } => {
            // A late announce can repeat a pending call. Upsert by id.
            let known = v
                .rows
                .iter()
                .any(|row| matches!(row, Row::Tool(tool) if tool.id == id));
            if !known {
                if let Some(mut live) = v.live.take() {
                    finish_live_text(v, std::mem::take(&mut live));
                    v.live = Some(live);
                }
                v.rows.push(Row::Tool(ToolRow {
                    id: id.clone(),
                    name: if name.trim().is_empty() {
                        "tool".to_owned()
                    } else {
                        name.clone()
                    },
                    title: title.clone().filter(|title| !title.trim().is_empty()),
                    args: String::new(),
                    output: String::new(),
                    exit: None,
                    error: false,
                    running: true,
                }));
            } else if let Some(tool) = state::tool_row_mut(&mut v.rows, &id) {
                // The permission subject carries no name. Keep the name
                // the call's own pending update supplied.
                if name != "tool" && !name.trim().is_empty() {
                    tool.name = name;
                }
                if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                    tool.title = Some(title);
                }
                tool.running = true;
            }
            if let Some(live) = v.live.as_mut() {
                live.phase = LivePhase::Running;
            }
        }
        UiEvent::ToolCallName { id, name, title } => {
            if let Some(tool) = state::tool_row_mut(&mut v.rows, &id) {
                if !name.trim().is_empty() {
                    tool.name = name;
                }
                match title {
                    Some(title) if title.trim().is_empty() => tool.title = None,
                    Some(title) => tool.title = Some(title),
                    None => {}
                }
            } else {
                // A first-seen update may start after the pending call
                // (in-progress or completed). Upsert its row here so its
                // title and result have somewhere to land.
                v.rows.push(Row::Tool(ToolRow {
                    id,
                    name: if name.trim().is_empty() {
                        "tool".to_owned()
                    } else {
                        name
                    },
                    title: title.filter(|title| !title.trim().is_empty()),
                    args: String::new(),
                    output: String::new(),
                    exit: None,
                    error: false,
                    running: true,
                }));
            }
        }
        UiEvent::ToolCallArgsDelta { id, delta, replace } => {
            if let Some(tool) = state::tool_row_mut(&mut v.rows, &id) {
                if replace {
                    tool.args = delta;
                } else {
                    tool.args.push_str(&delta);
                }
            } else {
                v.rows.push(Row::Tool(ToolRow {
                    id,
                    name: "tool".to_owned(),
                    title: None,
                    args: delta,
                    output: String::new(),
                    exit: None,
                    error: false,
                    running: true,
                }));
            }
        }
        UiEvent::ToolOutputDelta { id, chunk, replace } => {
            if let Some(tool) = state::tool_row_mut(&mut v.rows, &id) {
                if replace {
                    tool.output = chunk;
                } else {
                    tool.output.push_str(&chunk);
                }
                // The running tail stays bounded.
                if tool.output.lines().count() > 60 {
                    let keep: Vec<&str> = tool
                        .output
                        .lines()
                        .skip(tool.output.lines().count() - 60)
                        .collect();
                    tool.output = keep.join("\n");
                }
            } else {
                v.rows.push(Row::Tool(ToolRow {
                    id,
                    name: "tool".to_owned(),
                    title: None,
                    args: String::new(),
                    output: chunk,
                    exit: None,
                    error: false,
                    running: true,
                }));
            }
        }
        UiEvent::ToolStatusNote { id: _, note: _ } => {}
        UiEvent::ToolExit { id, code } => {
            if let Some(tool) = state::tool_row_mut(&mut v.rows, &id) {
                tool.exit = code;
            } else {
                v.rows.push(Row::Tool(ToolRow {
                    id,
                    name: "tool".to_owned(),
                    title: None,
                    args: String::new(),
                    output: String::new(),
                    exit: code,
                    error: false,
                    running: true,
                }));
            }
        }
        UiEvent::ToolResult {
            id,
            content,
            content_present,
            is_error,
            code,
            exit_present,
        } => {
            if let Some(tool) = state::tool_row_mut(&mut v.rows, &id) {
                if content_present {
                    tool.output = content;
                }
                tool.error = is_error;
                if exit_present {
                    tool.exit = code;
                }
                tool.running = false;
            } else {
                // A tool that completed before its pending update was
                // delivered still deserves its row.
                v.rows.push(Row::Tool(ToolRow {
                    id,
                    name: "tool".to_owned(),
                    title: None,
                    args: String::new(),
                    output: if content_present {
                        content
                    } else {
                        String::new()
                    },
                    exit: if exit_present { code } else { None },
                    error: is_error,
                    running: false,
                }));
            }
        }
        UiEvent::Usage(usage) => {
            v.last_usage = Some(usage);
        }
        UiEvent::RetryWait {
            error,
            delay_ms,
            attempt,
            total,
        } => {
            if let Some(live) = v.live.as_mut() {
                live.phase = LivePhase::Retrying {
                    error,
                    attempt,
                    total,
                    deadline_ms: now_ms() + delay_ms,
                };
            }
        }
        UiEvent::StepEnd { usage } => {
            v.last_usage = Some(usage);
            if let Some(mut live) = v.live.take() {
                finish_live_text(v, std::mem::take(&mut live));
                live.phase = LivePhase::Thinking;
                v.live = Some(live);
            }
        }
        UiEvent::TurnDone { ok, error, cost } => {
            finish_turn(v, ok, error, cost, false);
            let now = now_ms();
            v.saved_ms = now;
            v.write_ms = now;
        }
        UiEvent::AutomaticTurnDone { ok, error, cost } => {
            finish_turn(v, ok, error, cost, true);
            let now = now_ms();
            v.saved_ms = now;
            v.write_ms = now;
        }
        UiEvent::AgentCommands(commands) => {
            v.commands = commands;
        }
        UiEvent::ModelChanged(qualified) => {
            let qualified = qualified.strip_prefix('/').unwrap_or(&qualified).to_owned();
            if let Some(backend) = v.backend.as_mut() {
                set_qualified_model(backend, &qualified);
            }
        }
        UiEvent::ThinkingChanged(thinking) => {
            v.thinking = thinking;
        }
        UiEvent::BackendReady(info) => {
            v.backend = Some(info);
        }
        UiEvent::LiveActivity(activity) => {
            v.activity = activity;
        }
        UiEvent::Automatic(text) => {
            if let Some(live) = v.live.as_mut() {
                let pending = std::mem::take(&mut live.text);
                if !pending.trim().is_empty() {
                    v.rows.push(Row::Assistant {
                        text: pending,
                        streaming: false,
                    });
                }
            }
            v.rows.push(Row::Automatic(text));
        }
        UiEvent::Notice(text, kind) => {
            v.rows.push(Row::Meta(match kind {
                NoticeKind::Error => format!("error · {text}"),
                NoticeKind::Info => text,
            }));
        }
        UiEvent::SessionLoaded {
            rows,
            checkpoint,
            cost,
            usage,
            model,
            thinking,
            workspace,
        } => {
            if let Some(workspace) = workspace {
                v.workspace = workspace;
            }
            v.rows = rows;
            v.activity = state::LiveActivity::default();
            v.live = None;
            v.outcome = None;
            v.running = false;
            v.awaiting_turn = false;
            v.awaiting_prompt_id = 0;
            v.queued.clear();
            v.cancel = None;
            v.cost = cost;
            v.last_usage = usage;
            v.checkpoint = checkpoint;
            v.thinking = thinking;
            if v.saved_ms == 0 {
                v.saved_ms = now_ms();
            }
            if let Some(model) = model
                && let Some(backend) = v.backend.as_mut()
            {
                backend.model = Some(model);
            }
        }
        UiEvent::BackendFailed(err) => {
            v.running = false;
            v.awaiting_turn = false;
            v.awaiting_prompt_id = 0;
            v.queued.clear();
            v.cancel = None;
            if let Some(live) = v.live.take() {
                finish_live_text(v, live);
            }
            v.rows.push(Row::Meta(format!("error · {err}")));
            v.activity = state::LiveActivity::default();
        }
        _ => {}
    }
}

/// Applies one event to the shown session and any window-wide state.
fn apply_active_event(s: &mut BackendState, event: UiEvent, preserve_catalog: bool) {
    match event {
        UiEvent::Booted(cfg) => {
            let cfg = *cfg;
            let default_model = cfg.default_model();
            let profile_changed = s.backend.is_none() || s.cfg.profile_name != cfg.profile_name;
            if profile_changed {
                s.active.thinking = cfg.profile().thinking_effort();
                s.provider_allowances.clear();
            }
            s.workspace_home = Some(cfg.home.home.clone());
            s.profiles = Some(cfg.profile_rows());
            s.profile_name = None;
            s.default_model = default_model;
            s.cfg = cfg;
            s.capabilities = Some(crate::capabilities::Snapshot::from_cfg(&s.cfg));
        }
        UiEvent::Catalog(rows) => {
            s.catalog = CatalogState::Ready(rows);
        }
        UiEvent::CatalogFailed(err) => {
            s.catalog = CatalogState::Failed(err);
        }
        UiEvent::ProviderAllowances(allowances) => {
            s.provider_allowances = allowances;
        }
        UiEvent::McpSupport(supported) => {
            s.mcp.supported = Some(supported);
            if !supported {
                s.mcp.loading = false;
                s.mcp.error = None;
            }
        }
        UiEvent::Mcp { snapshot, action } => {
            s.mcp.supported = Some(true);
            s.mcp.snapshot = Some(snapshot);
            s.mcp.loading = false;
            s.mcp.error = None;
            if action == crate::mcp::Action::Remove {
                s.mcp.remove = None;
            }
        }
        UiEvent::McpFailed { error, action } => {
            s.mcp.loading = false;
            if action != crate::mcp::Action::Put {
                s.mcp.error = Some(error.clone());
            }
            s.notices.push(Notice {
                text: error,
                kind: NoticeKind::Error,
            });
        }
        UiEvent::ModelChanged(qualified) => {
            let qualified = qualified.strip_prefix('/').unwrap_or(&qualified).to_owned();
            if let Some(backend) = s.active.backend.as_mut() {
                set_qualified_model(backend, &qualified);
            }
            if let Some(backend) = s.backend.as_mut() {
                set_qualified_model(backend, &qualified);
            }
            if let CatalogState::Ready(rows) = &mut s.catalog {
                for row in rows {
                    row.selected = row.qualified() == qualified;
                }
            }
        }
        UiEvent::Notice(text, kind) => {
            // A failed manual resume reports through Notice; it must not
            // leave the sidebar spinner latched.
            if s.loading_session {
                s.loading_session = false;
                s.loading_session_target = None;
            }
            s.notices.push(Notice {
                text: text.clone(),
                kind: kind.clone(),
            });
            s.active.rows.push(Row::Meta(match kind {
                NoticeKind::Error => format!("error · {text}"),
                NoticeKind::Info => text,
            }));
            s.notices.truncate(8);
        }
        UiEvent::ImageData { .. } => {}
        UiEvent::EnvironmentsChanged(environments) => {
            s.prefs.environments = environments;
            crate::config::retain_model_scopes(&mut s.prefs);
        }
        UiEvent::EnvironmentConnecting(connecting) => {
            s.environment_connecting = connecting;
            if !connecting {
                s.environment_connecting_target = None;
            }
        }
        UiEvent::EnvironmentChanged {
            active,
            workspace,
            workspace_home,
        } => {
            let local = active.is_none();
            s.workspace_home = workspace_home.or_else(|| local.then(|| s.cfg.home.home.clone()));
            s.prefs.active_environment = active;
            s.cfg.workspace = workspace.clone();
            s.provider_rows = None;
            s.profiles = None;
            s.capabilities = local.then(|| crate::capabilities::Snapshot::from_cfg(&s.cfg));
            s.default_model = local.then(|| s.cfg.default_model()).flatten();
            s.profile_name = None;
            s.provider_allowances.clear();
            // The old connection's transcript must not remain visible under
            // the new workspace while its replacement is being resolved.
            s.backend = None;
            s.active = SessionView {
                workspace,
                thinking: s.cfg.profile().thinking_effort(),
                ..SessionView::default()
            };
            s.open_sessions.clear();
            s.active_session = None;
            s.multi_session = false;
            s.sessions.clear();
            s.loading_session = false;
            s.loading_session_target = None;
            s.notices.clear();
            s.mcp = McpUi::default();
            s.catalog = CatalogState::Idle;
        }
        UiEvent::SessionDraft { workspace } => {
            if s.active_session.is_none() {
                // Already showing a draft: keep any locally queued prompt
                // while the backend confirms the same draft.
                s.cfg.workspace = workspace.clone();
                s.active.workspace = workspace;
                s.loading_session = false;
                s.loading_session_target = None;
                if s.multi_session {
                    s.sync_session_rows();
                }
                return;
            }
            let thinking = s.active.thinking;
            let backend = s.backend.clone().or_else(|| s.active.backend.clone());
            if let Some(old_id) = s.active_session.take() {
                let mut old = std::mem::take(&mut s.active);
                if old.workspace.as_os_str().is_empty() {
                    old.workspace = s.cfg.workspace.clone();
                }
                let has_content =
                    old.write_ms > 0 || old.rows.iter().any(|row| matches!(row, Row::User { .. }));
                if has_content || old.running || old.live.is_some() || !old.queued.is_empty() {
                    s.open_sessions.insert(old_id, old);
                }
            }
            s.cfg.workspace = workspace.clone();
            s.active = SessionView {
                workspace,
                thinking,
                backend,
                ..SessionView::default()
            };
            s.loading_session = false;
            s.loading_session_target = None;
            if s.multi_session {
                s.sync_session_rows();
            }
        }
        UiEvent::EnvironmentFailed { target, error } => {
            s.environment_connecting = false;
            s.environment_connecting_target = None;
            let label = target.unwrap_or_else(|| "this machine".to_owned());
            s.notices.push(Notice {
                text: format!("cannot attach to {label}: {error}"),
                kind: NoticeKind::Error,
            });
        }
        UiEvent::BackendSnapshot(snapshot) => apply_backend_snapshot(s, *snapshot),
        UiEvent::BackendReady(info) => {
            // A changed provider invalidates the catalog; a rebuild of
            // the same one keeps it.
            let changed = match &s.backend {
                Some(current) => current.kind != info.kind || current.instance != info.instance,
                None => true,
            };
            s.active.backend = Some(info.clone());
            s.backend = Some(info);
            // A catalog the user is looking at keeps its rows; the
            // next open or refresh re-fetches against the new instance.
            let watching = preserve_catalog;
            if changed && !watching {
                s.catalog = CatalogState::Idle;
            }
        }
        UiEvent::BackendFailed(err) => {
            s.backend = None;
            if let Some(live) = s.active.live.take() {
                finish_live_text(&mut s.active, live);
            }
            s.active.running = false;
            s.active.awaiting_turn = false;
            s.active.queued.clear();
            s.active.cancel = None;
            s.notices.push(Notice {
                text: err.clone(),
                kind: NoticeKind::Error,
            });
            s.active.rows.push(Row::Meta(format!("error · {err}")));
            s.active.activity = state::LiveActivity::default();
            s.open_sessions.clear();
            s.active_session = None;
            s.multi_session = false;
            s.loading_session = false;
            s.loading_session_target = None;
        }
        UiEvent::SessionLoadedBackground { .. } => {}
        UiEvent::SessionLoaded {
            rows,
            checkpoint,
            cost,
            usage,
            model,
            thinking,
            workspace,
        } => {
            if let Some(workspace) = workspace.clone() {
                s.cfg.workspace = workspace.clone();
                s.active.workspace = workspace;
            }
            let model_for_backend = model.clone();
            apply_view_event(
                &mut s.active,
                UiEvent::SessionLoaded {
                    rows,
                    checkpoint,
                    cost,
                    usage,
                    model,
                    thinking,
                    workspace,
                },
            );
            if let Some(model) = model_for_backend
                && let Some(backend) = s.backend.as_mut()
            {
                backend.model = Some(model);
            }
            s.loading_session = false;
            if s.multi_session {
                s.sync_session_rows();
            } else {
                stamp_active_workspace(s);
            }
        }
        UiEvent::SessionTitleChanged { session, title } => {
            let title = title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Saved session".to_owned());
            for row in &mut s.sessions {
                if row.path.to_string_lossy() == session {
                    row.title = title.clone();
                }
            }
            if s.active_session.as_deref() == Some(session.as_str()) {
                s.active.title = Some(title.clone());
            }
            if let Some(view) = s.open_sessions.get_mut(&session) {
                view.title = Some(title);
            }
            if s.multi_session {
                s.sync_session_rows();
            }
        }
        UiEvent::Sessions(mut rows) => {
            let current = s.cfg.workspace.clone();
            let previous: std::collections::HashMap<String, u64> = s
                .sessions
                .iter()
                .map(|row| (row.path.to_string_lossy().into_owned(), row.saved_ms))
                .collect();
            for row in &mut rows {
                if row.active && row.workspace.is_none() {
                    row.workspace = Some(current.clone());
                }
                let key = row.path.to_string_lossy().into_owned();
                let view = if s.active_session.as_deref() == Some(key.as_str()) {
                    Some(&s.active)
                } else {
                    s.open_sessions.get(&key)
                };
                if let Some(view) = view {
                    if view.write_ms > 0 {
                        row.saved_ms = row.saved_ms.max(view.write_ms);
                    } else if let Some(saved_ms) = previous.get(&key) {
                        row.saved_ms = *saved_ms;
                    }
                }
            }
            s.sessions = rows;
            if s.multi_session {
                s.sync_session_rows();
            }
        }
        UiEvent::BackendGeneration(generation) => {
            s.backend_generation = generation;
        }
        UiEvent::SessionEvent { session, event } => {
            apply_scoped_event(s, &session, *event, preserve_catalog);
        }
        UiEvent::ScopedBackendEvent(generation, event) => {
            if generation == s.backend_generation {
                apply_event_with_options(s, *event, preserve_catalog);
            }
        }
        UiEvent::PromptSubmitted {
            prompt,
            sent,
            files,
            defer,
            id,
        } => {
            apply_view_event(
                &mut s.active,
                UiEvent::PromptSubmitted {
                    prompt,
                    sent,
                    files,
                    defer,
                    id,
                },
            );
        }
        UiEvent::PromptsCancelled => s.active.queued.clear(),
        UiEvent::TurnStart => begin_turn(&mut s.active, false),
        UiEvent::Steered => apply_view_event(&mut s.active, UiEvent::Steered),
        UiEvent::AutomaticTurnStart => begin_turn(&mut s.active, true),
        UiEvent::ResumedTurn { automatic: _, text } => {
            resume_live_turn(
                &mut s.active.rows,
                &mut s.active.live,
                &mut s.active.running,
                &mut s.active.awaiting_turn,
                text,
            );
        }
        UiEvent::ThinkingChanged(thinking) => {
            s.active.thinking = thinking;
        }
        UiEvent::AgentCommands(commands) => {
            s.active.commands = commands;
        }
        UiEvent::LiveActivity(activity) => {
            s.active.activity = activity;
        }
        UiEvent::Automatic(text) => {
            apply_view_event(&mut s.active, UiEvent::Automatic(text));
        }
        UiEvent::PromptFailed { prompt, error, id } => {
            apply_view_event(&mut s.active, UiEvent::PromptFailed { prompt, error, id });
        }
        UiEvent::StepStart { iteration } => {
            apply_view_event(&mut s.active, UiEvent::StepStart { iteration });
        }
        UiEvent::ThinkingDelta(text) => {
            apply_view_event(&mut s.active, UiEvent::ThinkingDelta(text));
        }
        UiEvent::TextDelta(text) => {
            apply_view_event(&mut s.active, UiEvent::TextDelta(text));
        }
        UiEvent::ToolCallStart { id, name, title } => {
            apply_view_event(&mut s.active, UiEvent::ToolCallStart { id, name, title });
        }
        UiEvent::ToolCallName { id, name, title } => {
            apply_view_event(&mut s.active, UiEvent::ToolCallName { id, name, title });
        }
        UiEvent::ToolCallArgsDelta { id, delta, replace } => {
            apply_view_event(
                &mut s.active,
                UiEvent::ToolCallArgsDelta { id, delta, replace },
            );
        }
        UiEvent::ToolOutputDelta { id, chunk, replace } => {
            apply_view_event(
                &mut s.active,
                UiEvent::ToolOutputDelta { id, chunk, replace },
            );
        }
        UiEvent::ToolStatusNote { id, note } => {
            apply_view_event(&mut s.active, UiEvent::ToolStatusNote { id, note });
        }
        UiEvent::ToolExit { id, code } => {
            apply_view_event(&mut s.active, UiEvent::ToolExit { id, code });
        }
        UiEvent::ToolResult {
            id,
            content,
            content_present,
            is_error,
            code,
            exit_present,
        } => {
            apply_view_event(
                &mut s.active,
                UiEvent::ToolResult {
                    id,
                    content,
                    content_present,
                    is_error,
                    code,
                    exit_present,
                },
            );
        }
        UiEvent::Usage(usage) => {
            apply_view_event(&mut s.active, UiEvent::Usage(usage));
        }
        UiEvent::RetryWait {
            error,
            delay_ms,
            attempt,
            total,
        } => {
            apply_view_event(
                &mut s.active,
                UiEvent::RetryWait {
                    error,
                    delay_ms,
                    attempt,
                    total,
                },
            );
        }
        UiEvent::StepEnd { usage } => {
            apply_view_event(&mut s.active, UiEvent::StepEnd { usage });
        }
        UiEvent::TurnDone { ok, error, cost } => {
            apply_view_event(&mut s.active, UiEvent::TurnDone { ok, error, cost });
        }
        UiEvent::AutomaticTurnDone { ok, error, cost } => {
            apply_view_event(
                &mut s.active,
                UiEvent::AutomaticTurnDone { ok, error, cost },
            );
        }
    }
    // The shown session has been visited, so its sidebar status stays clear.
    s.active.outcome = None;
}

/// An older broker omits a session row's workspace. The active row
/// still belongs to the workspace the loaded session reported.
fn stamp_active_workspace(s: &mut BackendState) {
    let current = s.cfg.workspace.clone();
    for row in &mut s.sessions {
        if row.active && row.workspace.is_none() {
            row.workspace = Some(current.clone());
        }
    }
}

/// Appends a text chunk to the live turn, or to a standalone assistant
/// row when the agent answers outside a Running/Idle pair (a slash
/// command, for example). Adjacent chunks must never disappear or
/// each become a separate row.
pub fn push_text_delta(rows: &mut Vec<Row>, live: &mut Option<LiveTurn>, text: String) {
    if let Some(live) = live.as_mut() {
        live.text.push_str(&text);
    } else if let Some(Row::Assistant {
        text: previous,
        streaming: false,
    }) = rows.last_mut()
    {
        previous.push_str(&text);
    } else {
        rows.push(Row::Assistant {
            text,
            streaming: false,
        });
    }
}

/// Folds the live turn's streamed text into a settled assistant row.
fn finish_live_text(s: &mut SessionView, live: LiveTurn) {
    fold_live_text(&mut s.rows, live);
}

pub fn fold_live_text(rows: &mut Vec<Row>, live: LiveTurn) {
    if !live.text.trim().is_empty() {
        rows.push(Row::Assistant {
            text: live.text,
            streaming: false,
        });
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(root: &std::path::Path) -> BackendState {
        let home = rhema_config::Home::under_home(root);
        let cfg = crate::config::Cfg {
            home,
            doc: Default::default(),
            profile_name: String::new(),
            workspace: root.join("old-workspace"),
        };
        BackendState::new(cfg, Default::default())
    }

    #[test]
    fn advertised_commands_land_on_the_session_they_belong_to() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let row = crate::state::AgentCommand {
            name: "model".to_owned(),
            description: "Switch the model".to_owned(),
            input: None,
        };
        // A scoped event reaches the open session it names, shown or not.
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "s1".to_owned(),
                event: Box::new(UiEvent::AgentCommands(vec![row.clone()])),
            },
        );
        assert_eq!(state.open_sessions["s1"].commands, vec![row.clone()]);
        // The active session's arm replaces its list wholesale.
        apply_event(&mut state, UiEvent::AgentCommands(vec![row.clone()]));
        assert_eq!(state.active.commands, vec![row]);
    }

    #[test]
    fn the_snapshot_carries_the_active_session_s_commands() {
        fn make_snapshot_state(root: &std::path::Path) -> BackendState {
            let home = rhema_config::Home::under_home(root);
            let cfg = crate::config::Cfg {
                home,
                doc: Default::default(),
                profile_name: String::new(),
                workspace: root.join("old-workspace"),
            };
            BackendState::new(cfg, Default::default())
        }

        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        state.active.commands.push(crate::state::AgentCommand {
            name: "thinking".to_owned(),
            description: "Switch the reasoning effort".to_owned(),
            input: None,
        });
        let snapshot = crate::state::BackendSnapshot::from_state(&state);
        assert_eq!(snapshot.commands.len(), 1);
        assert_eq!(snapshot.commands[0].name, "thinking");

        let mut fresh = make_snapshot_state(dir.path());
        assert!(fresh.active.commands.is_empty());
        apply_backend_snapshot(&mut fresh, snapshot);
        assert_eq!(fresh.active.commands.len(), 1);
    }

    #[test]
    fn an_environment_change_uses_the_attachment_home() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let local_home = state.cfg.home.home.clone();

        apply_event(
            &mut state,
            UiEvent::EnvironmentChanged {
                active: Some("remote".into()),
                workspace: dir.path().join("remote-workspace"),
                workspace_home: Some(dir.path().join("remote-home")),
            },
        );
        assert_eq!(state.workspace_home, Some(dir.path().join("remote-home")));

        apply_event(
            &mut state,
            UiEvent::EnvironmentChanged {
                active: None,
                workspace: dir.path().join("local-workspace"),
                workspace_home: Some(local_home.clone()),
            },
        );
        assert_eq!(state.workspace_home, Some(local_home));
    }

    #[test]
    fn a_late_acp_title_does_not_replace_the_tool_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        apply_event(
            &mut state,
            UiEvent::ToolCallStart {
                id: "call".into(),
                name: "bash".into(),
                title: None,
            },
        );
        apply_event(
            &mut state,
            UiEvent::ToolCallName {
                id: "call".into(),
                name: String::new(),
                title: Some("Ran a command 'cargo test'".into()),
            },
        );

        let Some(Row::Tool(tool)) = state.rows.first() else {
            panic!("expected a tool row");
        };
        assert_eq!(tool.name, "bash");
        assert_eq!(tool.title.as_deref(), Some("Ran a command 'cargo test'"));
    }

    #[test]
    fn a_loaded_session_moves_the_workspace_without_clearing_it_on_legacy_events() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let loaded = dir.path().join("loaded-workspace");
        apply_event(
            &mut state,
            UiEvent::SessionLoaded {
                rows: Vec::new(),
                checkpoint: None,
                cost: 0.0,
                usage: None,
                model: None,
                thinking: rhema_core::request::ThinkingEffort::Medium,
                workspace: Some(loaded.clone()),
            },
        );
        assert_eq!(state.cfg.workspace, loaded);

        apply_event(
            &mut state,
            UiEvent::SessionLoaded {
                rows: Vec::new(),
                checkpoint: None,
                cost: 0.0,
                usage: None,
                model: None,
                thinking: rhema_core::request::ThinkingEffort::Medium,
                workspace: None,
            },
        );
        assert_eq!(state.cfg.workspace, loaded);
    }

    #[test]
    fn booted_updates_the_default_without_reset_the_open_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        state.backend = Some(state::BackendInfo {
            kind: "acp".into(),
            instance: Some("one".into()),
            model: Some("old".into()),
            vision: None,
            reasoning_levels: Vec::new(),
        });
        state.active.thinking = rhema_core::request::ThinkingEffort::High;
        let mut cfg = state.cfg.clone();
        cfg.doc
            .settings
            .set_for_profile(Some(&cfg.profile_name), |profile| {
                profile.provider = Some("opencode".to_owned());
                profile.instance = Some("OpenCode Go".to_owned());
                profile.model = Some("kimi-k3".to_owned());
            });

        apply_event(&mut state, UiEvent::Booted(Box::new(cfg)));

        assert_eq!(state.default_model.as_deref(), Some("opencode-go/kimi-k3"));
        assert_eq!(
            state.active.thinking,
            rhema_core::request::ThinkingEffort::High
        );
        assert_eq!(
            state.backend.as_ref().and_then(|b| b.qualified_model()),
            Some("one/old".to_owned())
        );
    }

    #[test]
    fn session_model_switches_do_not_change_the_saved_default() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        state.backend = Some(state::BackendInfo {
            kind: "acp".into(),
            instance: Some("one".into()),
            model: Some("old".into()),
            vision: None,
            reasoning_levels: Vec::new(),
        });
        state.default_model = Some("one/default".into());
        state
            .prefs
            .environment_models
            .insert(crate::config::model_scope(None), "one/default".to_owned());
        assert_eq!(state.saved_default_switch(), None);

        apply_event(&mut state, UiEvent::ModelChanged("one/new".into()));
        assert_eq!(
            state.backend.as_ref().and_then(|b| b.qualified_model()),
            Some("one/new".to_owned())
        );
        assert_eq!(state.default_model.as_deref(), Some("one/default"));
        assert_eq!(
            crate::config::scoped_model(&state.prefs),
            Some("one/default")
        );
        assert_eq!(state.saved_default_switch(), None);

        state.default_model = Some("one/older".into());
        assert_eq!(state.saved_default_switch().as_deref(), Some("one/default"));
    }

    #[test]
    fn environment_change_clears_the_old_backend_before_its_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        state.backend = Some(state::BackendInfo {
            kind: "openai".into(),
            instance: Some("old".into()),
            model: Some("old-model".into()),
            vision: None,
            reasoning_levels: Vec::new(),
        });
        state.rows.push(Row::User {
            text: "old prompt".into(),
            images: Vec::new(),
            files: Vec::new(),
        });
        state.live = Some(LiveTurn::default());
        state.running = true;
        state.awaiting_turn = true;
        state.queued.push(state::QueuedPrompt {
            prompt: "parked".into(),
            sent: Vec::new(),
            files: Vec::new(),
            id: 0,
        });
        state.notices.push(Notice {
            text: "old notice".into(),
            kind: NoticeKind::Info,
        });
        state.provider_rows = Some(vec![state::InstanceRow {
            name: "old-provider".into(),
            kind: "openai".into(),
            has_key: true,
        }]);
        state.environment_connecting = true;

        apply_event(
            &mut state,
            UiEvent::EnvironmentChanged {
                active: Some("new".into()),
                workspace: dir.path().join("new-workspace"),
                workspace_home: Some(dir.path().join("new-home")),
            },
        );

        assert!(state.backend.is_none());
        assert!(state.rows.is_empty());
        assert!(state.live.is_none());
        assert!(!state.running);
        assert!(!state.awaiting_turn);
        assert!(state.queued.is_empty());
        assert!(state.notices.is_empty());
        assert!(state.provider_rows.is_none());
        assert!(state.environment_connecting);
        assert_eq!(state.cfg.workspace, dir.path().join("new-workspace"));

        state.backend_generation = 2;
        apply_event(
            &mut state,
            UiEvent::ScopedBackendEvent(
                1,
                Box::new(UiEvent::PromptFailed {
                    prompt: "old prompt".into(),
                    error: "the environment changed".into(),
                    id: 0,
                }),
            ),
        );
        assert!(
            state.rows.is_empty(),
            "a stale refusal leaked into the new transcript"
        );
    }

    #[test]
    fn the_sidebar_lists_unsaved_open_sessions_and_marks_the_active_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        for session in ["old", "new"] {
            apply_event(
                &mut state,
                UiEvent::SessionEvent {
                    session: session.into(),
                    event: Box::new(UiEvent::SessionLoaded {
                        rows: if session == "old" {
                            vec![Row::User {
                                text: "first line\nsecond line".into(),
                                images: Vec::new(),
                                files: Vec::new(),
                            }]
                        } else {
                            Vec::new()
                        },
                        checkpoint: None,
                        cost: 0.0,
                        usage: None,
                        model: None,
                        thinking: rhema_core::request::ThinkingEffort::Medium,
                        workspace: None,
                    }),
                },
            );
        }
        let rows = state.sidebar_sessions();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, std::path::PathBuf::from("old"));
        assert!(!rows[0].active);
        assert_eq!(rows[0].title, "first line");

        // A fresh conversation appears once its first prompt gives it content.
        record_submission(&mut state, "hello".into(), Vec::new(), Vec::new(), false);
        let rows = state.sidebar_sessions();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].path, std::path::PathBuf::from("new"));
        assert!(rows[0].active);
        assert_eq!(rows[0].title, "hello");
        assert_eq!(rows[1].path, std::path::PathBuf::from("old"));
        assert!(!rows[1].active);
    }

    #[test]
    fn concurrent_sessions_keep_streaming_while_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let loaded = |workspace: std::path::PathBuf, rows: Vec<Row>| UiEvent::SessionLoaded {
            rows,
            checkpoint: None,
            cost: 0.0,
            usage: None,
            model: None,
            thinking: rhema_core::request::ThinkingEffort::Medium,
            workspace: Some(workspace),
        };
        let workspace_a = dir.path().join("a");
        let workspace_b = dir.path().join("b");
        let first_rows = vec![Row::User {
            text: "first".into(),
            images: Vec::new(),
            files: Vec::new(),
        }];

        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "a".into(),
                event: Box::new(loaded(workspace_a.clone(), first_rows)),
            },
        );
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "a".into(),
                event: Box::new(UiEvent::TurnStart),
            },
        );
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "a".into(),
                event: Box::new(UiEvent::TextDelta("half".into())),
            },
        );

        // A new session takes the screen while a keeps its live turn.
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "b".into(),
                event: Box::new(loaded(workspace_b.clone(), Vec::new())),
            },
        );
        assert_eq!(state.active_session.as_deref(), Some("b"));
        assert!(state.rows.is_empty());
        assert!(!state.running);
        assert_eq!(state.cfg.workspace, workspace_b);
        let hidden_a = state.open_sessions.get("a").expect("a stays open");
        assert!(hidden_a.running);
        assert_eq!(
            hidden_a.live.as_ref().map(|live| live.text.as_str()),
            Some("half")
        );

        // Deltas from the hidden session land in its own view.
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "a".into(),
                event: Box::new(UiEvent::TextDelta(" more".into())),
            },
        );
        assert!(state.rows.is_empty());
        let hidden_a = state.open_sessions.get("a").unwrap();
        assert_eq!(
            hidden_a.live.as_ref().map(|live| live.text.as_str()),
            Some("half more")
        );

        // Switching back restores its transcript and live work.
        assert!(state.switch_session("a"));
        assert_eq!(state.active_session.as_deref(), Some("a"));
        assert_eq!(state.cfg.workspace, workspace_a);
        assert!(state.running);
        assert_eq!(
            state.live.as_ref().map(|live| live.text.as_str()),
            Some("half more")
        );
        assert!(state.open_sessions.contains_key("b"));
        assert!(!state.open_sessions.contains_key("a"));

        // A hidden session's output does not touch the shown one.
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "b".into(),
                event: Box::new(UiEvent::TextDelta("belongs to b".into())),
            },
        );
        assert!(state.rows.len() == 1 && matches!(&state.rows[0], Row::User { .. }));
        let hidden_b = state.open_sessions.get("b").unwrap();
        assert!(matches!(
            hidden_b.rows.as_slice(),
            [Row::Assistant { text, .. }] if text == "belongs to b"
        ));
    }

    #[test]
    fn a_hidden_session_finishes_without_ending_the_shown_turn() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        for session in ["a", "b"] {
            apply_event(
                &mut state,
                UiEvent::SessionEvent {
                    session: session.into(),
                    event: Box::new(UiEvent::SessionLoaded {
                        rows: Vec::new(),
                        checkpoint: None,
                        cost: 0.0,
                        usage: None,
                        model: None,
                        thinking: rhema_core::request::ThinkingEffort::Medium,
                        workspace: None,
                    }),
                },
            );
            apply_event(
                &mut state,
                UiEvent::SessionEvent {
                    session: session.into(),
                    event: Box::new(UiEvent::TurnStart),
                },
            );
        }
        assert!(state.switch_session("a"));
        assert_eq!(state.active_session.as_deref(), Some("a"));

        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "b".into(),
                event: Box::new(UiEvent::TurnDone {
                    ok: true,
                    error: None,
                    cost: 0.0,
                }),
            },
        );
        assert!(state.running, "the shown session still runs");
        assert!(!state.open_sessions["b"].running);
        assert_eq!(state.session_outcome("b"), Some(TurnOutcome::Done));
        assert_eq!(state.session_outcome("a"), None);
        assert!(
            state.active.outcome.is_none(),
            "the shown turn has no badge"
        );

        // Opening the finished session clears its status.
        assert!(state.switch_session("b"));
        assert_eq!(state.session_outcome("b"), None);
        assert!(state.active.outcome.is_none());
    }

    #[test]
    fn hidden_turn_statuses_track_failure_and_interruption() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let load = |session: &str| UiEvent::SessionEvent {
            session: session.into(),
            event: Box::new(UiEvent::SessionLoaded {
                rows: Vec::new(),
                checkpoint: None,
                cost: 0.0,
                usage: None,
                model: None,
                thinking: rhema_core::request::ThinkingEffort::Medium,
                workspace: None,
            }),
        };
        apply_event(&mut state, load("a"));
        apply_event(&mut state, load("b"));
        apply_event(&mut state, load("c"));
        assert_eq!(state.active_session.as_deref(), Some("c"));

        let finish = |session: &str, ok: bool, error: Option<&str>| UiEvent::SessionEvent {
            session: session.into(),
            event: Box::new(UiEvent::TurnDone {
                ok,
                error: error.map(str::to_owned),
                cost: 0.0,
            }),
        };
        apply_event(&mut state, finish("a", true, None));
        apply_event(&mut state, finish("b", false, Some("boom")));
        assert_eq!(state.session_outcome("a"), Some(TurnOutcome::Done));
        assert_eq!(state.session_outcome("b"), Some(TurnOutcome::Failed));
        assert_eq!(state.session_outcome("c"), None);
        assert!(state.active.outcome.is_none());

        // An interrupted hidden turn reports its own status.
        apply_event(&mut state, finish("a", false, None));
        assert_eq!(state.session_outcome("a"), Some(TurnOutcome::Interrupted));

        // A new Running generation clears the old status while the turn runs.
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "a".into(),
                event: Box::new(UiEvent::TurnStart),
            },
        );
        assert_eq!(state.session_outcome("a"), None);
    }

    #[test]
    fn an_active_session_recovers_its_workspace_when_the_broker_omits_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let current = dir.path().join("current-workspace");
        let row = || state::SessionRow {
            path: dir.path().join("active.json"),
            title: "Active".into(),
            saved_ms: 1,
            active: true,
            workspace: None,
        };
        let loaded = || UiEvent::SessionLoaded {
            rows: Vec::new(),
            checkpoint: None,
            cost: 0.0,
            usage: None,
            model: None,
            thinking: rhema_core::request::ThinkingEffort::Medium,
            workspace: Some(current.clone()),
        };

        apply_event(&mut state, loaded());
        apply_event(&mut state, UiEvent::Sessions(vec![row()]));
        assert_eq!(
            state.sessions[0].workspace.as_deref(),
            Some(current.as_path())
        );

        state.sessions.clear();
        apply_event(&mut state, UiEvent::Sessions(vec![row()]));
        apply_event(&mut state, loaded());
        assert_eq!(
            state.sessions[0].workspace.as_deref(),
            Some(current.as_path())
        );
    }
    #[test]
    fn opening_a_saved_session_keeps_its_date_until_a_message_lands() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        let path = dir.path().join("saved.json");
        let row = |saved_ms: u64| state::SessionRow {
            path: path.clone(),
            title: "Saved".into(),
            saved_ms,
            active: false,
            workspace: Some(dir.path().to_path_buf()),
        };
        apply_event(&mut state, UiEvent::Sessions(vec![row(1_000)]));
        let loaded = UiEvent::SessionEvent {
            session: path.to_string_lossy().into_owned(),
            event: Box::new(UiEvent::SessionLoaded {
                rows: vec![Row::User {
                    text: "old prompt".into(),
                    images: Vec::new(),
                    files: Vec::new(),
                }],
                checkpoint: Some(path.clone()),
                cost: 0.0,
                usage: None,
                model: None,
                thinking: rhema_core::request::ThinkingEffort::Medium,
                workspace: Some(dir.path().to_path_buf()),
            }),
        };
        apply_event(&mut state, loaded);
        // The agent rewrote the file while resuming it; the sidebar
        // must keep the date of its last real message.
        let bumped = crate::reduce::now_ms();
        apply_event(&mut state, UiEvent::Sessions(vec![row(bumped)]));
        assert_eq!(state.sessions[0].saved_ms, 1_000);
        let rows = state.sidebar_sessions();
        assert_eq!(rows[0].saved_ms, 1_000);

        // Sending a prompt is a write and moves the date.
        let before = crate::reduce::now_ms();
        record_submission(&mut state, "next".into(), Vec::new(), Vec::new(), false);
        assert!(state.active.saved_ms >= before);
        let rows = state.sidebar_sessions();
        assert!(rows[0].saved_ms >= before);

        // The list that follows the turn agrees with the local write.
        apply_event(&mut state, UiEvent::Sessions(vec![row(bumped)]));
        assert!(state.sessions[0].saved_ms >= before);
    }

    #[test]
    fn a_draft_keeps_prompted_open_sessions_and_clears_the_view() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "old".into(),
                event: Box::new(UiEvent::SessionLoaded {
                    rows: vec![Row::User {
                        text: "started".into(),
                        images: Vec::new(),
                        files: Vec::new(),
                    }],
                    checkpoint: None,
                    cost: 0.0,
                    usage: None,
                    model: None,
                    thinking: rhema_core::request::ThinkingEffort::Medium,
                    workspace: None,
                }),
            },
        );
        let draft_workspace = dir.path().join("other");
        apply_event(
            &mut state,
            UiEvent::SessionDraft {
                workspace: draft_workspace.clone(),
            },
        );
        assert_eq!(state.active_session, None);
        assert!(state.active.rows.is_empty());
        assert_eq!(state.cfg.workspace, draft_workspace);
        let rows = state.sidebar_sessions();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, std::path::PathBuf::from("old"));
        assert!(!rows[0].active);
        assert_eq!(rows[0].title, "started");
    }

    #[test]
    fn prompt_failure_pops_the_awaited_bubble_before_a_same_text_queue_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        record_submission(&mut state, "same".into(), Vec::new(), Vec::new(), false);
        record_submission(&mut state, "same".into(), Vec::new(), Vec::new(), true);
        assert!(state.awaiting_turn);
        assert_eq!(state.queued.len(), 1);
        apply_event(
            &mut state,
            UiEvent::PromptFailed {
                prompt: "same".into(),
                error: "refused".into(),
                id: 0,
            },
        );
        assert!(!state.awaiting_turn);
        assert_eq!(state.queued.len(), 1, "the queued prompt survives");
        assert!(matches!(state.rows.last(), Some(Row::TurnError(_))));
    }

    #[test]
    fn first_prompt_session_loaded_keeps_the_drafts_queued_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        record_submission(&mut state, "first".into(), Vec::new(), Vec::new(), false);
        record_submission(&mut state, "second".into(), Vec::new(), Vec::new(), true);
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "new".into(),
                event: Box::new(UiEvent::SessionLoaded {
                    rows: vec![Row::User {
                        text: "first".into(),
                        images: Vec::new(),
                        files: Vec::new(),
                    }],
                    checkpoint: None,
                    cost: 0.0,
                    usage: None,
                    model: None,
                    thinking: rhema_core::request::ThinkingEffort::Medium,
                    workspace: None,
                }),
            },
        );
        assert_eq!(state.active_session.as_deref(), Some("new"));
        assert!(state.awaiting_turn);
        assert_eq!(state.queued.len(), 1);
        assert_eq!(state.queued[0].prompt, "second");
    }

    #[test]
    fn a_background_session_load_does_not_replace_the_shown_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "shown".into(),
                event: Box::new(UiEvent::SessionLoaded {
                    rows: vec![Row::User {
                        text: "shown".into(),
                        images: Vec::new(),
                        files: Vec::new(),
                    }],
                    checkpoint: None,
                    cost: 0.0,
                    usage: None,
                    model: None,
                    thinking: rhema_core::request::ThinkingEffort::Medium,
                    workspace: None,
                }),
            },
        );
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "background".into(),
                event: Box::new(UiEvent::SessionLoadedBackground {
                    rows: vec![Row::User {
                        text: "background".into(),
                        images: Vec::new(),
                        files: Vec::new(),
                    }],
                    checkpoint: None,
                    cost: 0.0,
                    usage: None,
                    model: None,
                    thinking: rhema_core::request::ThinkingEffort::Medium,
                    workspace: None,
                }),
            },
        );
        assert_eq!(state.active_session.as_deref(), Some("shown"));
        assert_eq!(state.active.rows.len(), 1);
        let hidden = state
            .open_sessions
            .get("background")
            .expect("background session is open");
        assert_eq!(hidden.rows.len(), 1);
    }

    #[test]
    fn tool_updates_upsert_rows_for_omitted_and_completed_first_seen_calls() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        apply_event(
            &mut state,
            UiEvent::ToolCallName {
                id: "call".into(),
                name: "bash".into(),
                title: Some("Ran a command".into()),
            },
        );
        assert!(matches!(
            state.rows.last(),
            Some(Row::Tool(tool)) if tool.id == "call" && tool.name == "bash" && tool.running
        ));
        apply_event(
            &mut state,
            UiEvent::ToolResult {
                id: "late".into(),
                content: "ok".into(),
                content_present: true,
                is_error: false,
                code: Some(0),
                exit_present: true,
            },
        );
        assert!(matches!(
            state.rows.last(),
            Some(Row::Tool(tool)) if tool.id == "late" && tool.output == "ok" && !tool.running
        ));
    }

    #[test]
    fn an_unsaved_open_session_keeps_a_stable_date() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        apply_event(
            &mut state,
            UiEvent::SessionEvent {
                session: "new".into(),
                event: Box::new(UiEvent::SessionLoaded {
                    rows: vec![Row::User {
                        text: "first prompt".into(),
                        images: Vec::new(),
                        files: Vec::new(),
                    }],
                    checkpoint: None,
                    cost: 0.0,
                    usage: None,
                    model: None,
                    thinking: rhema_core::request::ThinkingEffort::Medium,
                    workspace: None,
                }),
            },
        );
        let first = state.sidebar_sessions();
        let saved = first[0].saved_ms;
        assert!(saved > 0);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(state.sidebar_sessions()[0].saved_ms, saved);
    }
}
