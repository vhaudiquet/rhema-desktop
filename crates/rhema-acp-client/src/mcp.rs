//! The desktop's MCP settings request and its JSON representation.
//! The agent owns the file and the live session; this module only
//! defines the vendor request both sides speak.

use std::collections::{BTreeMap, BTreeSet};

use agent_client_protocol::{
    Error, JsonRpcMessage, JsonRpcRequest, JsonRpcResponse, UntypedMessage,
};
use serde::{Deserialize, Serialize};

pub const METHOD: &str = "_rs.rhema/mcp";

/// One MCP server as stored in Rhema's shared `mcp/config.json`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ServerEntry {
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for ServerEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerEntry")
            .field("description", &self.description)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("url", &self.url)
            .field("env", &redacted_keys(&self.env))
            .field("headers", &redacted_keys(&self.headers))
            .finish()
    }
}

fn redacted_keys(values: &BTreeMap<String, String>) -> BTreeMap<&str, &str> {
    values
        .keys()
        .map(|key| (key.as_str(), "<redacted>"))
        .collect()
}

/// The action that produced an MCP response, so a slow list cannot
/// close or fail an unrelated add form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    List,
    Put,
    Remove,
    SetDisabled,
}

/// A settings change. List returns the current snapshot; the other
/// actions apply one change and return the new snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    List,
    Put { name: String, entry: ServerEntry },
    Remove { name: String },
    SetDisabled { name: String, disabled: bool },
}

impl Command {
    pub fn action(&self) -> Action {
        match self {
            Self::List => Action::List,
            Self::Put { .. } => Action::Put,
            Self::Remove { .. } => Action::Remove,
            Self::SetDisabled { .. } => Action::SetDisabled,
        }
    }
}

/// The agent's current MCP settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Snapshot {
    pub servers: BTreeMap<String, ServerEntry>,
    pub disabled: BTreeSet<String>,
    pub notices: Vec<String>,
    pub prompt: Option<String>,
}

/// The vendor request. The desktop fills `session_id` from its live
/// connection immediately before sending it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub session_id: String,
    #[serde(flatten)]
    pub command: Command,
}

impl JsonRpcMessage for Request {
    fn matches_method(method: &str) -> bool {
        method == METHOD
    }

    fn method(&self) -> &'static str {
        METHOD
    }

    fn to_untyped_message(&self) -> Result<UntypedMessage, Error> {
        UntypedMessage::new(METHOD, self)
    }

    fn parse_message(method: &str, params: &serde_json::Value) -> Result<Self, Error> {
        if !Self::matches_method(method) {
            return Err(Error::method_not_found());
        }
        agent_client_protocol::util::json_cast_params(params)
    }
}

impl JsonRpcRequest for Request {
    type Response = Snapshot;
}

impl JsonRpcResponse for Snapshot {
    fn into_json(self, _method: &str) -> Result<serde_json::Value, Error> {
        serde_json::to_value(self).map_err(Error::into_internal_error)
    }

    fn from_json(_method: &str, value: serde_json::Value) -> Result<Self, Error> {
        agent_client_protocol::util::json_cast(&value)
    }
}

/// Parses newline-separated `KEY=VALUE` lines from the settings form.
pub fn parse_map(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (index, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("line {} needs KEY=VALUE", index + 1));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("line {} has an empty key", index + 1));
        }
        map.insert(key.to_owned(), value.to_owned());
    }
    Ok(map)
}

/// Splits a command line into argv without invoking a shell.
pub fn parse_command(raw: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if matches!(ch, '\'' | '"') {
            if quote == Some(ch) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(ch);
            } else {
                word.push(ch);
            }
            continue;
        }
        if ch.is_whitespace() && quote.is_none() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        word.push(ch);
    }
    if escaped || quote.is_some() {
        return Err("the command has an unfinished quote or escape".to_owned());
    }
    if !word.is_empty() {
        words.push(word);
    }
    if words.is_empty() {
        return Err("enter the server command".to_owned());
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_the_vendor_method_and_camel_case_session() {
        let request = Request {
            session_id: "session-1".to_owned(),
            command: Command::SetDisabled {
                name: "jira".to_owned(),
                disabled: true,
            },
        };
        let message = request.to_untyped_message().unwrap();
        assert_eq!(message.method(), "_rs.rhema/mcp");
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["sessionId"], "session-1");
        assert_eq!(value["action"], "set_disabled");
        assert_eq!(value["disabled"], true);
    }

    #[test]
    fn debug_redacts_environment_and_header_values() {
        let entry = ServerEntry {
            env: BTreeMap::from([("TOKEN".to_owned(), "environment-secret".to_owned())]),
            headers: BTreeMap::from([("Authorization".to_owned(), "header-secret".to_owned())]),
            ..ServerEntry::default()
        };
        let debug = format!("{entry:?}");
        assert!(debug.contains("TOKEN"));
        assert!(debug.contains("Authorization"));
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("environment-secret"));
        assert!(!debug.contains("header-secret"));
    }

    #[test]
    fn form_parsers_keep_values_and_reject_bad_lines() {
        let map = parse_map("TOKEN=a=b\nEMPTY=\n").unwrap();
        assert_eq!(map["TOKEN"], "a=b");
        assert_eq!(map["EMPTY"], "");
        assert!(parse_map("TOKEN").is_err());
        assert_eq!(
            parse_command("npx -y '@scope/server' \"two words\"").unwrap(),
            ["npx", "-y", "@scope/server", "two words"]
        );
        assert!(parse_command("npx 'unfinished").is_err());
    }
}
