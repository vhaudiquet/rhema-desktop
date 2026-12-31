//! JetBrains AIR extensions to ACP, negotiated under `_meta.jetbrains.air`.
//!
//! AIR is JetBrains' ACP client. Agents that serve AIR extensions gate
//! every payload on the client declaring `_meta.jetbrains.air` in its
//! `initialize` `clientCapabilities._meta`. This module builds that
//! declaration and parses the agent's response, the same way
//! [`super::connection::rhema_capabilities`] reads `rs.rhema/capabilities`.
//!
//! The wire contract lives in `docs/air-extensions.md` of
//! `agentclientprotocol/claude-agent-acp`. Each extension is experimental.

/// The AIR capabilities Rhema Desktop declares in `initialize`.
///
/// Only extensions the desktop can render are declared. The agent
/// serves an extension only when the client declared it and the agent
/// lists it in its own response.
pub(super) const AIR_CLIENT_CAPABILITIES: &[&str] = &[
    "diffPatch",
    "agentFileChangeReport",
    "recommendedValue",
    "sessionFailure",
];

/// The AIR extensions negotiated for this connection: the intersection
/// of what the desktop declared and what the agent serves. Version
/// mismatch and malformed values mean "not available".
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct AirCapabilities {
    /// The agent sends compact Git patches in diff content blocks.
    pub(super) diff_patch: bool,
    /// The agent sends a changed-file report at the end of each turn.
    pub(super) agent_file_change_report: bool,
    /// Config options carry recommended values in `_meta.jetbrains.air`.
    pub(super) recommended_value: bool,
    /// Warnings and errors arrive as typed transcript records.
    pub(super) session_failure: bool,
}

/// Builds the `_meta.jetbrains.air` object the desktop declares in
/// `initialize.clientCapabilities._meta`.
pub(super) fn air_client_meta() -> serde_json::Map<String, serde_json::Value> {
    let air = serde_json::json!({
        "version": 1,
        "capabilities": AIR_CLIENT_CAPABILITIES,
    });
    serde_json::Map::from_iter([(
        "jetbrains".to_owned(),
        serde_json::json!({ "air": air }),
    )])
}

/// Reads the agent's `_meta.jetbrains.air` from the initialize response.
/// Only capabilities the desktop also declared are enabled.
pub(super) fn air_capabilities(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> AirCapabilities {
    let Some(air) = meta
        .and_then(|meta| meta.get("jetbrains"))
        .and_then(serde_json::Value::as_object)
        .and_then(|jetbrains| jetbrains.get("air"))
        .and_then(serde_json::Value::as_object)
    else {
        return AirCapabilities::default();
    };
    if air.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        return AirCapabilities::default();
    }
    let Some(served) = air
        .get("capabilities")
        .and_then(serde_json::Value::as_array)
    else {
        return AirCapabilities::default();
    };
    let served: std::collections::HashSet<&str> =
        served.iter().filter_map(serde_json::Value::as_str).collect();
    let declared: std::collections::HashSet<&str> =
        AIR_CLIENT_CAPABILITIES.iter().copied().collect();
    let active = |name: &str| served.contains(name) && declared.contains(name);
    AirCapabilities {
        diff_patch: active("diffPatch"),
        agent_file_change_report: active("agentFileChangeReport"),
        recommended_value: active("recommendedValue"),
        session_failure: active("sessionFailure"),
    }
}

/// Reads a `_meta.jetbrains.air` payload key from a tool call, session
/// info update, or other wire object. Returns `None` when the key is
/// absent or the AIR namespace is malformed.
pub(super) fn air_meta<'a>(
    meta: Option<&'a serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> Option<&'a serde_json::Value> {
    meta.and_then(|meta| meta.get("jetbrains"))
        .and_then(serde_json::Value::as_object)
        .and_then(|jetbrains| jetbrains.get("air"))
        .and_then(serde_json::Value::as_object)
        .and_then(|air| air.get(key))
}

// ─── Payload types ────────────────────────────────────────────────────────
//
// Each type mirrors one `_meta.jetbrains.air` key from the wire contract.
// All parsing is defensive: missing, malformed, or wrong-version payloads
// return `None`, the same posture as `rhema_capabilities`.

/// `_meta.jetbrains.air.diffPatch` on a diff content block.
/// Carries a compact Git patch instead of full file snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AirDiffPatch {
    pub(super) text: String,
}

