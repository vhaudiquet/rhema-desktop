//! The command palette: every window action behind one filterable list,
//! opened with Cmd+K on macOS and Ctrl+K on Windows and Linux.

use std::path::PathBuf;

use rune::tok::{radius, space, type_};
use rune::{Color, El, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Dialog, Kit, TextInput};

use crate::icons;
use crate::palette::{Appearance, Palette, Theme};
use crate::state::{App, CatalogState, SettingsSection};

/// One action the palette can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    NewSession,
    ToggleSidebar,
    OpenSettings,
    OpenSettingsSection(SettingsSection),
    CancelTurn,
    RefreshConnection,
    AttachImages,
    SwitchModel,
    SetEffort(rhema_core::request::ThinkingEffort),
    SetAppearance(Appearance),
    SetColors(Palette),
    OpenWorkspace(PathBuf),
    OpenNewProject,
    OpenSession { key: String, path: PathBuf },
}

/// One palette entry: what it reads as, how it searches, and what it runs.
#[derive(Clone)]
pub struct Command {
    pub group: &'static str,
    pub label: String,
    pub keywords: &'static str,
    pub icon: &'static rune::Icon,
    pub shortcut: Option<String>,
    pub hint: Option<String>,
    pub checked: bool,
    pub action: Action,
}

/// The shortcut's platform label: "⌘N" on macOS, "Ctrl+N" elsewhere.
fn shortcut(chord: &str) -> Option<String> {
    rune::Chord::parse(chord).ok().map(|chord| chord.label())
}

/// Every command the window offers right now, in display order.
pub fn commands(s: &App) -> Vec<Command> {
    let mut out = Vec::new();
    out.push(Command {
        group: "Session",
        label: "New conversation".into(),
        keywords: "new session chat start",
        icon: &icons::PLUS,
        shortcut: shortcut("mod+n"),
        hint: None,
        checked: false,
        action: Action::NewSession,
    });
    if s.turn_pending() {
        out.push(Command {
            group: "Session",
            label: "Cancel running turn".into(),
            keywords: "stop abort interrupt esc",
            icon: &icons::CIRCLE_X,
            shortcut: shortcut("escape"),
            hint: None,
            checked: false,
            action: Action::CancelTurn,
        });
    }
    out.push(Command {
        group: "Session",
        label: "Attach images…".into(),
        keywords: "attach image file paperclip upload",
        icon: &icons::PAPERCLIP,
        shortcut: None,
        hint: None,
        checked: false,
        action: Action::AttachImages,
    });
    if s.active_environment().is_some() && !s.environment_connecting {
        out.push(Command {
            group: "Connection",
            label: "Refresh connection".into(),
            keywords: "reconnect remote ssh retry",
            icon: &icons::REFRESH_CW,
            shortcut: None,
            hint: None,
            checked: false,
            action: Action::RefreshConnection,
        });
    }
    out.push(Command {
        group: "View",
        label: "Toggle session sidebar".into(),
        keywords: "sidebar panel hide show",
        icon: &icons::PANEL_LEFT,
        shortcut: shortcut("mod+b"),
        hint: None,
        checked: false,
        action: Action::ToggleSidebar,
    });
    out.push(Command {
        group: "Model",
        label: "Switch model…".into(),
        keywords: "model provider catalog pick",
        icon: crate::view::active_provider_icon(s),
        shortcut: None,
        hint: None,
        checked: false,
        action: Action::SwitchModel,
    });
    if s.backend.is_some() {
        for effort in crate::view::effort_levels(s) {
            let word = crate::view::effort_word(effort).unwrap_or("Default");
            out.push(Command {
                group: "Model",
                label: format!("Thinking effort: {word}"),
                keywords: "thinking effort reasoning level",
                icon: &icons::LIGHTBULB,
                shortcut: None,
                hint: None,
                checked: s.thinking == effort,
                action: Action::SetEffort(effort),
            });
        }
    }
    for (choice, label, glyph) in [
        (Appearance::Dark, "Use dark theme", &icons::MOON),
        (Appearance::Light, "Use light theme", &icons::SUN),
    ] {
        out.push(Command {
            group: "Appearance",
            label: label.into(),
            keywords: "theme appearance dark light mode",
            icon: glyph,
            shortcut: None,
            hint: None,
            checked: s.appearance == choice,
            action: Action::SetAppearance(choice),
        });
    }
    for palette in Palette::ALL {
        out.push(Command {
            group: "Appearance",
            label: format!("Use {} colors", palette.label()),
            keywords: "colors theme palette appearance",
            icon: &icons::PALETTE,
            shortcut: None,
            hint: None,
            checked: s.colors == *palette,
            action: Action::SetColors(*palette),
        });
    }
    out.push(Command {
        group: "Settings",
        label: "Open settings".into(),
        keywords: "preferences config settings",
        icon: &icons::SETTINGS,
        shortcut: shortcut("mod+,"),
        hint: None,
        checked: false,
        action: Action::OpenSettings,
    });
    for section in SettingsSection::ALL {
        out.push(Command {
            group: "Settings",
            label: section.label().to_owned(),
            keywords: "settings page open",
            icon: section_icon(*section),
            shortcut: None,
            hint: None,
            checked: false,
            action: Action::OpenSettingsSection(*section),
        });
    }
    let sessions = s.sidebar_sessions();
    for option in
        crate::view::workspace_options(&sessions, &s.cfg.workspace, s.workspace_home.as_deref())
    {
        let current = option.workspace == s.cfg.workspace;
        let count = match option.sessions {
            0 => "no sessions".to_owned(),
            1 => "1 session".to_owned(),
            n => format!("{n} sessions"),
        };
        out.push(Command {
            group: "Projects",
            label: format!("Open project {}", option.label),
            keywords: "project workspace switch folder",
            icon: if current {
                &icons::FOLDER_OPEN
            } else {
                &icons::FOLDER
            },
            shortcut: None,
            hint: Some(count),
            checked: current,
            action: Action::OpenWorkspace(option.workspace),
        });
    }
    out.push(Command {
        group: "Projects",
        label: "Open a new project".into(),
        keywords: "project workspace open folder pick",
        icon: &icons::FOLDER_PLUS,
        shortcut: None,
        hint: None,
        checked: false,
        action: Action::OpenNewProject,
    });
    for row in &sessions {
        let key = row.path.to_string_lossy().into_owned();
        let default_title = crate::view::one_line(&row.title);
        let title = crate::view::one_line(s.session_title(&key, &default_title));
        let label = if title.is_empty() {
            "Untitled session".to_owned()
        } else {
            title
        };
        let workspace =
            crate::view::workspace_label(row.workspace.as_deref(), s.workspace_home.as_deref());
        let active = row.active || s.active_session.as_deref() == Some(key.as_str());
        out.push(Command {
            group: "Sessions",
            label,
            keywords: "session resume open conversation history",
            icon: &icons::MESSAGE_SQUARE,
            shortcut: None,
            hint: Some(workspace),
            checked: active,
            action: Action::OpenSession {
                key,
                path: row.path.clone(),
            },
        });
    }
    out
}

