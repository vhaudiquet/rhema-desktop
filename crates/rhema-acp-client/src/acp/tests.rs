//! The client mapping, exercised against a mock agent built on the
//! same SDK builder the real server uses: same transport, same
//! dispatch, scripted answers. The desktop stays standalone (no
//! sibling checkout in the test graph), and the shapes the mock
//! serves are the ones the real adapter's wire tests pin.

use std::collections::VecDeque;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::MaybeUndefined;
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
use agent_client_protocol::v2::schema::{
    AuthStatusRequest, CancelSessionNotification, ContentBlock, Implementation, InitializeRequest,
    InitializeResponse, ListSessionsRequest, NewSessionRequest, Notice, NoticeSeverity,
    PermissionOptionKind, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    ResumeSessionRequest, SessionConfigOption, SessionId, SessionStatusRequest, SessionUpdate,
    StateUpdate, StopReason, TextContent, UpdateSessionNotification,
};
use agent_client_protocol::{Agent, Channel};
use anyhow::Result;
use rhema_core::request::ThinkingEffort;

use crate::state::{LiveActivity, LiveJob, NoticeKind, Row, UiEvent};

use super::air::{AirCapabilities, air_capabilities, air_client_meta};
use super::connection::{
    Acp, Cmd, RhemaCapabilities, permission, permission_outcome, rhema_capabilities,
};
use super::parsing::{
    activity_from_meta, agent_commands, bare_model, effort_options, model_card, rfc3339_to_ms,
};
use super::requests::{StatusResult, publish_status_result};
use super::state::{Core, DraftSeed, Gate, SessionCore, Shared};
use super::updates::{emit_backend, on_session_update, on_update, publish_activity, tool_update};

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

// ─── AIR update-stream tests ─────────────────────────────────────────────

/// Builds a `_meta` map carrying a `_meta.jetbrains.air` payload.
fn air_meta_map(air_payload: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    serde_json::Map::from_iter([(
        "jetbrains".to_owned(),
        serde_json::json!({ "air": air_payload }),
    )])
}

/// A `Shared` whose core has the given AIR capabilities enabled.
fn test_shared_with_air(air: AirCapabilities) -> (Shared, std::sync::mpsc::Receiver<UiEvent>) {
    let (shared, rx) = test_shared();
    shared.core().air = air;
    (shared, rx)
}

#[test]
fn air_command_title_becomes_fallback_title() {
    let (shared, rx) = test_shared();
    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "commandTitle": "Run the test suite"
    }));
    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("bash")
            .status(ToolCallStatus::Pending)
            .meta(meta),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the pending call opened a row");
    match event {
        UiEvent::ToolCallStart { id, name, title } => {
            assert_eq!(id, "call");
            assert_eq!(name, "bash");
            assert_eq!(
                title.as_deref(),
                Some("Run the test suite"),
                "AIR commandTitle fills the missing standard title"
            );
        }
        other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
    }
}

#[test]
fn air_command_title_does_not_override_standard_title() {
    let (shared, rx) = test_shared();
    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "commandTitle": "Run the test suite"
    }));
    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("bash")
            .title("cargo test")
            .status(ToolCallStatus::Pending)
            .meta(meta),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the pending call opened a row");
    match event {
        UiEvent::ToolCallStart { title, .. } => {
            assert_eq!(
                title.as_deref(),
                Some("cargo test"),
                "standard title wins over AIR commandTitle"
            );
        }
        other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
    }
}

