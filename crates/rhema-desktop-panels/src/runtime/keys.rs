//! Global keyboard shortcuts.

use super::*;

/// Global keys: esc cancels a running turn, Ctrl+N a new conversation,
/// Ctrl+, opens settings, Ctrl+B the sidebar, Ctrl+K the command palette.
pub fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let settings_subfolders = s.settings.add.is_some()
        || s.settings.mcp_add.is_some()
        || s.settings.sandbox_add.is_some()
        || s.settings.websearch_add.is_some()
        || s.settings.decision_add.is_some()
        || s.settings.environment_add.is_some()
        || s.settings.profile_add.is_some();
    match ev.key {
        // `/` and Cmd+/ move keyboard focus to the settings search field
        // while no overlay form or text field is taking the keys.
        Key::Text(ref text)
            if text == "/"
                && s.settings_open
                && !s.palette.open
                && !settings_subfolders
                && !tx.text_focused() =>
        {
            tx.focus("settings-search", true);
            true
        }
        Key::Command('/') if s.settings_open && !s.palette.open && !settings_subfolders => {
            tx.focus("settings-search", true);
            true
        }
        Key::Escape if s.palette.open => {
            s.palette.close();
            true
        }
        Key::Escape if s.renaming_session.is_some() => {
            s.cancel_session_rename();
            true
        }
        Key::Escape if s.turn_pending() => {
            if let Some(cancel) = s.cancel.clone() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::view::cancel(s);
            true
        }
        Key::Command('k') => {
            s.palette.toggle();
            if s.palette.open {
                s.picker.open = false;
                s.effort_picker = false;
                s.workspace_picker.open = false;
                s.environment_picker = false;
                s.session_menu = None;
                s.new_session_menu = false;
            }
            true
        }
        Key::Command('n') => {
            open_new_session(s, None);
            true
        }
        Key::Command(',') => {
            if s.settings_open {
                crate::settings::close_settings(s);
            } else {
                s.settings_open = true;
            }
            true
        }
        Key::Command('b') => {
            toggle_sidebar(s);
            true
        }
        _ => false,
    }
}
