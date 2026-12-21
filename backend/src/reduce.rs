//! Transcript reduction shared by desktop windows and headless brokers.

use crate::state;
use crate::state::{
    BackendSnapshot, BackendState, CatalogState, LivePhase, LiveTurn, McpUi, Notice, NoticeKind,
    Row, ToolRow, UiEvent,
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

fn begin_turn(s: &mut BackendState, automatic: bool) {
    // Running is a state snapshot as well as an edge. A repeated one
    // must not close the live row or reset its spinner.
    if s.running {
        return;
    }
    if !automatic {
        reveal_user_bubble(&mut s.rows, &mut s.awaiting_turn, &mut s.queued);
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
        });
    }
}

/// Folds the interrupted generation before the accepted steering bubble.
/// The agent's repeated Running carries this marker only when the old
/// generation has stopped, so later chunks belong below the new bubble.
fn steer_turn(s: &mut BackendState) {
    if steer_transcript(
        &mut s.rows,
        &mut s.live,
        &mut s.awaiting_turn,
        &mut s.queued,
    ) {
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
        });
    }
    *live = Some(LiveTurn {
        started_ms: now_ms(),
        phase: LivePhase::Thinking,
        ..LiveTurn::default()
    });
    true
}

fn finish_turn(s: &mut BackendState, _ok: bool, error: Option<String>, cost: f64, automatic: bool) {
    s.running = false;
    s.cancel = None;
    if let Some(live) = s.live.take() {
        finish_live_text(s, live);
    }
    if !automatic {
        s.awaiting_turn = false;
    }
    s.cost = cost;
    if let Some(err) = error {
        s.rows.push(Row::TurnError(err));
    }
}

pub fn set_qualified_model(backend: &mut state::BackendInfo, qualified: &str) {
    let (instance, model) = crate::acp::model_parts(qualified);
    backend.instance = instance;
    backend.model = Some(model);
}

pub fn apply_backend_snapshot(s: &mut BackendState, snapshot: BackendSnapshot) {
    s.cfg.workspace = snapshot.workspace;
    s.provider_rows = snapshot.providers;
    s.provider_allowances = snapshot.provider_allowances;
    s.backend = snapshot.backend;
    s.catalog = snapshot.catalog;
    s.mcp.snapshot = snapshot.mcp_snapshot;
    s.mcp.supported = snapshot.mcp_supported;
    s.mcp.loading = false;
    s.mcp.error = snapshot.mcp_error;
    s.mcp.remove = None;
    s.notices = snapshot.notices;
    s.rows = snapshot.rows;
    s.live = snapshot.live;
    s.activity = snapshot.activity;
    s.running = snapshot.running;
    s.awaiting_turn = snapshot.awaiting_turn;
    s.queued = snapshot.queued;
    s.cancel = None;
    s.thinking = snapshot.thinking;
    s.cost = snapshot.cost;
    s.last_usage = snapshot.last_usage;
    s.context_window = snapshot.context_window;
    s.checkpoint = snapshot.checkpoint;
    s.sessions = snapshot.sessions;
    s.loading_session = false;
    s.environment_connecting = false;
}

/// Records the transcript side of an accepted prompt. The composer and the
/// broker share this so a snapshot contains the same bubbles as the window
/// that submitted the prompt.
pub fn record_submission(
    s: &mut BackendState,
    prompt: String,
    sent: Vec<state::SentImage>,
    defer: bool,
) {
    submit_transcript(
        &mut s.rows,
        &mut s.awaiting_turn,
        &mut s.queued,
        prompt,
        sent,
        defer,
    );
}

pub fn submit_transcript(
    rows: &mut Vec<Row>,
    awaiting_turn: &mut bool,
    queued: &mut Vec<state::QueuedPrompt>,
    prompt: String,
    sent: Vec<state::SentImage>,
    defer: bool,
) {
    let next = state::QueuedPrompt { prompt, sent };
    if defer {
        queued.push(next);
    } else {
        rows.push(Row::User {
            text: next.prompt,
            images: next.sent,
        });
        *awaiting_turn = true;
    }
}

pub fn apply_event(s: &mut BackendState, event: UiEvent) {
    apply_event_with_options(s, event, false);
}

