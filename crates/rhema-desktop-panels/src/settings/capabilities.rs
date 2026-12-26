//! Shared capability pane helpers and the choices the backend accepts.

use super::*;

// --- Capabilities --------------------------------------------------------

/// The active environment's cached capabilities snapshot: refreshed
/// from the local config on boot and after each saved change, or carried
/// by a remote broker's state snapshot.
pub(super) fn capabilities_snapshot(s: &App) -> Option<crate::capabilities::Snapshot> {
    s.capabilities.clone()
}

/// Sends one capability change to the worker. False when the channel
/// is closed.
pub(super) fn send_capability(s: &mut App, command: crate::capabilities::Command) -> bool {
    s.cmds
        .send(crate::state::Cmd::Capabilities(command))
        .is_ok()
}

pub(super) fn capabilities_unavailable(s: &App, t: &Theme) -> El {
    let message = if s.backend.is_none() {
        "Connect to this environment to load its capability settings."
    } else {
        "This broker predates capability settings. Update the remote rhema-desktop broker to manage them here."
    };
    empty_note(message, t)
}

pub(super) fn capability_pane(key: &'static str, fixed: El, body: El) -> El {
    col()
        .key(key)
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

pub(super) const SANDBOX_CHOICES: &[(&str, &str)] = &[
    ("Bubblewrap", "bwrap"),
    ("Docker", "docker"),
    ("LXD", "lxd"),
    ("SSH", "ssh"),
    ("Ecrou", "ecrou"),
];

pub(super) const WEBSEARCH_CHOICES: &[(&str, &str)] = &[
    ("Brave", "brave"),
    ("Exa", "exa"),
    ("Tavily", "tavily"),
    ("OpenCode", "opencode"),
    ("SearXNG", "searxng"),
];

pub(super) const DECISION_CHOICES: &[(&str, &str)] = &[
    ("Jev", "jev"),
    ("Clef", "clef"),
    ("OpenRouter", "openrouter"),
    ("OpenCode", "opencode"),
];

pub(super) fn choice_index(choices: &[(&'static str, &'static str)], value: &str) -> usize {
    choices
        .iter()
        .position(|(_, known)| *known == value)
        .unwrap_or(0)
}

pub(super) fn bwrap_posture_detail(host: Option<&str>, network: Option<bool>) -> String {
    let host = match host.unwrap_or("ro") {
        "none" => "system files only",
        "rw" => "read-write host",
        _ => "read-only host",
    };
    let network = if network.unwrap_or(true) {
        "network"
    } else {
        "no network"
    };
    format!("{host} · {network}")
}