#[test]
fn air_diff_patch_extracted_when_capability_active() {
    use agent_client_protocol::v2::schema::{AbsolutePath, Diff, DiffChange, ToolCallContent};

    let air = AirCapabilities {
        diff_patch: true,
        ..AirCapabilities::default()
    };
    let (shared, rx) = test_shared_with_air(air);

    let patch_text =
        "diff --git a/foo.txt b/foo.txt\n--- a/foo.txt\n+++ b/foo.txt\n@@ -1 +1 @@\n-old\n+new\n";
    let diff_meta = air_meta_map(serde_json::json!({
        "version": 1,
        "diffPatch": {
            "version": 1,
            "format": "git_patch",
            "text": patch_text
        }
    }));
    let diff = Diff::new(vec![DiffChange::modify(AbsolutePath::from("/foo.txt"))]).meta(diff_meta);

    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("edit")
            .status(ToolCallStatus::InProgress)
            .content(vec![ToolCallContent::Diff(Box::new(diff))]),
    );

    // Drain the ToolCallStart event first.
    let _ = rx.try_recv();
    let event = rx
        .try_recv()
        .map(payload)
        .expect("the diff patch text arrived as tool output");
    match event {
        UiEvent::ToolOutputDelta { chunk, .. } => {
            assert_eq!(
                chunk, patch_text,
                "AIR diffPatch text is extracted from the diff block"
            );
        }
        other => panic!("expected ToolOutputDelta, got {}", event_kind(&other)),
    }
}

#[test]
fn air_diff_patch_ignored_when_capability_inactive() {
    use agent_client_protocol::v2::schema::{AbsolutePath, Diff, DiffChange, ToolCallContent};

    // diff_patch is NOT active.
    let (shared, rx) = test_shared();

    let patch_text = "diff --git a/foo b/foo\n";
    let diff_meta = air_meta_map(serde_json::json!({
        "version": 1,
        "diffPatch": {
            "version": 1,
            "format": "git_patch",
            "text": patch_text
        }
    }));
    let diff = Diff::new(vec![DiffChange::modify(AbsolutePath::from("/foo.txt"))]).meta(diff_meta);

    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("edit")
            .status(ToolCallStatus::InProgress)
            .content(vec![ToolCallContent::Diff(Box::new(diff))]),
    );

    // Drain ToolCallStart.
    let _ = rx.try_recv();
    // The diff block yields no text without the capability: the output
    // event carries an empty chunk, not the patch text.
    let event = rx
        .try_recv()
        .map(payload)
        .expect("the content field was present, so an output event fires");
    match event {
        UiEvent::ToolOutputDelta { chunk, .. } => {
            assert!(
                !chunk.contains("diff --git"),
                "patch text must not leak when diff_patch is inactive, got: {chunk:?}"
            );
        }
        other => panic!("expected ToolOutputDelta, got {}", event_kind(&other)),
    }
}

#[test]
fn air_file_change_report_emitted_as_notice() {
    let air = AirCapabilities {
        agent_file_change_report: true,
        ..AirCapabilities::default()
    };
    let (shared, rx) = test_shared_with_air(air);

    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "agentFileChangeReport": {
            "files": ["src/main.rs", "src/lib.rs"]
        }
    }));

    on_update(
        &shared,
        "s",
        SessionUpdate::SessionInfoUpdate(
            agent_client_protocol::v2::schema::SessionInfoUpdate::new().meta(meta),
        ),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the file change report arrived as a notice");
    match event {
        UiEvent::Notice(title, kind) => {
            assert!(
                title.contains("src/main.rs"),
                "notice lists changed files: {title}"
            );
            assert!(
                title.contains("src/lib.rs"),
                "notice lists changed files: {title}"
            );
            assert_eq!(kind, NoticeKind::Info);
        }
        other => panic!("expected Notice, got {}", event_kind(&other)),
    }
}

#[test]
fn air_file_change_report_ignored_when_capability_inactive() {
    let (shared, rx) = test_shared();

    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "agentFileChangeReport": {
            "files": ["src/main.rs"]
        }
    }));

    on_update(
        &shared,
        "s",
        SessionUpdate::SessionInfoUpdate(
            agent_client_protocol::v2::schema::SessionInfoUpdate::new().meta(meta),
        ),
    );

    // Only the sidebar list refresh is requested; no notice is emitted.
    assert!(
        rx.try_recv().is_err(),
        "no notice when agentFileChangeReport capability is inactive"
    );
}