fn section_icon(section: SettingsSection) -> &'static rune::Icon {
    match section {
        SettingsSection::Environments => &icons::GLOBE,
        SettingsSection::Profiles => &icons::BOT,
        SettingsSection::Providers => &icons::CPU,
        SettingsSection::Models => &icons::LIGHTBULB,
        SettingsSection::Sandbox => &icons::PC_CASE,
        SettingsSection::Skills => &icons::FILE_TEXT,
        SettingsSection::Subagents => &icons::BOT,
        SettingsSection::Mcp => &icons::SQUARE_TERMINAL,
        SettingsSection::WebSearch => &icons::SEARCH,
        SettingsSection::Decision => &icons::BRAIN,
        SettingsSection::Appearance => &icons::SUN,
        SettingsSection::About => &icons::FILE_TEXT,
    }
}

/// Whether a command matches every term in `needle`, case-insensitively.
fn matches(command: &Command, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let hint = command.hint.as_deref().unwrap_or("");
    let haystack = format!(
        "{} {} {} {hint}",
        command.group, command.label, command.keywords
    )
    .to_lowercase();
    needle
        .split_whitespace()
        .all(|term| haystack.contains(term))
}

/// The commands matching the palette's current filter.
pub fn filtered(s: &App) -> Vec<Command> {
    let needle = s.palette.filter.text.trim().to_lowercase();
    commands(s)
        .into_iter()
        .filter(|command| matches(command, &needle))
        .collect()
}

/// The next highlighted row, wrapping at both ends.
fn step_selection(active: usize, len: usize, down: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let active = active.min(len - 1);
    if down {
        (active + 1) % len
    } else {
        (active + len - 1) % len
    }
}

fn step(s: &mut App, down: bool, tx: &mut Tx) {
    let len = filtered(s).len();
    let active = step_selection(s.palette.active, len, down);
    s.palette.active = active;
    if len > 0 {
        tx.scroll_into_view(format!("command-row-{active}"));
    }
}

