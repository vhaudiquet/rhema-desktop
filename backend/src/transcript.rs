//! History to display rows: a resumed session rebuilds the transcript
//! from the session's own blocks, tool results joined to their calls
//! by id.

use std::collections::HashMap;

use rhema_core::message::{Content, Role};
use rhema_core::session::Session;

use crate::state::{Row, ToolRow};

/// Builds the display rows a session's history shows.
#[cfg(feature = "embedded")]
pub fn rows_from_history(session: &Session) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    // The latest tool row for each call id, so results join in O(1).
    let mut tool_rows: HashMap<String, usize> = HashMap::new();
    // Results the calls are waiting for, by call id.
    let mut results: Vec<(String, String, bool, Option<i32>)> = Vec::new();
    for message in &session.history {
        match message.role {
            Role::User => {
                let mut text = String::new();
                let mut images: Vec<crate::state::SentImage> = Vec::new();
                for block in &message.content {
                    match block {
                        Content::Text(part) => {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(part);
                        }
                        Content::Image(image) => {
                            images.push(crate::state::SentImage::pending(
                                image.inline_data().unwrap_or_default().to_owned(),
                            ));
                        }
                        _ => {}
                    }
                }
                if !text.trim().is_empty() || !images.is_empty() {
                    rows.push(Row::User { text, images });
                }
            }
            Role::Assistant => {
                // Blocks render in content order: text before the call
                // that follows it, so a mid-message call does not jump
                // ahead of the words that led there.
                let mut text = String::new();
                for block in &message.content {
                    match block {
                        Content::Text(part) => {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(part);
                        }
                        Content::ToolCall(call) => {
                            if !text.trim().is_empty() {
                                rows.push(Row::Assistant {
                                    text: std::mem::take(&mut text),
                                    streaming: false,
                                });
                            }
                            tool_rows.insert(call.id.clone(), rows.len());
                            rows.push(Row::Tool(ToolRow {
                                id: call.id.clone(),
                                name: call.name.clone(),
                                title: None,
                                args: call.args.to_string(),
                                output: String::new(),
                                exit: None,
                                error: false,
                                running: false,
                            }));
                        }
                        Content::ToolResult(result) => {
                            results.push((
                                result.id.clone(),
                                result.content.clone(),
                                result.is_error,
                                result.code,
                            ));
                        }
                        Content::Image(_) => {}
                        &_ => {}
                    }
                }
                if !text.trim().is_empty() {
                    rows.push(Row::Assistant {
                        text,
                        streaming: false,
                    });
                }
            }
            Role::Tool => {
                for block in &message.content {
                    if let Content::ToolResult(result) = block {
                        results.push((
                            result.id.clone(),
                            result.content.clone(),
                            result.is_error,
                            result.code,
                        ));
                    }
                }
            }
            Role::System => {}
        }
    }
    // Join results to calls.
    for (id, content, is_error, code) in results {
        if let Some(index) = tool_rows.get(&id)
            && let Some(Row::Tool(row)) = rows.get_mut(*index)
        {
            row.output = content;
            row.error = is_error;
            row.exit = code;
            row.running = false;
        }
    }
    // A note the history carries weight: say how much came back.
    if !rows.is_empty() {
        let turns = rows
            .iter()
            .filter(|row| matches!(row, Row::User { .. }))
            .count();
        rows.insert(
            0,
            Row::Meta(format!(
                "resumed · {} messages · {} turns",
                session.history.len(),
                turns
            )),
        );
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_core::message::{Content, Message};
    use rhema_core::tool::{ToolCall, ToolResult};

    fn session(history: Vec<Message>) -> Session {
        Session {
            history,
            driver_state: serde_json::Value::Null,
            cost_usd: 0.0,
            usage_stats: serde_json::Value::Null,
        }
    }

    #[test]
    fn a_session_reads_back_as_rows() {
        let s = session(vec![
            Message::text(Role::User, "fix the test"),
            Message {
                role: Role::Assistant,
                content: vec![
                    Content::Text("running it now".into()),
                    Content::ToolCall(ToolCall {
                        id: "t1".into(),
                        name: "bash".into(),
                        args: serde_json::json!({"command": "cargo test"}),
                        provider_data: serde_json::Value::Null,
                    }),
                ],
                annotations: Default::default(),
            },
            Message {
                role: Role::Tool,
                content: vec![Content::ToolResult(ToolResult {
                    id: "t1".into(),
                    content: "ok".into(),
                    is_error: false,
                    code: Some(0),
                    images: Vec::new(),
                })],
                annotations: Default::default(),
            },
        ]);
        let rows = rows_from_history(&s);
        assert!(matches!(rows[0], Row::Meta(_)), "the resume note leads");
        assert!(matches!(rows[1], Row::User { .. }));
        assert!(matches!(rows[2], Row::Assistant { .. }));
        match &rows[3] {
            Row::Tool(tool) => {
                assert_eq!(tool.name, "bash");
                assert_eq!(tool.output, "ok");
                assert_eq!(tool.exit, Some(0));
                assert!(!tool.running);
            }
            other => panic!("expected a tool row, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_session_reads_back_as_no_rows() {
        assert!(rows_from_history(&session(Vec::new())).is_empty());
    }

    #[test]
    fn an_image_turn_reads_back_with_its_image() {
        let s = session(vec![Message {
            role: Role::User,
            content: vec![
                Content::Text("what is wrong here".into()),
                Content::Image(rhema_core::message::Image::new(
                    rhema_core::message::ImageMediaType::Png,
                    "aWNv",
                )),
            ],
            annotations: Default::default(),
        }]);
        let rows = rows_from_history(&s);
        match &rows[1] {
            Row::User { text, images } => {
                assert_eq!(text, "what is wrong here");
                assert_eq!(images.len(), 1);
            }
            other => panic!("expected a user row, got {other:?}"),
        }
    }

    #[test]
    fn a_generic_tool_reads_as_its_acp_title() {
        let tool = crate::state::ToolRow {
            id: "t".into(),
            name: "tool".into(),
            title: Some("Ran a command 'cargo test'".into()),
            args: String::new(),
            output: String::new(),
            exit: None,
            error: false,
            running: false,
        };
        assert_eq!(tool.label(), "Ran a command 'cargo test'");
    }

    #[test]
    fn bash_args_read_as_their_command() {
        let tool = crate::state::ToolRow {
            id: "t".into(),
            name: "bash".into(),
            title: None,
            args: r#"{"command":"ls -la"}"#.into(),
            output: String::new(),
            exit: None,
            error: false,
            running: false,
        };
        assert_eq!(tool.pretty_args(), "ls -la");
        assert_eq!(tool.label(), "ls -la");
    }

    #[test]
    fn a_long_session_keeps_every_row() {
        let history: Vec<Message> = (0..500)
            .map(|i| Message::text(Role::User, format!("prompt {i}")))
            .collect();
        let rows = rows_from_history(&session(history));
        assert_eq!(rows.len(), 501);
        match &rows[0] {
            Row::Meta(note) => assert!(note.starts_with("resumed"), "unexpected note: {note}"),
            other => panic!("expected the resume note, got {other:?}"),
        }
        match &rows[1] {
            Row::User { text, .. } => assert_eq!(text, "prompt 0"),
            other => panic!("expected the oldest prompt, got {other:?}"),
        }
        match rows.last() {
            Some(Row::User { text, .. }) => assert_eq!(text, "prompt 499"),
            other => panic!("expected the newest prompt, got {other:?}"),
        }
    }
}

#[cfg(all(test, feature = "embedded"))]
mod real_cache_tests {
    use super::*;

    /// A saved session read back through the real loader keeps its
    /// user prompts: the desktop app's own probe session, when present.
    #[test]
    fn a_real_saved_session_keeps_user_rows() {
        let dir = std::env::var("HOME").expect("home") + "/.cache/rhema/sessions";
        let Ok(entries) = walk_json(&dir) else { return };
        let mut checked = 0;
        let mut failures = Vec::new();
        for path in entries {
            let Ok(session) = rhema_host_agent::HostAgent::load_session_from(&path) else {
                continue;
            };
            let rows = rows_from_history(&session);
            checked += 1;
            let users = rows
                .iter()
                .filter(|row| matches!(row, Row::User { .. }))
                .count();
            let expected = session
                .history
                .iter()
                .filter(|m| m.role == Role::User)
                .count();
            if users != expected {
                failures.push(format!(
                    "{}: {} user messages, {} user rows",
                    path.file_name().unwrap().to_string_lossy(),
                    expected,
                    users
                ));
            }
        }
        assert!(checked > 0, "no sessions found in the cache");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Every session JSON under the cache, the per-workspace folders
    /// included.
    fn walk_json(dir: &str) -> std::io::Result<Vec<std::path::PathBuf>> {
        fn rec(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
            for entry in std::fs::read_dir(dir)?.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    rec(&path, out)?;
                } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
                    out.push(path);
                }
            }
            Ok(())
        }
        let mut out = Vec::new();
        rec(std::path::Path::new(dir), &mut out)?;
        Ok(out)
    }
}