#[test]
fn air_session_failure_emitted_as_error_notice() {
    let air = AirCapabilities {
        session_failure: true,
        ..AirCapabilities::default()
    };
    let (shared, rx) = test_shared_with_air(air);

    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "sessionFailure": {
            "severity": "error",
            "message": "model overloaded"
        }
    }));

    on_update(
        &shared,
        "s",
        SessionUpdate::SessionInfoUpdate(
            agent_client_protocol::v2::schema::SessionInfoUpdate::new().meta(meta),
        ),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the session failure arrived as a notice");
    match event {
        UiEvent::Notice(title, kind) => {
            assert_eq!(title, "model overloaded");
            assert_eq!(kind, NoticeKind::Error);
        }
        other => panic!("expected Notice, got {}", event_kind(&other)),
    }
}

#[test]
fn air_session_failure_info_severity_maps_to_info_notice() {
    let air = AirCapabilities {
        session_failure: true,
        ..AirCapabilities::default()
    };
    let (shared, rx) = test_shared_with_air(air);

    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "sessionFailure": {
            "severity": "warning",
            "message": "approaching context limit"
        }
    }));

    on_update(
        &shared,
        "s",
        SessionUpdate::SessionInfoUpdate(
            agent_client_protocol::v2::schema::SessionInfoUpdate::new().meta(meta),
        ),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the session failure arrived as a notice");
    match event {
        UiEvent::Notice(title, kind) => {
            assert_eq!(title, "approaching context limit");
            assert_eq!(kind, NoticeKind::Info);
        }
        other => panic!("expected Notice, got {}", event_kind(&other)),
    }
}

#[test]
fn air_subagent_badge_appended_to_title() {
    let (shared, rx) = test_shared();
    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "subagent": true
    }));
    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("task")
            .title("Review the diff")
            .status(ToolCallStatus::Pending)
            .meta(meta),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the pending call opened a row");
    match event {
        UiEvent::ToolCallStart { title, .. } => {
            assert_eq!(
                title.as_deref(),
                Some("Review the diff · subagent"),
                "subagent badge appended to title"
            );
        }
        other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
    }
}

#[test]
fn air_skill_badge_appended_to_title() {
    let (shared, rx) = test_shared();
    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "skill": { "name": "review", "path": "/sk/review/SKILL.md" }
    }));
    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("skill")
            .title("Load skill")
            .status(ToolCallStatus::Pending)
            .meta(meta),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the pending call opened a row");
    match event {
        UiEvent::ToolCallStart { title, .. } => {
            assert_eq!(
                title.as_deref(),
                Some("Load skill · skill: review"),
                "skill badge appended to title"
            );
        }
        other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
    }
}

#[test]
fn air_mcp_badge_appended_to_title() {
    let (shared, rx) = test_shared();
    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "mcp": { "server": "github", "tool": "create_issue" }
    }));
    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("mcp__github__create_issue")
            .title("Create an issue")
            .status(ToolCallStatus::Pending)
            .meta(meta),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the pending call opened a row");
    match event {
        UiEvent::ToolCallStart { title, .. } => {
            assert_eq!(
                title.as_deref(),
                Some("Create an issue · github/create_issue"),
                "MCP badge appended to title"
            );
        }
        other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
    }
}

#[test]
fn air_combined_badges_appended_to_title() {
    let (shared, rx) = test_shared();
    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "subagent": true,
        "mcp": { "server": "github", "tool": "search" }
    }));
    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("task")
            .title("Search code")
            .status(ToolCallStatus::Pending)
            .meta(meta),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the pending call opened a row");
    match event {
        UiEvent::ToolCallStart { title, .. } => {
            let title = title.as_deref().unwrap_or("");
            assert!(title.contains("· subagent"), "has subagent badge: {title}");
            assert!(title.contains("· github/search"), "has MCP badge: {title}");
        }
        other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
    }
}