fn run_active(s: &mut App, tx: &mut Tx) {
    let list = filtered(s);
    let Some(command) = list.get(s.palette.active.min(list.len().saturating_sub(1))) else {
        return;
    };
    let action = command.action.clone();
    run(s, action, tx);
}

/// Runs one command and closes the palette.
pub fn run(s: &mut App, action: Action, tx: &mut Tx) {
    s.palette.close();
    match action {
        Action::NewSession => {
            crate::open_new_session(s, None);
        }
        Action::ToggleSidebar => {
            s.sidebar_open = !s.sidebar_open;
            if !s.sidebar_open {
                s.session_menu = None;
                s.new_session_menu = false;
            }
            s.prefs.sidebar_open = Some(s.sidebar_open);
            crate::save_ui_prefs(s);
        }
        Action::OpenSettings => {
            s.settings_open = true;
        }
        Action::OpenSettingsSection(section) => crate::settings::open_section(s, section),
        Action::CancelTurn => {
            if let Some(cancel) = s.cancel.clone() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::view::cancel(s);
        }
        Action::RefreshConnection => s.refresh_connection(),
        Action::AttachImages => crate::view::pick_images(s, tx),
        Action::SwitchModel => switch_model(s),
        Action::SetEffort(effort) => crate::view::select_effort(s, effort),
        Action::SetAppearance(choice) => set_appearance(s, choice),
        Action::SetColors(choice) => crate::set_colors(s, choice),
        Action::OpenWorkspace(workspace) => s.open_workspace(&workspace),
        Action::OpenNewProject => crate::open_new_project(s, tx),
        Action::OpenSession { key, path } => {
            if s.multi_session && s.is_session_open(&key) {
                crate::switch_to_open_session(s, &key);
            } else if !s.loading_session {
                s.loading_session = true;
                s.loading_session_target = Some(key);
                let _ = s.cmds.send(crate::state::Cmd::Resume(path));
            }
        }
    }
}

/// Opens the model picker on favorites, or the Providers page when no
/// agent is connected yet.
pub(crate) fn switch_model(s: &mut App) {
    s.effort_picker = false;
    if s.backend.is_some() {
        s.picker.open_favorites();
        if matches!(s.catalog, CatalogState::Idle | CatalogState::Failed(_)) {
            s.catalog = CatalogState::Fetching;
        }
        s.cmds.send(crate::state::Cmd::FetchCatalog).ok();
    } else {
        s.settings_open = true;
        s.settings.section = SettingsSection::Providers;
    }
}

/// Switches the theme and saves the choice beside the config.
fn set_appearance(s: &mut App, choice: Appearance) {
    if s.appearance == choice {
        return;
    }
    s.appearance = choice;
    let mut prefs = s.prefs.clone();
    prefs.appearance = Some(choice);
    s.prefs = prefs;
    crate::save_ui_prefs(s);
}

/// The palette's keys while its search field is focused.
fn palette_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match &ev.key {
        Key::Escape | Key::Command('k') => {
            s.palette.close();
            true
        }
        Key::Up => {
            step(s, false, tx);
            true
        }
        Key::Down => {
            step(s, true, tx);
            true
        }
        Key::Enter => {
            run_active(s, tx);
            true
        }
        _ => false,
    }
}

