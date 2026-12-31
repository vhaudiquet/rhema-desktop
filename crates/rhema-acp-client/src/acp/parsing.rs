//! Wire parsing helpers: timestamps, live-status metadata, config selects,
//! model cards, and field patches.

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::v2::schema::{
    ContentBlock, Notice, SessionConfigKind, SessionConfigOption, SessionConfigSelect,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionId, ToolCallContent,
};
use rhema_core::request::ThinkingEffort;
use rhema_provider::ModelCard;

use crate::state::{LiveActivity, LiveJob, LiveSubagent};

/// The live-work extension carried by `session/status`. Versioned so a
/// newer agent can add fields without changing what this client reads.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LiveStatusWire {
    #[serde(default)]
    pub(super) version: u64,
    #[serde(default)]
    pub(super) subagents: Vec<LiveSubagentWire>,
    #[serde(default)]
    pub(super) jobs: Vec<LiveJobWire>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LiveSubagentWire {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) phase: String,
    pub(super) age_ms: u64,
    pub(super) context_tokens: Option<u64>,
    pub(super) context_window: Option<u64>,
    pub(super) cost_usd: Option<f64>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LiveJobWire {
    pub(super) id: String,
    pub(super) run_key: Option<String>,
    pub(super) command: String,
    pub(super) status: String,
    pub(super) age_ms: u64,
}

/// Reads the optional Rhema live-work object. Missing, malformed, and
/// newer-version metadata all mean no rows this client can render.
pub(super) fn activity_from_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
    now_ms: u64,
) -> LiveActivity {
    let Some(value) = meta.and_then(|meta| meta.get("rs.rhema/live_status")) else {
        return LiveActivity::default();
    };
    let Ok(wire) = serde_json::from_value::<LiveStatusWire>(value.clone()) else {
        return LiveActivity::default();
    };
    if wire.version != 1 {
        return LiveActivity::default();
    }
    LiveActivity {
        subagents: wire
            .subagents
            .into_iter()
            .filter(|row| !row.id.is_empty())
            .map(|row| LiveSubagent {
                id: row.id,
                name: row.name,
                phase: row.phase,
                started_ms: now_ms.saturating_sub(row.age_ms),
                context_tokens: row.context_tokens,
                context_window: row.context_window,
                cost_usd: row.cost_usd,
            })
            .collect(),
        jobs: wire
            .jobs
            .into_iter()
            .filter(|row| !row.id.is_empty())
            .map(|row| LiveJob {
                id: row.id,
                run_key: row.run_key,
                command: row.command,
                status: row.status,
                started_ms: now_ms.saturating_sub(row.age_ms),
            })
            .collect(),
    }
}