pub(super) fn parse_diff_patch(value: &serde_json::Value) -> Option<AirDiffPatch> {
    let obj = value.as_object()?;
    if obj.get("version")?.as_u64()? != 1 {
        return None;
    }
    if obj.get("format")?.as_str()? != "git_patch" {
        return None;
    }
    let text = obj.get("text")?.as_str()?.to_owned();
    Some(AirDiffPatch { text })
}

/// `_meta.jetbrains.air.commandTitle` on a Bash/PowerShell tool call.
/// The human-readable description of the command.
pub(super) fn parse_command_title(value: &serde_json::Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// `_meta.jetbrains.air.subagent` on an Agent/Task tool call.
/// `true` marks the call as a subagent delegation.
pub(super) fn parse_subagent(value: &serde_json::Value) -> Option<bool> {
    value.as_bool()
}

/// `_meta.jetbrains.air.skill` on a Skill tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AirSkill {
    pub(super) name: String,
    pub(super) path: Option<String>,
}

pub(super) fn parse_skill(value: &serde_json::Value) -> Option<AirSkill> {
    let obj = value.as_object()?;
    let name = obj.get("name")?.as_str()?.to_owned();
    let path = obj
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Some(AirSkill { name, path })
}

/// `_meta.jetbrains.air.mcp` on an MCP tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AirMcp {
    pub(super) server: String,
    pub(super) tool: String,
}

pub(super) fn parse_mcp(value: &serde_json::Value) -> Option<AirMcp> {
    let obj = value.as_object()?;
    let server = obj.get("server")?.as_str()?.to_owned();
    let tool = obj.get("tool")?.as_str()?.to_owned();
    Some(AirMcp { server, tool })
}

/// `_meta.jetbrains.air.agentFileChangeReport` on a session info update.
/// The complete list of files changed during a prompt turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AirFileChangeReport {
    pub(super) files: Vec<String>,
}

pub(super) fn parse_file_change_report(value: &serde_json::Value) -> Option<AirFileChangeReport> {
    let obj = value.as_object()?;
    let files = obj
        .get("files")?
        .as_array()?
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect();
    Some(AirFileChangeReport { files })
}

/// `_meta.jetbrains.air.sessionFailure` on a session info update or
/// prompt response. A typed error or warning transcript record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AirSessionFailure {
    pub(super) severity: String,
    pub(super) message: String,
}

pub(super) fn parse_session_failure(value: &serde_json::Value) -> Option<AirSessionFailure> {
    let obj = value.as_object()?;
    let severity = obj.get("severity")?.as_str()?.to_owned();
    let message = obj.get("message")?.as_str()?.to_owned();
    Some(AirSessionFailure { severity, message })
}

