//! Rebuilds transcript rows while `session/resume` replays a saved journal.

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::v2::schema::{ContentBlock, ToolCallStatus};

use crate::state::{Row, ToolRow};

use super::parsing::{FieldPatch, exit_code};
use super::state::{Core, Shared};

/// Finds or opens the row for one protocol message id. A repeated id
/// appends to its own row; a new id never merges into a same-role neighbor.
pub(super) fn replay_row(core: &mut Core, id: &str, user: bool) -> Option<usize> {
    if let Some(&index) = core.replay_messages.get(id) {
        let matches = core
            .replay
            .as_ref()
            .and_then(|rows| rows.get(index))
            .is_some_and(|row| {
                matches!(
                    (user, row),
                    (true, Row::User { .. }) | (false, Row::Assistant { .. })
                )
            });
        if matches {
            return Some(index);
        }
    }
    let rows = core.replay.as_mut()?;
    let index = rows.len();
    rows.push(if user {
        Row::User {
            text: String::new(),
            images: Vec::new(),
            files: Vec::new(),
        }
    } else {
        Row::Assistant {
            text: String::new(),
            streaming: false,
        }
    });
    core.replay_messages.insert(id.to_owned(), index);
    Some(index)
}

/// Applies one streamed content chunk. Text deltas concatenate byte for
/// byte, including whitespace-only deltas; the protocol supplies no newline.
pub(super) fn replay_chunk(
    shared: &Shared,
    user: bool,
    chunk: agent_client_protocol::v2::schema::ContentChunk,
) {
    let id = chunk.message_id.0.as_ref().to_owned();
    let mut core = shared.core();
    if core.replay.is_none() {
        return;
    }
    match chunk.content {
        ContentBlock::Text(text) if !text.text.is_empty() => {
            let Some(index) = replay_row(&mut core, &id, user) else {
                return;
            };
            let Some(rows) = core.replay.as_mut() else {
                return;
            };
            match &mut rows[index] {
                Row::User { text: last, .. } if user => last.push_str(&text.text),
                Row::Assistant { text: last, .. } if !user => last.push_str(&text.text),
                _ => {}
            }
        }
        ContentBlock::Image(image) if user && !image.data.is_empty() => {
            let Some(index) = replay_row(&mut core, &id, true) else {
                return;
            };
            let Some(rows) = core.replay.as_mut() else {
                return;
            };
            if let Row::User { images, .. } = &mut rows[index] {
                images.push(crate::state::SentImage::pending(image.data));
            }
        }
        _ => {}
    }
}

/// Applies a user-message upsert from the journal. Live echoes stay hidden
/// because the composer drew those bubbles; replay needs them to reconstruct
/// prompts submitted while an earlier window was detached.
pub(super) fn replay_user_message(
    shared: &Shared,
    message: agent_client_protocol::v2::schema::UserMessage,
) {
    let id = message.message_id.0.as_ref().to_owned();
    let mut core = shared.core();
    if core.replay.is_none() {
        return;
    }
    if !core.replay_messages.contains_key(&id) {
        core.replay_accepted = core.replay_accepted.saturating_add(1);
    }
    let content = match message.content {
        MaybeUndefined::Undefined => None,
        MaybeUndefined::Null => Some((String::new(), Vec::new())),
        MaybeUndefined::Value(blocks) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for block in blocks {
                match block {
                    ContentBlock::Text(text) => texts.push(text.text),
                    ContentBlock::Image(image) if !image.data.is_empty() => {
                        images.push(crate::state::SentImage::pending(image.data));
                    }
                    _ => {}
                }
            }
            Some((texts.join("\n"), images))
        }
    };
    let Some(index) = replay_row(&mut core, &id, true) else {
        return;
    };
    if let Some((text, images)) = content {
        let Some(rows) = core.replay.as_mut() else {
            return;
        };
        rows[index] = Row::User {
            text,
            images,
            files: Vec::new(),
        };
    }
}

/// Fills the replay buffer's tool row: a pending call opens it (the
/// replay announces calls before their results), later updates patch it.
#[allow(clippy::too_many_arguments)]
pub(super) fn replay_tool(
    shared: &Shared,
    id: &str,
    name: FieldPatch<String>,
    title: FieldPatch<String>,
    status: Option<ToolCallStatus>,
    content: FieldPatch<Vec<String>>,
    raw_input: FieldPatch<serde_json::Value>,
    raw_output: FieldPatch<serde_json::Value>,
) {
    let mut core = shared.core();
    let Core {
        replay,
        replay_tools,
        ..
    } = &mut *core;
    let Some(rows) = replay.as_mut() else {
        return;
    };
    let existing = replay_tools
        .get(id)
        .copied()
        .and_then(|index| match rows.get_mut(index) {
            Some(Row::Tool(row)) if row.id == id => Some(row),
            _ => None,
        });
    let row = match existing {
        Some(row) => row,
        None => {
            let index = rows.len();
            rows.push(Row::Tool(ToolRow {
                id: id.to_owned(),
                name: match &name {
                    FieldPatch::Value(name) if !name.trim().is_empty() => name.clone(),
                    _ => "tool".to_owned(),
                },
                title: match &title {
                    FieldPatch::Value(title) if !title.trim().is_empty() => Some(title.clone()),
                    _ => None,
                },
                args: String::new(),
                output: String::new(),
                exit: None,
                error: false,
                running: false,
            }));
            replay_tools.insert(id.to_owned(), index);
            let Some(Row::Tool(row)) = rows.last_mut() else {
                return;
            };
            row
        }
    };
    match &name {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.name = "tool".to_owned(),
        FieldPatch::Value(name) if !name.trim().is_empty() => row.name = name.clone(),
        FieldPatch::Value(_) => {}
    }
    match &title {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.title = None,
        FieldPatch::Value(title) if title.trim().is_empty() => row.title = None,
        FieldPatch::Value(title) => row.title = Some(title.clone()),
    }
    match &raw_input {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.args.clear(),
        FieldPatch::Value(value) => row.args = value.to_string(),
    }
    match &raw_output {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.exit = None,
        FieldPatch::Value(value) => row.exit = exit_code(Some(value)),
    }
    match content {
        FieldPatch::Omitted => {}
        FieldPatch::Clear => row.output.clear(),
        FieldPatch::Value(chunks) => row.output = chunks.join("\n"),
    }
    if let Some(ToolCallStatus::Completed | ToolCallStatus::Failed) = status {
        row.error = matches!(status, Some(ToolCallStatus::Failed));
    }
}