/// Both flat and grouped model selects carry the same option rows.
pub(super) fn select_options(select: &SessionConfigSelect) -> Vec<SessionConfigSelectOption> {
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(rows) => rows.clone(),
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// Builds the picker's card from the agent's option and its Rhema
/// metadata. Unknown capabilities stay unknown; in particular, a model
/// without `rs.rhema/vision` is not declared vision-capable.
pub(super) fn model_card(option: SessionConfigSelectOption) -> (String, String, ModelCard) {
    let value = option.value.0.as_ref().to_owned();
    let (instance, id) = model_parts(&value);
    let meta = option.meta.unwrap_or_default();
    let input_token_limit = meta
        .get("rs.rhema/context_window")
        .and_then(serde_json::Value::as_u64);
    let pricing = match (
        meta.get("rs.rhema/input_usd_per_mtok")
            .and_then(serde_json::Value::as_f64),
        meta.get("rs.rhema/output_usd_per_mtok")
            .and_then(serde_json::Value::as_f64),
    ) {
        (Some(input_per_mtok), Some(output_per_mtok)) => Some(rhema_provider::Pricing {
            input_per_mtok,
            output_per_mtok,
            cached_input_per_mtok: None,
        }),
        _ => None,
    };
    let supports_vision = meta
        .get("rs.rhema/vision")
        .and_then(serde_json::Value::as_bool);
    let card = ModelCard {
        id,
        display_name: option.name,
        description: option.description.unwrap_or_default(),
        input_token_limit,
        output_token_limit: None,
        supports_vision,
        supports_chat: true,
        pricing,
        family: None,
        release_date: None,
        reasoning_levels: Vec::new(),
    };
    (value, instance.unwrap_or_default(), card)
}

pub(crate) fn bare_model(value: &str) -> Option<String> {
    Some(model_parts(value).1)
}

/// Maps the ACP `available_commands` a session response carries into the
/// desktop's rows. `Command` entries become rows with their text-input
/// hint; skill and unknown kinds stay off the list, as the protocol
/// reserves them.
pub(super) fn agent_commands(
    commands: &[agent_client_protocol::v2::schema::AvailableCommand],
) -> Vec<crate::state::AgentCommand> {
    use agent_client_protocol::v2::schema::{AvailableCommand, AvailableCommandInput};
    commands
        .iter()
        .filter_map(|entry| match entry {
            AvailableCommand::Command(command) => Some(crate::state::AgentCommand {
                name: command.name.clone(),
                description: command.description.clone(),
                input: match &command.input {
                    Some(AvailableCommandInput::Text(text)) => Some(text.hint.clone()),
                    _ => None,
                },
            }),
            _ => None,
        })
        .collect()
}

/// Splits an ACP model value at its first slash. Later slashes belong to
/// the model id, as they do for OpenRouter's `vendor/model` ids.
pub(crate) fn model_parts(value: &str) -> (Option<String>, String) {
    let value = value.strip_prefix('/').unwrap_or(value);
    match value.split_once('/') {
        Some((instance, model)) if !instance.is_empty() => {
            (Some(instance.to_owned()), model.to_owned())
        }
        _ => (None, value.to_owned()),
    }
}

pub(super) fn effort_from_options(options: &[SessionConfigOption]) -> ThinkingEffort {
    match select_of(options, "thinking") {
        Some(select) => {
            ThinkingEffort::parse(select.current_value.0.as_ref()).unwrap_or(ThinkingEffort::Medium)
        }
        None => ThinkingEffort::Medium,
    }
}

/// The named thinking levels the session's thinking select advertises,
/// quietest first. Empty when the agent exposes no thinking select or
/// only the provider's default.
pub(super) fn effort_options(options: &[SessionConfigOption]) -> Vec<ThinkingEffort> {
    let Some(select) = select_of(options, "thinking") else {
        return Vec::new();
    };
    let offered: Vec<ThinkingEffort> = select_options(&select)
        .into_iter()
        .filter_map(|option| ThinkingEffort::parse(option.value.0.as_ref()))
        .collect();
    ThinkingEffort::NAMED
        .into_iter()
        .filter(|level| offered.contains(level))
        .collect()
}

/// One config select by its id, cloned.
pub(super) fn select_of(options: &[SessionConfigOption], id: &str) -> Option<SessionConfigSelect> {
    options
        .iter()
        .find(|option| option.config_id.0.as_ref() == id)
        .and_then(|option| match &option.kind {
            SessionConfigKind::Select(select) => Some(select.clone()),
            _ => None,
        })
}

pub(super) fn id_string(id: &SessionId) -> String {
    id.0.as_ref().to_owned()
}

/// Whether a notice carries the agent's automatic card contract. The
/// metadata belongs to the notice, not the session/update envelope.
pub(super) fn is_automatic_notice(notice: &Notice) -> bool {
    let Some(meta) = notice.meta.as_ref() else {
        return false;
    };
    meta.get("rs.rhema/automatic")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        && matches!(
            meta.get("rs.rhema/kind")
                .and_then(serde_json::Value::as_str),
            Some("job" | "subagent")
        )
}

/// The text a message chunk carries.
pub(super) fn text_of(chunk: &agent_client_protocol::v2::schema::ContentChunk) -> String {
    match &chunk.content {
        ContentBlock::Text(text) => text.text.clone(),
        _ => String::new(),
    }
}

/// One tool call update, live or replayed. A pending call opens the
/// row, in-progress content streams into it, the completed update
/// closes it with the full output, the error mark, and the raw
/// arguments the row's title renders from.
#[derive(Debug, Clone)]
pub(super) enum FieldPatch<T> {
    Omitted,
    Clear,
    Value(T),
}

pub(super) fn patch<T>(value: MaybeUndefined<T>) -> FieldPatch<T> {
    match value {
        MaybeUndefined::Undefined => FieldPatch::Omitted,
        MaybeUndefined::Null => FieldPatch::Clear,
        MaybeUndefined::Value(value) => FieldPatch::Value(value),
    }
}

impl<T> FieldPatch<T> {
    pub(super) fn map<U>(self, f: impl FnOnce(T) -> U) -> FieldPatch<U> {
        match self {
            FieldPatch::Omitted => FieldPatch::Omitted,
            FieldPatch::Clear => FieldPatch::Clear,
            FieldPatch::Value(value) => FieldPatch::Value(f(value)),
        }
    }
}

/// The text inside a tool call's content, when it carries any.
pub(super) fn text_content(content: &ToolCallContent) -> Option<String> {
    match content {
        ToolCallContent::Content(content) => match &content.content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// The text inside a tool call's content, including AIR `diffPatch`
/// payloads from diff blocks when the capability is negotiated.
///
/// Standard ACP diff blocks carry structured changes and optional patch
/// text natively; the AIR extension additionally puts a Git patch in
/// `_meta.jetbrains.air.diffPatch` with `oldText`/`newText` as empty
/// placeholders. When `diff_patch` is active, the AIR patch text is
/// the payload to render.
pub(super) fn air_content_text(
    content: &ToolCallContent,
    diff_patch_active: bool,
) -> Option<String> {
    // Standard text content always wins.
    if let Some(text) = text_content(content) {
        return Some(text);
    }
    if !diff_patch_active {
        return None;
    }
    // AIR diffPatch on a diff content block.
    if let ToolCallContent::Diff(diff) = content
        && let Some(meta) = diff.meta.as_ref()
        && let Some(value) = super::air::air_meta(Some(meta), "diffPatch")
        && let Some(patch) = super::air::parse_diff_patch(value)
    {
        return Some(patch.text);
    }
    // Also check the Content wrapper's meta for diffPatch.
    if let ToolCallContent::Content(content) = content
        && let Some(meta) = content.meta.as_ref()
        && let Some(value) = super::air::air_meta(Some(meta), "diffPatch")
        && let Some(patch) = super::air::parse_diff_patch(value)
    {
        return Some(patch.text);
    }
    None
}

/// Builds a display badge from a tool call's AIR metadata: subagent
/// delegation, skill invocation, or MCP server/tool target. Returns
/// `None` when no AIR metadata is present. The badge is appended to
/// the tool call title so it surfaces without struct changes.
pub(super) fn air_tool_badge(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    if let Some(value) = super::air::air_meta(meta, "subagent")
        && super::air::parse_subagent(value) == Some(true)
    {
        parts.push("· subagent".to_owned());
    }
    if let Some(value) = super::air::air_meta(meta, "skill")
        && let Some(skill) = super::air::parse_skill(value)
    {
        parts.push(format!("· skill: {}", skill.name));
    }
    if let Some(value) = super::air::air_meta(meta, "mcp")
        && let Some(mcp) = super::air::parse_mcp(value)
    {
        parts.push(format!("· {}/{}", mcp.server, mcp.tool));
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// The exit code a tool call's raw output carries, the shell's
/// `{ "exitCode": n }`.
pub(super) fn exit_code(raw_output: Option<&serde_json::Value>) -> Option<i32> {
    raw_output?
        .get("exitCode")
        .and_then(serde_json::Value::as_i64)
        .and_then(|code| i32::try_from(code).ok())
}

/// Turns `Option<T>` from a `MaybeUndefined` field.
pub(super) fn into_value<T>(value: MaybeUndefined<T>) -> Option<T> {
    match value {
        MaybeUndefined::Value(value) => Some(value),
        _ => None,
    }
}

/// Parses the agent's `updated_at` stamps (`2026-12-19T18:49:16.452Z`)
/// to milliseconds since the epoch. Offsets parse; the stamp reads as
/// UTC and the shift applies, so the sidebar's "2h ago" is right
/// whatever zone the agent stamped in.
pub(super) fn rfc3339_to_ms(stamp: &str) -> Option<u64> {
    let (date, rest) = stamp.split_once(['T', ' '])?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    let (time, offset) = if let Some((time, offset)) = rest.split_once('+') {
        (time, Some((false, offset)))
    } else if let Some((time, offset)) = rest.split_once('-') {
        (time, Some((true, offset)))
    } else {
        (rest.trim_end_matches('Z'), None)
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
pub(super) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_pos = i64::from((month + 9) % 12);
    let day_of_year = (153 * month_pos + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
