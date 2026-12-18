//! History to display rows: a resumed session rebuilds the transcript
//! from the session's own blocks, tool results joined to their calls
//! by id.

use rhema_core::message::{Content, Message, Role};
use rhema_core::session::Session;

use crate::state::{Row, ToolRow};

/// Builds the display rows a session's history shows.
pub fn rows_from_history(session: &Session) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    // Results the calls are waiting for, by call id.
    let mut results: Vec<(String, String, bool, Option<i32>)> = Vec::new();
    for message in &session.history {
        match message.role {
            Role::User => {
                if let Some(text) = first_text(message) {
                    rows.push(Row::User(text));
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
                            rows.push(Row::Tool(ToolRow {
                                id: call.id.clone(),
                                name: call.name.clone(),
                                args: call.args.to_string(),
                                output: String::new(),
                                output_lines: 0,
                                exit: None,
                                error: false,
                                running: false,
                                expanded: false,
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
                    rows.push(Row::Assistant { text, streaming: false });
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
        if let Some(row) = rows.iter_mut().rev().find_map(|row| match row {
            Row::Tool(tool) if tool.id == id => Some(tool),
            _ => None,
        }) {
            row.output = content;
            row.output_lines = row.output.lines().count();
            row.error = is_error;
            row.exit = code;
            row.running = false;
        }
    }
    // A note the history carries weight: say how much came back.
    if !rows.is_empty() {
        let turns = rows
            .iter()
            .filter(|row| matches!(row, Row::User(_)))
            .count();
        rows.insert(
            0,
            Row::Meta(format!("resumed · {} messages · {} turns", session.history.len(), turns)),
        );
    }
    rows
}

fn first_text(message: &Message) -> Option<String> {
    let mut out = String::new();
    for block in &message.content {
        if let Content::Text(text) = block {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    (!out.trim().is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_core::message::Content;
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
        assert!(matches!(rows[1], Row::User(_)));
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
    fn bash_args_read_as_their_command() {
        let tool = crate::state::ToolRow {
            id: "t".into(),
            name: "bash".into(),
            args: r#"{"command":"ls -la"}"#.into(),
            output: String::new(),
            output_lines: 0,
            exit: None,
            error: false,
            running: false,
            expanded: false,
        };
        assert_eq!(tool.pretty_args(), "ls -la");
        assert_eq!(tool.label(), "ls -la");
    }
}