/// `_meta.jetbrains.air.recommendedValue` on a config option value.
/// The agent's recommended value for a model or effort select.
#[allow(dead_code)]
pub(super) fn parse_recommended_value(value: &serde_json::Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_meta_declares_version_and_capabilities() {
        let meta = air_client_meta();
        let air = meta
            .get("jetbrains")
            .and_then(serde_json::Value::as_object)
            .and_then(|j| j.get("air"))
            .and_then(serde_json::Value::as_object)
            .unwrap();
        assert_eq!(air.get("version").and_then(serde_json::Value::as_u64), Some(1));
        let caps: Vec<&str> = air
            .get("capabilities")
            .and_then(serde_json::Value::as_array)
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert_eq!(caps, AIR_CLIENT_CAPABILITIES);
    }

    #[test]
    fn missing_and_malformed_agent_metadata_disables_air() {
        assert_eq!(air_capabilities(None), AirCapabilities::default());
        let meta = |value| {
            serde_json::Map::from_iter([(
                "jetbrains".to_owned(),
                serde_json::json!({ "air": value }),
            )])
        };
        // Wrong version.
        assert_eq!(
            air_capabilities(Some(&meta(serde_json::json!({
                "version": 2,
                "capabilities": ["diffPatch"]
            })))),
            AirCapabilities::default()
        );
        // Not an object.
        assert_eq!(
            air_capabilities(Some(&meta(serde_json::json!("yes")))),
            AirCapabilities::default()
        );
        // No capabilities array.
        assert_eq!(
            air_capabilities(Some(&meta(serde_json::json!({ "version": 1 })))),
            AirCapabilities::default()
        );
    }

    #[test]
    fn only_declared_and_served_capabilities_activate() {
        let meta = serde_json::Map::from_iter([(
            "jetbrains".to_owned(),
            serde_json::json!({
                "air": {
                    "version": 1,
                    "capabilities": [
                        "diffPatch",
                        "agentFileChangeReport",
                        "nativeSubagentSessions",
                        "planFile"
                    ]
                }
            }),
        )]);
        let caps = air_capabilities(Some(&meta));
        // Declared and served.
        assert!(caps.diff_patch);
        assert!(caps.agent_file_change_report);
        // Served but not declared by this desktop.
        assert!(!caps.recommended_value);
        assert!(!caps.session_failure);
    }

    #[test]
    fn air_meta_reads_nested_payload_keys() {
        let meta = serde_json::Map::from_iter([(
            "jetbrains".to_owned(),
            serde_json::json!({
                "air": {
                    "version": 1,
                    "diffPatch": { "version": 1, "format": "git_patch", "text": "..." }
                }
            }),
        )]);
        let patch = air_meta(Some(&meta), "diffPatch").unwrap();
        assert_eq!(
            patch.get("format").and_then(serde_json::Value::as_str),
            Some("git_patch")
        );
        assert!(air_meta(Some(&meta), "nonexistent").is_none());
        assert!(air_meta(None, "diffPatch").is_none());
    }

    #[test]
    fn diff_patch_parses_valid_and_rejects_malformed() {
        let valid = serde_json::json!({
            "version": 1,
            "format": "git_patch",
            "text": "diff --git a/foo b/foo\n"
        });
        let patch = parse_diff_patch(&valid).unwrap();
        assert_eq!(patch.text, "diff --git a/foo b/foo\n");

        // Wrong version.
        assert!(
            parse_diff_patch(&serde_json::json!({
                "version": 2, "format": "git_patch", "text": "..."
            }))
            .is_none()
        );
        // Wrong format.
        assert!(
            parse_diff_patch(&serde_json::json!({
                "version": 1, "format": "unified", "text": "..."
            }))
            .is_none()
        );
        // Missing text.
        assert!(
            parse_diff_patch(&serde_json::json!({
                "version": 1, "format": "git_patch"
            }))
            .is_none()
        );
    }

    #[test]
    fn command_title_reads_string() {
        assert_eq!(
            parse_command_title(&serde_json::json!("Run the tests")),
            Some("Run the tests".to_owned())
        );
        assert!(parse_command_title(&serde_json::json!(42)).is_none());
    }

    #[test]
    fn subagent_reads_bool() {
        assert_eq!(parse_subagent(&serde_json::json!(true)), Some(true));
        assert_eq!(parse_subagent(&serde_json::json!(false)), Some(false));
        assert!(parse_subagent(&serde_json::json!("yes")).is_none());
    }

    #[test]
    fn skill_parses_name_and_optional_path() {
        let with_path = serde_json::json!({"name": "review", "path": "/sk/review/SKILL.md"});
        let skill = parse_skill(&with_path).unwrap();
        assert_eq!(skill.name, "review");
        assert_eq!(skill.path.as_deref(), Some("/sk/review/SKILL.md"));

        let bare = serde_json::json!({"name": "review"});
        let skill = parse_skill(&bare).unwrap();
        assert_eq!(skill.name, "review");
        assert_eq!(skill.path, None);

        assert!(parse_skill(&serde_json::json!({"path": "/x"})).is_none());
    }

    #[test]
    fn mcp_parses_server_and_tool() {
        let value = serde_json::json!({"server": "github", "tool": "create_issue"});
        let mcp = parse_mcp(&value).unwrap();
        assert_eq!(mcp.server, "github");
        assert_eq!(mcp.tool, "create_issue");
        assert!(parse_mcp(&serde_json::json!({"server": "github"})).is_none());
    }

    #[test]
    fn file_change_report_parses_file_list() {
        let value = serde_json::json!({
            "files": ["src/main.rs", "src/lib.rs"]
        });
        let report = parse_file_change_report(&value).unwrap();
        assert_eq!(report.files, vec!["src/main.rs", "src/lib.rs"]);
        assert!(
            parse_file_change_report(&serde_json::json!({"files": "not-an-array"})).is_none()
        );
    }

    #[test]
    fn session_failure_parses_severity_and_message() {
        let value = serde_json::json!({
            "severity": "error",
            "message": "model overloaded"
        });
        let failure = parse_session_failure(&value).unwrap();
        assert_eq!(failure.severity, "error");
        assert_eq!(failure.message, "model overloaded");
        assert!(
            parse_session_failure(&serde_json::json!({"severity": "error"})).is_none()
        );
    }

    #[test]
    fn recommended_value_reads_string() {
        assert_eq!(
            parse_recommended_value(&serde_json::json!("anthropic/claude-sonnet")),
            Some("anthropic/claude-sonnet".to_owned())
        );
        assert!(parse_recommended_value(&serde_json::json!(true)).is_none());
    }
}