/// Builds the command palette into `layer`.
pub fn palette(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    if !s.palette.open {
        return;
    }
    let list = filtered(s);
    let active = if list.is_empty() {
        0
    } else {
        s.palette.active.min(list.len() - 1)
    };
    let search = TextInput::new(&s.palette.filter)
        .label("Search commands")
        .placeholder("Type a command…")
        .leading_icon(&icons::SEARCH)
        .leading_icon_size(16.0)
        .text_style(TextStyle {
            size: 15.0,
            line_height: 24.0,
            ..type_::BODY
        })
        .height(46.0)
        .width(None)
        .plain()
        .autofocus()
        .on_edit(|s: &mut App| &mut s.palette.filter)
        .on_change(|s: &mut App, tx: &mut Tx| {
            s.palette.active = 0;
            tx.scroll_to_instant("command-palette-list", 0.0, 0.0);
        })
        .on_key(palette_key)
        .build(k)
        .key("command-palette-input");

    let mut rows: Vec<El> = Vec::new();
    let mut group = "";
    for (index, command) in list.iter().enumerate() {
        if command.group != group {
            group = command.group;
            rows.push(
                text(group)
                    .key(format!("command-group-{index}"))
                    .font(type_::SECTION)
                    .color(t.text3)
                    .px(space::S2)
                    .pt(space::S2)
                    .pb(2.0),
            );
        }
        rows.push(command_row(t, command, index, index == active));
    }
    if list.is_empty() {
        rows.push(
            text("No commands match")
                .font(type_::LABEL)
                .color(t.text3)
                .padding(space::S3),
        );
    }

    let body = col()
        .key("command-palette-body")
        .w_full()
        .h_full()
        .child(
            row()
                .key("command-palette-search")
                .w_full()
                .px(space::S3)
                .pt(space::S3)
                .pb(space::S2)
                .child(search),
        )
        .child(
            el().key("command-palette-divider")
                .w_full()
                .h(1.0)
                .fill(t.border),
        )
        .child(
            col()
                .key("command-palette-list")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(space::S2)
                .py(space::S2)
                .gap(2.0)
                .scroll(ScrollSpec::default())
                .children(rows),
        )
        .child(
            row()
                .key("command-palette-footer")
                .w_full()
                .h(30.0)
                .px(space::S3)
                .gap(space::S3)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
                .child(text("Up/Down navigate").font(type_::SECTION).color(t.text3))
                .child(text("Enter run").font(type_::SECTION).color(t.text3))
                .child(text("Esc close").font(type_::SECTION).color(t.text3)),
        );

    Dialog::new("command-palette", "Command palette")
        .open(true)
        .header(false)
        .modal(true)
        .click_outside(true)
        .width(600.0)
        .height(460.0)
        .movable([0.0, -90.0], |_: &mut App, _| {})
        .body_padded(false)
        .on_close(|s: &mut App| s.palette.close())
        .child(body)
        .build(k, layer);
}

fn command_row(t: &Theme, command: &Command, index: usize, selected: bool) -> El {
    let action = command.action.clone();
    let mut row = row()
        .key(format!("command-row-{index}"))
        .role("button")
        .label(command.label.clone())
        .checked(command.checked)
        .w_full()
        .h(34.0)
        .px(space::S2)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .fill(if selected {
            t.accent.alpha(0.12)
        } else {
            Color::TRANSPARENT
        })
        .hover(if selected {
            t.accent.alpha(0.16)
        } else {
            t.elevated
        })
        .on_hover(move |s: &mut App| s.palette.active = index)
        .on_press(move |s: &mut App, tx: &mut Tx| run(s, action.clone(), tx))
        .child(icon(command.icon, 15.0).color(if selected { t.accent_text } else { t.text3 }))
        .child(
            text(command.label.clone())
                .font(type_::LABEL)
                .color(if selected { t.accent_text } else { t.text })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if let Some(hint) = &command.hint {
        row = row.child(
            text(hint.clone())
                .font(type_::SECTION)
                .color(t.text3)
                .truncate()
                .max_w(220.0),
        );
    }
    if let Some(shortcut) = &command.shortcut {
        row = row.child(
            text(shortcut.clone())
                .font(type_::MONO_CAPTION.mono())
                .color(t.text3),
        );
    }
    if command.checked {
        row = row.child(icon(&icons::CHECK, 14.0).color(t.accent_text));
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_wraps_at_both_ends() {
        assert_eq!(step_selection(0, 3, true), 1);
        assert_eq!(step_selection(2, 3, true), 0);
        assert_eq!(step_selection(0, 3, false), 2);
        assert_eq!(step_selection(1, 3, false), 0);
        assert_eq!(step_selection(4, 3, true), 0);
        assert_eq!(step_selection(7, 0, true), 0);
    }

    #[test]
    fn filtering_matches_label_group_and_keywords() {
        let command = Command {
            group: "Appearance",
            label: "Use dark theme".into(),
            keywords: "theme appearance mode",
            icon: &icons::MOON,
            shortcut: None,
            hint: None,
            checked: false,
            action: Action::SetAppearance(Appearance::Dark),
        };
        assert!(matches(&command, ""));
        assert!(matches(&command, "dark"));
        assert!(matches(&command, "appearance"));
        assert!(matches(&command, "mode"));
        assert!(matches(&command, "dark mode"));
        assert!(!matches(&command, "light"));
        assert!(!matches(&command, "dark light"));

        let with_hint = Command {
            hint: Some("prjs/rhema-desktop".into()),
            ..command
        };
        assert!(matches(&with_hint, "rhema-desktop"));
    }

    #[test]
    fn palette_state_resets_the_filter_and_selection_when_shown() {
        let mut palette = crate::state::CommandPalette::default();
        palette.filter.replace_text("dark");
        palette.active = 4;
        palette.show();
        assert!(palette.open);
        assert!(palette.filter.text.is_empty());
        assert_eq!(palette.active, 0);

        palette.toggle();
        assert!(!palette.open);
        palette.toggle();
        assert!(palette.open);
    }
}
