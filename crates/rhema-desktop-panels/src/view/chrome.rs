//! Title bar, session title helpers and the environment picker overlay.

use super::*;

// --- Title bar -----------------------------------------------------------

pub(crate) fn chrome_titlebar(
    s: &App,
    t: &Theme,
    k: &rune_kit::Kit,
    leading_controls: f32,
    trailing_controls: f32,
    layer: &mut Vec<El>,
) -> El {
    let (prefix, parents, folder) = footer_folder(&s.cfg.workspace, s.workspace_home.as_deref());
    let folder = folder_label(&prefix, &parents, &folder);
    let environment = s.active_environment();
    let (environment_icon, environment_name) = match environment {
        Some(environment) => (
            icons::environment_icon(&environment.icon).unwrap_or(&icons::GLOBE),
            environment.name.clone(),
        ),
        None => (&icons::LAPTOP, "This machine".to_owned()),
    };
    let environment_title = row()
        .key("environment-title")
        .role("button")
        .label(format!("Switch environment ({environment_name})"))
        .max_w(220.0)
        .h(28.0)
        .px(space::S2)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .hover(t.elevated)
        .press(t.border)
        .on_press(|s: &mut App| {
            s.workspace_picker.open = false;
            s.environment_picker = !s.environment_picker;
        })
        .child(icon(environment_icon, 14.0).color(t.text2))
        .child(
            text(environment_name)
                .font(mono_ui())
                .color(t.text2)
                .min_w(0.0)
                .truncate(),
        )
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text3));

    let workspace_title = row()
        .key("workspace-title")
        .role("button")
        .label(format!("Switch project ({folder})"))
        .max_w(420.0)
        .h(28.0)
        .px(space::S2)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .hover(t.elevated)
        .press(t.border)
        .on_press(|s: &mut App| {
            s.environment_picker = false;
            s.workspace_picker.open = !s.workspace_picker.open;
        })
        .child(
            text(folder)
                .font(mono_ui())
                .color(t.text2)
                .min_w(0.0)
                .truncate(),
        )
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text3));

    let mut sidebar_controls = row()
        .key("titlebar-sidebar")
        .h_full()
        .pl(leading_controls + space::S6)
        .pr(space::S3)
        .gap(space::S2)
        .center_y()
        .child(title_button(
            s,
            "tb-sidebar",
            "Toggle session sidebar",
            &icons::PANEL_LEFT,
            t,
            crate::toggle_sidebar,
        ));
    if s.sidebar_open {
        sidebar_controls = sidebar_controls
            .w(SIDEBAR_W)
            .child(sidebar_active_button(s, t))
            .child(spacer())
            .child(new_session_button(s, t, k, layer));
    }

    let mut bar = row()
        .key("titlebar")
        .w_full()
        .h(TITLEBAR_H)
        .pr(space::S2 + trailing_controls)
        .gap(space::S2)
        .center_y()
        .window_drag()
        .child(sidebar_controls)
        .child(environment_title)
        .child(workspace_title);
    if let Some(title) = active_session_title(s) {
        bar = bar.child(
            text(title)
                .key("titlebar-session-title")
                .font(mono_ui())
                .color(t.text3)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    } else {
        bar = bar.child(spacer());
    }
    bar.child(title_button(
        s,
        "tb-settings",
        "Settings (Ctrl+,)",
        &icons::SETTINGS,
        t,
        |s: &mut App| {
            s.settings_open = true;
        },
    ))
}

pub(crate) fn title_button(
    s: &App,
    key: &'static str,
    label: &'static str,
    glyph: &'static rune::Icon,
    t: &Theme,
    press: impl Fn(&mut App) + 'static,
) -> El {
    let _ = s;
    el().key(key)
        .role("button")
        .label(label)
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .fill(Color::TRANSPARENT)
        .hover(t.elevated)
        .press(t.border)
        .on_press(move |s: &mut App| press(s))
        .child(icon(glyph, 16.0).color(t.text2))
}

/// The sidebar + button and its menu: start here, or pick another folder.
pub(crate) fn new_session_button(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) -> El {
    let trigger = title_button(
        s,
        "tb-new",
        "New conversation (Ctrl+N)",
        &icons::PLUS,
        t,
        |s: &mut App| s.new_session_menu = !s.new_session_menu,
    );
    rune_kit::Menu::new("new-session-menu")
        .label("New conversation")
        .trigger(trigger)
        .open(s.new_session_menu)
        .min_width(212.0)
        .on_close(|s: &mut App| s.new_session_menu = false)
        .item(
            rune_kit::MenuItem::new("In current project")
                .key("new-session-current")
                .on_select(|s: &mut App| {
                    s.new_session_menu = false;
                    crate::open_new_session(s, None);
                }),
        )
        .item(
            rune_kit::MenuItem::new("Open a new project")
                .key("new-session-project")
                .on_select_tx(|s: &mut App, tx: &mut Tx| {
                    s.new_session_menu = false;
                    crate::open_new_project(s, tx);
                }),
        )
        .build(k, layer)
}

pub(crate) fn sidebar_active_button(s: &App, t: &Theme) -> El {
    let active = s.sidebar_active_only;
    el().key("tb-active-sessions")
        .role("button")
        .label(if active {
            "Show all sessions"
        } else {
            "Show active sessions"
        })
        .checked(active)
        .size(24.0, 24.0)
        .center()
        .radius(radius::SM)
        .fill(if active {
            t.elevated
        } else {
            Color::TRANSPARENT
        })
        .hover(t.elevated)
        .press(t.border)
        .on_press(|s: &mut App| s.sidebar_active_only = !s.sidebar_active_only)
        .child(icon(&icons::EYE, 15.0).color(if active { t.accent_text } else { t.text2 }))
}