#[test]
fn air_badge_becomes_title_when_no_standard_title() {
    let (shared, rx) = test_shared();
    let meta = air_meta_map(serde_json::json!({
        "version": 1,
        "subagent": true
    }));
    tool_update(
        &shared,
        "s",
        ToolCallUpdate::new(ToolCallId::new("call"))
            .name("task")
            .status(ToolCallStatus::Pending)
            .meta(meta),
    );

    let event = rx
        .try_recv()
        .map(payload)
        .expect("the pending call opened a row");
    match event {
        UiEvent::ToolCallStart { title, .. } => {
            assert_eq!(
                title.as_deref(),
                Some("· subagent"),
                "badge alone becomes the title when no standard title"
            );
        }
        other => panic!("expected ToolCallStart, got {}", event_kind(&other)),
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

fn live_status_meta(live_status: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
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
    let future = live_status_meta(serde_json::json!({"version": 2, "jobs": [], "subagents": []}));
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
        Row::User { text, images, .. } => {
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
        SessionUpdate::UserMessage(
            UserMessage::new(user_id).content(MaybeUndefined::Value(vec![ContentBlock::Text(
                TextContent::new("question"),
            )])),
        ),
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
    acp.submit("hi".to_owned(), Vec::new(), Vec::new());
    assert!(busy.load(Ordering::Relaxed));
    assert!(matches!(rx.try_recv(), Ok(Cmd::Submit { .. })));
    drop(rx);
    acp.submit("again".to_owned(), Vec::new(), Vec::new());
    assert!(!busy.load(Ordering::Relaxed));
}

#[test]
fn retirement_clears_draft_acceptances() {
    let (shared, _rx) = test_shared();
    shared.core().draft_accepted = 1;
    shared.refresh_busy();
    assert!(shared.busy.load(Ordering::Relaxed));

    shared.retire();
    assert_eq!(shared.core().draft_accepted, 0);
    assert!(!shared.busy.load(Ordering::Relaxed));

    shared.refresh_busy();
    assert!(!shared.busy.load(Ordering::Relaxed));
}

#[test]
fn session_list_requests_coalesce_until_the_loop_starts_the_fetch() {
    let (cmds, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (events, _events_rx) = std::sync::mpsc::channel();
    let shared = Arc::new(Shared {
        busy: Arc::new(AtomicBool::new(false)),
        generation: 0,
        gate: Mutex::new(Gate::default()),
        events,
        waker: crate::state::Waker::default(),
        cmds,
        workspace: PathBuf::new(),
        core: Mutex::new(Core::default()),
    });

    shared.request_list();
    shared.request_list();
    assert!(matches!(rx.try_recv(), Ok(Cmd::List)));
    assert!(rx.try_recv().is_err());

    // The loop clears the flag before the fetch, so an update that
    // arrives while the fetch runs queues one more refresh.
    shared.core().list_pending = false;
    shared.request_list();
    assert!(matches!(rx.try_recv(), Ok(Cmd::List)));
    assert!(rx.try_recv().is_err());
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
    acp.submit("new prompt".to_owned(), Vec::new(), Vec::new());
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
    assert!(matches!(rx.try_recv().map(payload), Ok(UiEvent::TextDelta(text)) if text == "stale"));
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
fn spawn_mock_agent(replies: Vec<String>, replay: Vec<(bool, String)>, status: bool) -> Channel {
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
        let select_for_catalog = select_for_new.clone();
        let _: Result<(), agent_client_protocol::Error> = Agent
            .v2()
            .name("mock")
            .on_receive_request(
                async move |_request: InitializeRequest, responder, _cx| {
                    let session = SessionCapabilities::new()
                        .prompt(PromptCapabilities::new().image(PromptImageCapabilities::new()));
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
                                AgentAuthCapabilities::new().status(AuthStatusCapabilities::new()),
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
                    let _ = responder.respond(AuthStatusResponse::new(AuthState::Authenticated));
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
                        let _ = responder
                            .respond(SessionStatusResponse::new(SessionStatus::Open).meta(meta));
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
                async move |_request: crate::catalog::Request, responder, _cx| {
                    let _ = responder.respond(crate::catalog::Snapshot {
                        config_options: vec![select_for_catalog.clone()],
                    });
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
                            SessionUpdate::StateUpdate(StateUpdate::Idle(IdleStateUpdate::new())),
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
    let meta = |value| serde_json::Map::from_iter([("rs.rhema/capabilities".to_owned(), value)]);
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
fn missing_and_unknown_air_metadata_disables_air_features() {
    assert_eq!(air_capabilities(None), AirCapabilities::default());
    let meta = |value| {
        serde_json::Map::from_iter([("jetbrains".to_owned(), serde_json::json!({ "air": value }))])
    };
    // Correct version and capabilities activate only the declared intersection.
    assert_eq!(
        air_capabilities(Some(&meta(serde_json::json!({
            "version": 1,
            "capabilities": ["diffPatch", "agentFileChangeReport", "nativeSubagentSessions"]
        })))),
        AirCapabilities {
            diff_patch: true,
            agent_file_change_report: true,
            recommended_value: false,
            session_failure: false,
        }
    );
    // Wrong version, malformed values, and non-objects all disable AIR.
    for value in [
        serde_json::json!({"version": 2, "capabilities": ["diffPatch"]}),
        serde_json::json!({"version": 1, "capabilities": "diffPatch"}),
        serde_json::json!({"version": "1", "capabilities": ["diffPatch"]}),
        serde_json::json!(true),
        serde_json::json!({"version": 1}),
    ] {
        assert_eq!(
            air_capabilities(Some(&meta(value))),
            AirCapabilities::default()
        );
    }
}

#[test]
fn air_client_meta_declares_version_and_capability_list() {
    let meta = air_client_meta();
    let air = meta
        .get("jetbrains")
        .and_then(serde_json::Value::as_object)
        .and_then(|j| j.get("air"))
        .and_then(serde_json::Value::as_object)
        .expect("the client declaration carries _meta.jetbrains.air");
    assert_eq!(
        air.get("version").and_then(serde_json::Value::as_u64),
        Some(1)
    );
    let caps: Vec<&str> = air
        .get("capabilities")
        .and_then(serde_json::Value::as_array)
        .expect("capabilities is an array")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        caps.contains(&"diffPatch"),
        "diffPatch is declared: {caps:?}"
    );
    assert!(
        caps.contains(&"agentFileChangeReport"),
        "agentFileChangeReport is declared: {caps:?}"
    );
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

    acp.submit("hi".to_owned(), Vec::new(), Vec::new());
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
                    let _ = responder.respond(ListSessionsResponse::new(vec![SessionInfo::new(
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
    acp.submit("hi".to_owned(), Vec::new(), Vec::new());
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
    acp.submit("more".to_owned(), Vec::new(), Vec::new());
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
                    let _ = responder.respond(NewSessionResponse::new(SessionId::new("plain-1")));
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

    acp.submit("first".to_owned(), Vec::new(), Vec::new());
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

    acp.submit("second".to_owned(), Vec::new(), Vec::new());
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
    acp.submit("third".to_owned(), Vec::new(), Vec::new());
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
    acp.submit("cancelled".to_owned(), Vec::new(), Vec::new());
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
        Vec::new(),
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

#[tokio::test(flavor = "multi_thread")]
async fn the_client_declares_air_and_stores_the_negotiated_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let (agent_end, client_end) = Channel::duplex();
    let (init_tx, mut init_rx) = tokio::sync::mpsc::unbounded_channel::<InitializeRequest>();
    tokio::spawn(async move {
        let result: Result<(), agent_client_protocol::Error> = Agent
            .v2()
            .name("air-mock")
            .on_receive_request(
                async move |request: InitializeRequest, responder, _cx| {
                    let _ = init_tx.send(request);
                    let air_meta = serde_json::Map::from_iter([(
                        "jetbrains".to_owned(),
                        serde_json::json!({
                            "air": {
                                "version": 1,
                                "capabilities": [
                                    "diffPatch",
                                    "agentFileChangeReport",
                                    "nativeSubagentSessions"
                                ]
                            }
                        }),
                    )]);
                    let mut meta = negotiated_meta();
                    meta.extend(air_meta);
                    let _ = responder.respond(
                        InitializeResponse::new(
                            ProtocolVersion::V2,
                            Implementation::new("air-mock", "0.0.0"),
                        )
                        .meta(meta),
                    );
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest, responder, _cx| {
                    let _ = responder.respond(NewSessionResponse::new(SessionId::new("air-1")));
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
            .connect_to(agent_end)
            .await;
        let _ = result;
    });

    let (events, _rx) = std::sync::mpsc::channel();
    let acp = Acp::start_with_transport(
        &tokio::runtime::Handle::current(),
        workspace,
        events,
        crate::state::Waker::default(),
        client_end,
        0,
    )
    .expect("the AIR mock agent handshakes");

    // The client declared its AIR capabilities in the initialize request.
    let request = tokio::time::timeout(Duration::from_secs(2), init_rx.recv())
        .await
        .expect("the initialize request arrived")
        .expect("the initialize channel stayed open");
    let decl = request
        .capabilities
        .meta
        .as_ref()
        .and_then(|meta| meta.get("jetbrains"))
        .and_then(serde_json::Value::as_object)
        .and_then(|j| j.get("air"))
        .and_then(serde_json::Value::as_object)
        .expect("the client declared _meta.jetbrains.air");
    assert_eq!(
        decl.get("version").and_then(serde_json::Value::as_u64),
        Some(1)
    );
    let declared: Vec<&str> = decl
        .get("capabilities")
        .and_then(serde_json::Value::as_array)
        .expect("capabilities is an array")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(declared.contains(&"diffPatch"));
    assert!(declared.contains(&"agentFileChangeReport"));

    // The negotiated capabilities are the intersection: the agent served
    // diffPatch, agentFileChangeReport, and nativeSubagentSessions, but
    // the desktop only declared the first two of those three.
    let air = acp.shared.core().air;
    assert!(air.diff_patch, "diffPatch was declared and served");
    assert!(
        air.agent_file_change_report,
        "agentFileChangeReport was declared and served"
    );
    assert!(
        !air.recommended_value,
        "recommendedValue was not served by the agent"
    );
    assert!(
        !air.session_failure,
        "sessionFailure was not served by the agent"
    );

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
                    let _ = responder.respond(NewSessionResponse::new(SessionId::new(format!(
                        "plain-{number}"
                    ))));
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
                        SessionUpdate::StateUpdate(StateUpdate::Running(RunningStateUpdate::new())),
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
    acp.submit("first".to_owned(), Vec::new(), Vec::new());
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
    acp.submit("second".to_owned(), Vec::new(), Vec::new());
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

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_catalog_fetch_creates_an_anchor_session_without_leaving_the_draft() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();
    let (events, rx) = std::sync::mpsc::channel();
    let client_end = spawn_mock_agent(Vec::new(), Vec::new(), false);
    let acp = Acp::start_with_transport_draft(
        &tokio::runtime::Handle::current(),
        workspace,
        events,
        crate::state::Waker::default(),
        client_end,
        0,
        DraftSeed::default(),
    )
    .expect("the draft handshake");
    let mut seen = Vec::new();
    assert!(wait_for(&rx, &mut seen, |seen| {
        seen.iter()
            .any(|event| matches!(event, UiEvent::SessionDraft { .. }))
    }));
    assert_eq!(acp.session_id(), None, "the draft stays a draft");

    acp.catalog();
    assert!(
        wait_for(&rx, &mut seen, |seen| {
            seen.iter().any(|event| {
                matches!(
                    event,
                    UiEvent::Catalog(rows)
                        if rows.iter().any(|row| row.instance == "mock" && row.card.id == "mini")
                )
            })
        }),
        "the draft catalog fetch failed: {:?}",
        seen.iter().map(event_kind).collect::<Vec<_>>()
    );
    assert_eq!(acp.session_id(), None, "the anchor session stays hidden");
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