pub fn apply_event_with_options(s: &mut BackendState, event: UiEvent, preserve_catalog: bool) {
    match event {
        UiEvent::PromptSubmitted {
            prompt,
            sent,
            defer,
        } => {
            record_submission(s, prompt, sent, defer);
        }
        UiEvent::PromptsCancelled => s.queued.clear(),
        UiEvent::TurnStart => begin_turn(s, false),
        UiEvent::Steered => steer_turn(s),
        UiEvent::AutomaticTurnStart => begin_turn(s, true),
        UiEvent::ResumedTurn { automatic: _, text } => {
            resume_live_turn(
                &mut s.rows,
                &mut s.live,
                &mut s.running,
                &mut s.awaiting_turn,
                text,
            );
        }
        UiEvent::PromptFailed { prompt, error } => {
            if let Some(index) = s.queued.iter().position(|queued| queued.prompt == prompt) {
                s.queued.remove(index);
            } else if s.awaiting_turn
                && matches!(s.rows.last(), Some(Row::User { text, .. }) if text == &prompt)
            {
                s.awaiting_turn = false;
                s.rows.pop();
            }
            s.rows.push(Row::TurnError(error));
        }
        UiEvent::StepStart { iteration: _ } => {
            if let Some(live) = s.live.as_mut() {
                live.phase = LivePhase::Thinking;
            }
        }
        UiEvent::ThinkingDelta(text) => {
            if let Some(live) = s.live.as_mut() {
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
        UiEvent::TextDelta(text) => push_text_delta(&mut s.rows, &mut s.live, text),
        UiEvent::ToolCallStart { id, name, title } => {
            // A late announce can repeat a pending call. Upsert by id.
            let known = s
                .rows
                .iter()
                .any(|row| matches!(row, Row::Tool(tool) if tool.id == id));
            if !known {
                if let Some(mut live) = s.live.take() {
                    finish_live_text(s, std::mem::take(&mut live));
                    s.live = Some(live);
                }
                s.rows.push(Row::Tool(ToolRow {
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
            } else if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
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
            if let Some(live) = s.live.as_mut() {
                live.phase = LivePhase::Running;
            }
        }
        UiEvent::ToolCallName { id, name, title } => {
            if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                if !name.trim().is_empty() {
                    tool.name = name;
                }
                if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                    tool.title = Some(title);
                }
            }
        }
        UiEvent::ToolCallArgsDelta { id, delta } => {
            if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                tool.args.push_str(&delta);
            }
        }
        UiEvent::ToolOutputDelta { id, chunk } => {
            if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                tool.output.push_str(&chunk);
                // The running tail stays bounded.
                if tool.output.lines().count() > 60 {
                    let keep: Vec<&str> = tool
                        .output
                        .lines()
                        .skip(tool.output.lines().count() - 60)
                        .collect();
                    tool.output = keep.join("\n");
                }
            }
        }
        UiEvent::ToolStatusNote { id: _, note: _ } => {}
        UiEvent::ToolResult {
            id,
            content,
            is_error,
            code,
        } => {
            if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                tool.output = content;
                tool.error = is_error;
                tool.exit = code;
                tool.running = false;
            }
        }
        UiEvent::Usage(usage) => {
            s.last_usage = Some(usage);
        }
        UiEvent::RetryWait {
            error,
            delay_ms,
            attempt,
            total,
        } => {
            if let Some(live) = s.live.as_mut() {
                live.phase = LivePhase::Retrying {
                    error,
                    attempt,
                    total,
                    deadline_ms: now_ms() + delay_ms,
                };
            }
        }
        UiEvent::StepEnd { usage } => {
            s.last_usage = Some(usage);
            if let Some(mut live) = s.live.take() {
                finish_live_text(s, std::mem::take(&mut live));
                live.phase = LivePhase::Thinking;
                s.live = Some(live);
            }
        }
        UiEvent::TurnDone { ok, error, cost } => finish_turn(s, ok, error, cost, false),
        UiEvent::AutomaticTurnDone { ok, error, cost } => {
            finish_turn(s, ok, error, cost, true);
        }
        UiEvent::BackendGeneration(generation) => {
            s.backend_generation = generation;
        }
        UiEvent::ScopedBackendEvent(generation, event) => {
            if generation == s.backend_generation {
                apply_event_with_options(s, *event, preserve_catalog);
            }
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
            s.prefs.environment_models.insert(
                crate::config::model_scope(s.prefs.active_environment.as_deref()),
                qualified.clone(),
            );
            if let Some(backend) = s.backend.as_mut() {
                set_qualified_model(backend, &qualified);
            }
            if let CatalogState::Ready(rows) = &mut s.catalog {
                for row in rows {
                    row.selected = row.qualified() == qualified;
                }
            }
        }
        UiEvent::ThinkingChanged(thinking) => {
            s.thinking = thinking;
        }
        UiEvent::LiveActivity(activity) => {
            s.activity = activity;
        }
        UiEvent::Automatic(text) => {
            if let Some(live) = s.live.as_mut() {
                let pending = std::mem::take(&mut live.text);
                if !pending.trim().is_empty() {
                    s.rows.push(Row::Assistant {
                        text: pending,
                        streaming: false,
                    });
                }
            }
            s.rows.push(Row::Automatic(text));
        }
        UiEvent::Notice(text, kind) => {
            s.notices.push(Notice {
                text: text.clone(),
                kind: kind.clone(),
            });
            s.rows.push(Row::Meta(match kind {
                NoticeKind::Error => format!("error · {text}"),
                NoticeKind::Info => text,
            }));
            s.notices.truncate(8);
        }
        UiEvent::Booted(cfg) => {
            let cfg = *cfg;
            s.provider_allowances.clear();
            s.thinking = cfg.profile().thinking_effort();
            s.workspace_home = Some(cfg.home.home.clone());
            s.cfg = cfg;
        }
        UiEvent::EnvironmentsChanged(environments) => {
            s.prefs.environments = environments;
            crate::config::retain_model_scopes(&mut s.prefs);
        }
        UiEvent::EnvironmentConnecting(connecting) => {
            s.environment_connecting = connecting;
        }
        UiEvent::EnvironmentChanged {
            active,
            workspace,
            workspace_home,
        } => {
            s.workspace_home =
                workspace_home.or_else(|| active.is_none().then(|| s.cfg.home.home.clone()));
            s.prefs.active_environment = active;
            s.cfg.workspace = workspace;
            s.provider_rows = None;
            s.provider_allowances.clear();
            // The old connection's transcript must not remain visible under
            // the new workspace while its replacement is being resolved.
            s.backend = None;
            s.rows.clear();
            s.live = None;
            s.activity = state::LiveActivity::default();
            s.running = false;
            s.awaiting_turn = false;
            s.queued.clear();
            s.cancel = None;
            s.cost = 0.0;
            s.last_usage = None;
            s.context_window = None;
            s.checkpoint = None;
            s.sessions.clear();
            s.loading_session = false;
            s.notices.clear();
            s.mcp = McpUi::default();
            s.catalog = CatalogState::Idle;
        }
        UiEvent::EnvironmentFailed { target, error } => {
            s.environment_connecting = false;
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
            if let Some(live) = s.live.take() {
                finish_live_text(s, live);
            }
            s.running = false;
            s.awaiting_turn = false;
            s.queued.clear();
            s.cancel = None;
            s.notices.push(Notice {
                text: err.clone(),
                kind: NoticeKind::Error,
            });
            s.rows.push(Row::Meta(format!("error · {err}")));
            s.activity = state::LiveActivity::default();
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
                s.cfg.workspace = workspace;
            }
            stamp_active_workspace(s);
            s.rows = rows;
            s.activity = state::LiveActivity::default();
            s.mcp.snapshot = None;
            s.live = None;
            s.running = false;
            s.awaiting_turn = false;
            s.queued.clear();
            s.loading_session = false;
            s.cost = cost;
            s.last_usage = usage;
            s.checkpoint = checkpoint;
            s.thinking = thinking;
            if let Some(model) = model
                && let Some(backend) = s.backend.as_mut()
            {
                backend.model = Some(model);
            }
        }
        UiEvent::Sessions(mut rows) => {
            let current = s.cfg.workspace.clone();
            for row in &mut rows {
                if row.active && row.workspace.is_none() {
                    row.workspace = Some(current.clone());
                }
            }
            s.sessions = rows;
        }
    }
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
fn finish_live_text(s: &mut BackendState, live: LiveTurn) {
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
    fn model_choices_follow_the_active_environment() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state(dir.path());
        state.backend = Some(state::BackendInfo {
            kind: "acp".into(),
            instance: Some("one".into()),
            model: Some("old".into()),
            vision: None,
        });

        apply_event(&mut state, UiEvent::ModelChanged("one/new".into()));
        assert_eq!(crate::config::scoped_model(&state.prefs), Some("one/new"));
        assert_eq!(state.saved_model_switch(), None);

        state.prefs.active_environment = Some("box".into());
        apply_event(&mut state, UiEvent::ModelChanged("two/remote".into()));
        assert_eq!(
            crate::config::scoped_model(&state.prefs),
            Some("two/remote")
        );
        assert_eq!(state.saved_model_switch(), None);

        state.prefs.active_environment = None;
        assert_eq!(crate::config::scoped_model(&state.prefs), Some("one/new"));
        state.backend.as_mut().unwrap().model = Some("old".into());
        assert_eq!(state.saved_model_switch().as_deref(), Some("one/new"));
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
        });
        state.rows.push(Row::User {
            text: "old prompt".into(),
            images: Vec::new(),
        });
        state.live = Some(LiveTurn::default());
        state.running = true;
        state.awaiting_turn = true;
        state.queued.push(state::QueuedPrompt {
            prompt: "parked".into(),
            sent: Vec::new(),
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
                }),
            ),
        );
        assert!(
            state.rows.is_empty(),
            "a stale refusal leaked into the new transcript"
        );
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
}