pub(crate) fn environment_popover(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    if !s.environment_picker {
        return;
    }
    let active = s.prefs.active_environment.as_deref();
    let mut rows: Vec<El> = Vec::new();
    let local_selected = active.is_none();
    rows.push(
        row()
            .key("environment-option-local")
            .role("button")
            .label("Switch to This machine")
            .checked(local_selected)
            .w_full()
            .px(space::S3)
            .py(7.0)
            .gap(space::S2)
            .center_y()
            .radius(radius::SM)
            .fill(if local_selected {
                t.accent.alpha(0.10)
            } else {
                Color::TRANSPARENT
            })
            .hover(t.elevated)
            .on_press(|s: &mut App| {
                let same = s.prefs.active_environment.is_none();
                s.environment_picker = false;
                if !same || s.backend.is_none() {
                    crate::settings::select_environment(s, None);
                }
            })
            .child(icon(&icons::LAPTOP, 14.0).color(if local_selected {
                t.accent_text
            } else {
                t.text3
            }))
            .child(
                text("This machine")
                    .font(type_::LABEL)
                    .color(if local_selected {
                        t.accent_text
                    } else {
                        t.text
                    })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(text("local").font(mono_ui()).color(t.text3)),
    );
    for (index, environment) in s.prefs.environments.iter().enumerate() {
        let current = active == Some(environment.name.as_str());
        let target = Some(environment.name.clone());
        let glyph = icons::environment_icon(&environment.icon).unwrap_or(&icons::GLOBE);
        rows.push(
            row()
                .key(format!("environment-option-{index}"))
                .role("button")
                .label(format!("Switch to {}", environment.name))
                .checked(current)
                .w_full()
                .px(space::S3)
                .py(7.0)
                .gap(space::S2)
                .center_y()
                .radius(radius::SM)
                .fill(if current {
                    t.accent.alpha(0.10)
                } else {
                    Color::TRANSPARENT
                })
                .hover(t.elevated)
                .on_press(move |s: &mut App| {
                    let same = s.prefs.active_environment == target;
                    s.environment_picker = false;
                    if !same || s.backend.is_none() {
                        crate::settings::select_environment(s, target.clone());
                    }
                })
                .child(icon(glyph, 14.0).color(if current { t.accent_text } else { t.text3 }))
                .child(
                    text(environment.name.clone())
                        .font(type_::LABEL)
                        .color(if current { t.accent_text } else { t.text })
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(environment.host.clone())
                        .font(mono_ui())
                        .color(t.text3)
                        .truncate()
                        .max_w(140.0),
                ),
        );
    }
    rune_kit::Popover::new("environment-picker")
        .anchor_key("environment-title")
        .open(true)
        .width(300.0)
        .title("Environments")
        .on_close(|s: &mut App| s.environment_picker = false)
        .child(
            col()
                .w_full()
                .max_h(360.0)
                .scroll(ScrollSpec::default())
                .gap(2.0)
                .children(rows),
        )
        .build(k, layer);
}

/// The active session's title for the title bar: its custom name, or the
/// title the agent reported. Placeholder rows and the raw opening prompt
/// carry no title of their own.
pub(crate) fn active_session_title(s: &App) -> Option<String> {
    let sessions = s.sidebar_sessions();
    let opening = opening_prompt_title(&s.active.rows);
    titlebar_session_title(
        &sessions,
        s.active_session.as_deref(),
        &s.prefs.session_titles,
        s.active.title.as_deref(),
        opening.as_deref(),
    )
}

pub(crate) fn titlebar_session_title(
    sessions: &[crate::state::SessionRow],
    active_key: Option<&str>,
    custom: &std::collections::BTreeMap<String, String>,
    active_title: Option<&str>,
    opening_prompt: Option<&str>,
) -> Option<String> {
    let row = active_key
        .and_then(|key| {
            sessions
                .iter()
                .find(|row| row.path.to_string_lossy() == key)
        })
        .or_else(|| sessions.iter().find(|row| row.active));
    let row_key = row.map(|row| row.path.to_string_lossy().into_owned());
    let key = active_key.or(row_key.as_deref());
    if let Some(custom) = key
        .and_then(|key| custom.get(key))
        .map(|title| one_line(title))
        .filter(|title| !title.is_empty())
    {
        return Some(custom);
    }
    let reported = row
        .map(|row| one_line(&row.title))
        .or_else(|| active_title.map(one_line));
    reported.filter(|title| {
        !is_untitled_session(title) && !title_is_opening_prompt(title, opening_prompt)
    })
}

pub(crate) fn is_untitled_session(title: &str) -> bool {
    title.is_empty() || title == "New session" || title == "Saved session"
}

/// The first user prompt's first non-empty line: the fallback title a
/// session shows when title generation is off.
pub(crate) fn opening_prompt_title(rows: &[Row]) -> Option<String> {
    let Row::User { text, .. } = rows.iter().find(|row| matches!(row, Row::User { .. }))? else {
        return None;
    };
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(one_line(line))
}

/// Whether `title` is just the opening prompt clipped to the agent's or
/// the file scanner's title width.
pub(crate) fn title_is_opening_prompt(title: &str, opening_prompt: Option<&str>) -> bool {
    let Some(opening) = opening_prompt.map(one_line) else {
        return false;
    };
    if opening == title {
        return true;
    }
    let chars: Vec<char> = opening.chars().collect();
    if chars.len() > 77 && title == format!("{}...", chars[..77].iter().collect::<String>()) {
        return true;
    }
    chars.len() > 400 && title == chars[..400].iter().collect::<String>()
}
