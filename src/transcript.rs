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
