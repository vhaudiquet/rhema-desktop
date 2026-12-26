//! Rune panels for Rhema Desktop.
//!
//! The library owns the transcript, composer, sidebar, settings,
//! command palette, and the view state that drives them. A host starts
//! or attaches to a client, constructs [`App`] with [`initial_state`],
//! registers the hooks with Rune, and wraps the elements returned by
//! [`view`] in its own `root()` and window chrome.

#![forbid(unsafe_code)]

mod commands;
mod gallery;
mod icons;
mod images;
mod intents;
mod palette;
mod runtime;
mod settings;
mod slash;
mod state;
mod view;

pub(crate) use rhema_acp_client::{capabilities, mcp, remote};
pub use runtime::{PanelScene, initial_state, on_key, on_network_change, poll, scenes, setup};
pub(crate) use runtime::{
    RemoteProjectAssist, close_remote_project, complete_remote_project, open_new_project,
    open_new_session, open_remote_project, persist_drafts, record_submission,
    remote_project_assist, remote_project_key, save_ui_prefs, set_colors, switch_to_draft,
    switch_to_open_session, toggle_sidebar,
};
pub use state::{App, Cmd, UiEvent, Waker};
pub use view::{
    TITLEBAR_H, WindowEnv, composer_panel, main_panel, sidebar_panel, status_bar_panel,
    titlebar_panel, transcript_panel, view,
};
