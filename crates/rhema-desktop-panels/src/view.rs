//! The window's view: the title bar, the sessions sidebar, the
//! transcript, the composer, and the status strip. The TUI's look,
//! carried to a window: near-black ground, jade accent, hairline
//! borders, monospace commands, dim telemetry.

use std::time::{SystemTime, UNIX_EPOCH};

use rune::tok::{radius, space, type_};
use rune::{Color, El, GrowthSpec, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Dialog, Field, Loader, Markdown, ScrollBar, Spinner, TextInput,
    context_menu,
};

use crate::icons;
use crate::palette::{self, Palette, Theme};
use crate::state::{App, CatalogState, LiveJob, LiveSubagent, Row, SettingsSection};

pub const TITLEBAR_H: f32 = 44.0;
const SIDEBAR_W: f32 = 264.0;
const HAIR: f32 = 1.0;
const STATUS_H: f32 = 30.0;
/// The widest the conversation text and composer grow before the main
/// pane centres them.
const MESSAGE_COLUMN_W: f32 = 720.0;
const MESSAGE_PAD_X: f32 = 20.0;
const MESSAGE_FRAME_W: f32 = MESSAGE_COLUMN_W + 2.0 * MESSAGE_PAD_X;

/// The window dimensions and chrome insets a host supplies to the panels.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowEnv {
    pub width: f32,
    pub height: f32,
    /// Height covered by the platform's revealed full-screen menu bar.
    pub inset_top: f32,
    /// Leading space reserved for the platform's window controls.
    pub inset_leading: f32,
    /// Trailing space reserved for the platform's window controls.
    pub inset_trailing: f32,
}

/// The whole desktop body and its overlay contributions. A Rune host
/// wraps both in its own `root()`; the panels never call it.
pub fn view(s: &App, env: &WindowEnv) -> (El, Vec<El>) {
    let t = theme_of(s);
    let k = palette::kit(t);
    let mut overlays = Vec::new();

    // Where the platform's window controls sit over the bar: the macOS
    // traffic lights hold the leading edge and Windows draws its caption
    // buttons at the trailing edge, so the bar clears both. Nothing sits
    // over the bar on Linux. The title bar floats over both columns so
    // the sidebar surface reaches the window top.
    let mut titlebar_overlays = Vec::new();
    let titlebar = chrome_titlebar(
        s,
        &t,
        &k,
        env.inset_leading,
        env.inset_trailing,
        &mut titlebar_overlays,
    )
    .absolute(0.0, env.inset_top)
    .w_full();
    overlays.push(titlebar);
    overlays.extend(titlebar_overlays);
    let main_column = col()
        .key("main-column")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.ground)
        .child(el().w_full().h(TITLEBAR_H))
        .child(el().key("hairline-title").w_full().h(HAIR).fill(t.border))
        .child(main_pane(s, &t, &k));
    let sidebar_el = s.sidebar_open.then(|| {
        let el = sidebar(s, &t, &k);
        session_menu(s, &t, &k, el, &mut overlays)
    });
    let body = row()
        .key("body")
        .grow(1.0)
        .min_h(0.0)
        .children(sidebar_el)
        .child(main_column);

    let shell = col()
        .key("shell")
        .w_full()
        .h_full()
        .fill(t.ground)
        .color(t.text)
        // The macOS full-screen menu bar covers this much of the top
        // when it reveals itself.
        .mt(env.inset_top)
        .child(body)
        .child(status_bar(s, &t));

    crate::settings::dialog(s, &t, &k, &mut overlays);
    crate::settings::model_popover(s, &t, &k, &mut overlays);
    effort_popover(s, &t, &k, &mut overlays);
    environment_popover(s, &t, &k, &mut overlays);
    workspace_popover(s, &t, &k, &mut overlays);
    remote_project_dialog(s, &t, &k, &mut overlays);
    image_preview(s, env.width, env.height, &k, &mut overlays);
    crate::commands::palette(s, &t, &k, &mut overlays);
    if let Some(message) = &s.project_error {
        let toast = rune_kit::Toast::new("project-error", "Cannot open project")
            .description(message.clone())
            .icon(&k, &icons::INFO)
            .on_close(|s: &mut App| s.project_error = None)
            .build(&k);
        overlays.push(rune_kit::ToastRegion::new().toast(toast).build(&k));
    }
    (shell, overlays)
}

/// The sessions sidebar panel and any menu overlay it contributes.
pub fn sidebar_panel(s: &App) -> (El, Vec<El>) {
    let t = theme_of(s);
    let k = palette::kit(t);
    let mut overlays = Vec::new();
    let el = sidebar(s, &t, &k);
    let el = session_menu(s, &t, &k, el, &mut overlays);
    (el, overlays)
}

/// The transcript panel: history rows, the live answer, and queued prompts.
pub fn transcript_panel(s: &App) -> El {
    let t = theme_of(s);
    let k = palette::kit(t);
    transcript(s, &t, &k)
}

/// The composer panel, including its pending attachments and slash popup.
pub fn composer_panel(s: &App) -> El {
    let t = theme_of(s);
    let k = palette::kit(t);
    composer(s, &t, &k)
}

/// The main conversation panel: transcript, live activity, and composer.
pub fn main_panel(s: &App) -> El {
    let t = theme_of(s);
    let k = palette::kit(t);
    main_pane(s, &t, &k)
}

/// The status strip panel.
pub fn status_bar_panel(s: &App) -> El {
    let t = theme_of(s);
    status_bar(s, &t)
}

/// The titlebar panel positioned by the host's platform insets, plus
/// the menus it contributes as overlays.
pub fn titlebar_panel(s: &App, leading: f32, trailing: f32) -> (El, Vec<El>) {
    let t = theme_of(s);
    let k = palette::kit(t);
    let mut overlays = Vec::new();
    let el = chrome_titlebar(s, &t, &k, leading, trailing, &mut overlays);
    (el, overlays)
}

/// One decoded copy of the rhema mark, shared by every frame.
pub(crate) fn logo() -> rune::Pixels {
    static LOGO: std::sync::OnceLock<rune::Pixels> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        let bytes = include_bytes!("../assets/logo.png");
        let (w, h, rgba) = rune::image::png_rgba_bytes(bytes).expect("the bundled logo decodes");
        rune::Pixels::from_rgba(w, h, rgba)
    })
    .clone()
}

/// The chrome's mono style: JetBrains Mono at 13, for tool rows,
/// captions, and the status bar. The kit's own mono is 12 and stays
/// that way inside kit controls.
pub fn mono_ui() -> TextStyle {
    TextStyle::new(13.0, 500.0).mono()
}

/// The conversation size when the user has not picked one.
pub const CONTENT_SIZE_DEFAULT: f32 = 15.0;

/// The saved message font, interned for `Family::Named`'s `&'static str`.
/// Leaks at most one copy of each name the session picks.
pub fn named_family(name: &str) -> rune::tok::Family {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static LEAKED: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let mut map = LEAKED
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    rune::tok::Family::Named(
        map.entry(name.to_owned())
            .or_insert_with(|| Box::leak(name.to_owned().into_boxed_str())),
    )
}

/// The text style for user and model message text: the saved family and
/// size, or the kit's own when nothing is set.
fn content_style(s: &App, k: &rune_kit::Kit) -> TextStyle {
    let px = s
        .prefs
        .content_size
        .unwrap_or(CONTENT_SIZE_DEFAULT)
        .clamp(9.0, 40.0);
    let family = match &s.prefs.content_font {
        Some(name) => named_family(name),
        None => named_family("Plus Jakarta Sans"),
    };
    TextStyle {
        size: k.text_size(px),
        line_height: k.text_size(px * 1.6),
        family,
        ..k.ty.body
    }
}

/// The kit whose body text carries the message style; code blocks and
/// everything else in the markdown keep their own faces. Only message
/// rendering gets this kit - the rest of the UI stays on `k`.
fn content_kit(s: &App, k: &rune_kit::Kit) -> rune_kit::Kit {
    let mut ck = k.clone();
    ck.ty.body = content_style(s, k);
    ck
}

/// A message's markdown, with its pictures resolved from the session's
/// workspace and a press opening the full-window preview.
fn markdown(s: &App, text: &str, reference: &str) -> Markdown {
    let text = crate::gallery::link_images(text);
    let mut m = Markdown::new(text)
        .selectable(true)
        .wrap_code(true)
        .wrap_anywhere(true);
    if let Some(cache) = s.images.clone() {
        let images = s.markdown_images.clone();
        let workspace = s.cfg.workspace.clone();
        let reference = reference.to_owned();
        m = m.images(move |src| images.image_for(&cache, &workspace, src, &reference));
    }
    let workspace = s.cfg.workspace.clone();
    let remote = s.prefs.active_environment.is_some();
    m.image_frame(move |el, frame| {
        let alt = frame.alt.to_owned();
        let pixels = frame.image.pixels().clone();
        let natural = frame
            .image
            .size()
            .map(|[width, height]| [width as f32, height as f32])
            .unwrap_or([1.0, 1.0]);
        let path = (!remote)
            .then(|| crate::images::local_path(&workspace, frame.src))
            .flatten();
        let mut e = el
            .focusable(true)
            .on_press(move |s: &mut App, _tx: &mut Tx| {
                s.open_image(crate::state::ViewingImage {
                    alt: alt.clone(),
                    pixels: pixels.clone(),
                    natural,
                });
            });
        if let Some(path) = path {
            e = e.image_menu(rune::ImageMenu::new(frame.image).save_path(path));
        }
        e
    })
}

/// Assistant markdown, turning runs of image-only paragraphs into a
/// paginated gallery.
fn assistant_content(s: &App, t: &Theme, k: &rune_kit::Kit, text: &str, prefix: &str) -> El {
    let session = s.active_session.as_deref().unwrap_or("");
    let reference = format!("{session}:{prefix}");
    let segments = crate::gallery::segments(text);
    if let [crate::gallery::Segment::Markdown(markdown_text)] = segments.as_slice() {
        return markdown(s, markdown_text, &reference)
            .build(&content_kit(s, k))
            .min_w(0.0);
    }
    let mut content = col()
        .key(prefix.to_owned())
        .w_full()
        .min_w(0.0)
        .gap(space::S3);
    for (index, segment) in segments.into_iter().enumerate() {
        match segment {
            crate::gallery::Segment::Markdown(markdown_text) => {
                content = content.child(
                    markdown(s, &markdown_text, &reference)
                        .key(format!("{prefix}-md-{index}"))
                        .build(&content_kit(s, k))
                        .min_w(0.0),
                );
            }
            crate::gallery::Segment::Gallery(items) => {
                let key = format!("{reference}-gallery-{index}");
                content = content.child(crate::gallery::view(s, t, &items, &key));
            }
        }
    }
    content
}

/// The full-window preview of a clicked markdown image, over the app's
/// scrim.
fn image_preview(s: &App, width: f32, height: f32, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    let Some(viewing) = &s.viewing else {
        return;
    };
    let alt = viewing.alt.trim();
    let label = if alt.is_empty() { "Image preview" } else { alt };
    let picture = el().key("image-preview-picture").pixels(&viewing.pixels);
    let preview = rune_kit::Preview::new(|s: &mut App| &mut s.image_zoom, viewing.natural, picture)
        .label(label)
        .on_close(|s: &mut App, _tx: &mut Tx| s.close_image())
        .build(&s.image_zoom, k, [width, height], false);
    layer.push(preview.fill(k.c.scrim));
}

fn theme_of(s: &App) -> Theme {
    let (m3_source, custom) = if matches!(s.colors, Palette::M3You | Palette::Custom) {
        palette::config_inputs(&s.cfg.doc.rest)
    } else {
        (None, None)
    };
    s.colors.theme(
        s.appearance,
        palette::PaletteInputs {
            m3_source,
            custom: custom.as_ref(),
        },
    )
}

// --- Title bar -----------------------------------------------------------

fn chrome_titlebar(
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

fn title_button(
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
fn new_session_button(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) -> El {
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

fn sidebar_active_button(s: &App, t: &Theme) -> El {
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

// --- Sidebar -------------------------------------------------------------

fn sidebar(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let sessions = s.sidebar_sessions();
    let archived = &s.prefs.archived_sessions;
    let in_window = default_window(&sessions, now_ms(), archived);
    let mut list = col()
        .key("session-list")
        .w_full()
        .gap(space::S3)
        .scroll(ScrollSpec::default())
        .grow(1.0)
        .min_h(0.0)
        .px(space::S2)
        .pb(space::S2);
    if s.sidebar_active_only {
        let active = active_session_indices(
            &sessions,
            |key| s.is_session_open(key),
            |session, key| s.session_busy(key) || (session.active && s.turn_pending()),
        );
        if active.is_empty() {
            list = list.child(
                text("No active sessions")
                    .font(type_::LABEL)
                    .color(t.text3)
                    .px(space::S2)
                    .pt(space::S2),
            );
        } else {
            let mut rows = col().key("active-sessions").w_full().gap(space::S1);
            for index in active {
                rows = rows.child(session_row(s, t, k, &sessions, index, true));
            }
            list = list.child(rows);
        }
    } else {
        for (group_index, group) in workspace_groups(&sessions).iter().enumerate() {
            let workspace = group.workspace.as_deref();
            let active_workspace = group.sessions.iter().any(|&index| sessions[index].active)
                || workspace.is_some_and(|workspace| workspace == s.cfg.workspace.as_path());
            let key = workspace_key(workspace);
            let collapsed = s.workspace_collapsed(&key);
            let show_older = s.older_sessions_shown(&key);
            let mut hidden = 0;
            let mut rows = Vec::new();
            for &index in &group.sessions {
                let row_key = sessions[index].path.to_string_lossy();
                let filed = archived.iter().any(|entry| *entry == row_key);
                let visible = !filed && (in_window[index] || s.is_session_open(&row_key));
                if visible {
                    rows.push(session_row(s, t, k, &sessions, index, false));
                } else {
                    hidden += 1;
                    if show_older {
                        rows.push(session_row(s, t, k, &sessions, index, false));
                    }
                }
            }
            let mut block = col()
                .key(format!("workspace-group-{group_index}"))
                .w_full()
                .gap(space::S1)
                .child(workspace_header(
                    t,
                    group_index,
                    &key,
                    workspace,
                    &workspace_label(workspace, s.workspace_home.as_deref()),
                    active_workspace,
                    collapsed,
                ));
            if !collapsed {
                for row in rows {
                    block = block.child(row);
                }
                if hidden > 0 {
                    block =
                        block.child(older_sessions_row(t, group_index, &key, hidden, show_older));
                }
            }
            list = list.child(block);
        }
        if sessions.is_empty() {
            list = list.child(
                text(if s.loading_session {
                    "Loading…"
                } else {
                    "No saved sessions yet"
                })
                .font(type_::LABEL)
                .color(t.text3)
                .px(space::S2)
                .pt(space::S2),
            );
        }
    }

    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .h_full()
        .pt(TITLEBAR_H + HAIR)
        .fill(t.surface)
        .child(list)
}

/// One workspace's saved sessions, in the order they arrived from the
/// worker (newest first). Groups follow their newest session, so the
/// workspace with the latest save leads.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceGroup {
    workspace: Option<std::path::PathBuf>,
    sessions: Vec<usize>,
}

/// The open sessions as one flat list, running sessions first. Each
/// project keeps its own order from the sidebar list.
fn active_session_indices(
    sessions: &[crate::state::SessionRow],
    mut is_open: impl FnMut(&str) -> bool,
    mut is_running: impl FnMut(&crate::state::SessionRow, &str) -> bool,
) -> Vec<usize> {
    let mut running = Vec::new();
    let mut idle = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let key = session.path.to_string_lossy();
        let running_now = is_running(session, &key);
        if session.active || is_open(&key) || running_now {
            if running_now {
                running.push(index);
            } else {
                idle.push(index);
            }
        }
    }
    running.extend(idle);
    running
}

fn workspace_groups(sessions: &[crate::state::SessionRow]) -> Vec<WorkspaceGroup> {
    let mut groups: Vec<WorkspaceGroup> = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let workspace = session.workspace.clone();
        if let Some(group) = groups.iter_mut().find(|group| group.workspace == workspace) {
            group.sessions.push(index);
        } else {
            groups.push(WorkspaceGroup {
                workspace,
                sessions: vec![index],
            });
        }
    }
    groups
}

/// How far back a workspace shows its sessions before the older ones
/// collapse behind a toggle.
const SESSION_RECENT_MS: u64 = 24 * 60 * 60 * 1000;

/// The local calendar day of an epoch-millisecond timestamp.
fn local_day(saved_ms: u64) -> Option<chrono::NaiveDate> {
    let timestamp = i64::try_from(saved_ms).ok()?;
    chrono::DateTime::from_timestamp_millis(timestamp)
        .map(|utc| utc.with_timezone(&chrono::Local).date_naive())
}

/// Which sessions each workspace shows before its older toggle. A
/// workspace shows sessions saved in the last day, or the day of its
/// newest session when every session is older than that. Archived
/// sessions never count: the sidebar files them behind the toggle
/// whatever their date, and the window covers the rest as if the
/// archived ones were not there.
fn default_window(
    sessions: &[crate::state::SessionRow],
    now_ms: u64,
    archived: &[String],
) -> Vec<bool> {
    let mut shown = vec![false; sessions.len()];
    for group in workspace_groups(sessions) {
        let kept: Vec<usize> = group
            .sessions
            .iter()
            .copied()
            .filter(|&index| {
                !archived
                    .iter()
                    .any(|key| *key == sessions[index].path.to_string_lossy())
            })
            .collect();
        let recent: Vec<usize> = kept
            .iter()
            .copied()
            .filter(|&index| now_ms.saturating_sub(sessions[index].saved_ms) < SESSION_RECENT_MS)
            .collect();
        if !recent.is_empty() {
            for index in recent {
                shown[index] = true;
            }
            continue;
        }
        let Some(newest) = kept
            .iter()
            .copied()
            .max_by_key(|&index| sessions[index].saved_ms)
        else {
            continue;
        };
        let day = local_day(sessions[newest].saved_ms);
        for &index in &kept {
            if local_day(sessions[index].saved_ms) == day {
                shown[index] = true;
            }
        }
    }
    shown
}

/// The sessions the sidebar shows by default, across every workspace.
fn visible_sessions(
    sessions: &[crate::state::SessionRow],
    now_ms: u64,
    archived: &[String],
) -> Vec<crate::state::SessionRow> {
    let shown = default_window(sessions, now_ms, archived);
    sessions
        .iter()
        .zip(shown)
        .filter(|&(_, shown)| shown)
        .map(|(session, _)| session.clone())
        .collect()
}

pub(crate) fn workspace_label(
    workspace: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
) -> String {
    let Some(workspace) = workspace else {
        return "Other workspaces".to_owned();
    };
    let (prefix, parents, folder) = footer_folder(workspace, home);
    folder_label(&prefix, &parents, &folder)
}

/// The stable id a workspace group uses in the collapsed list. Sessions
/// with no saved workspace share the empty key.
fn workspace_key(workspace: Option<&std::path::Path>) -> String {
    match workspace {
        Some(workspace) => workspace.to_string_lossy().into_owned(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceOption {
    pub workspace: std::path::PathBuf,
    pub label: String,
    pub sessions: usize,
}

/// Every project offered by the title-bar switcher. The current project
/// leads, then the workspaces with their newest sessions first. Sessions
/// without a saved workspace stay in the sidebar's ungrouped bucket.
pub(crate) fn workspace_options(
    sessions: &[crate::state::SessionRow],
    current: &std::path::Path,
    home: Option<&std::path::Path>,
) -> Vec<WorkspaceOption> {
    let mut options: Vec<WorkspaceOption> = workspace_groups(sessions)
        .into_iter()
        .filter_map(|group| {
            let workspace = group.workspace?;
            Some(WorkspaceOption {
                label: workspace_label(Some(&workspace), home),
                sessions: group.sessions.len(),
                workspace,
            })
        })
        .collect();
    if !options.iter().any(|option| option.workspace == current) {
        options.push(WorkspaceOption {
            workspace: current.to_path_buf(),
            label: workspace_label(Some(current), home),
            sessions: 0,
        });
    }
    if let Some(index) = options
        .iter()
        .position(|option| option.workspace == current)
    {
        let leading = options.remove(index);
        options.insert(0, leading);
    }
    options
}

fn environment_popover(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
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
fn active_session_title(s: &App) -> Option<String> {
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

fn titlebar_session_title(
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

fn is_untitled_session(title: &str) -> bool {
    title.is_empty() || title == "New session" || title == "Saved session"
}

/// The first user prompt's first non-empty line: the fallback title a
/// session shows when title generation is off.
fn opening_prompt_title(rows: &[Row]) -> Option<String> {
    let Row::User { text, .. } = rows.iter().find(|row| matches!(row, Row::User { .. }))? else {
        return None;
    };
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(one_line(line))
}

/// Whether `title` is just the opening prompt clipped to the agent's or
/// the file scanner's title width.
fn title_is_opening_prompt(title: &str, opening_prompt: Option<&str>) -> bool {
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

/// The dialog for opening a project on the active SSH environment. Remote
/// folders cannot go through the local native picker, so the path is typed.
fn remote_project_dialog(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    let Some(dialog) = &s.remote_project else {
        return;
    };
    let Some(environment) = s.active_environment() else {
        return;
    };
    let assist = crate::remote_project_assist(s);
    let active = dialog
        .active
        .filter(|&index| index < assist.suggestions.len());
    let placeholder = s
        .workspace_home
        .as_ref()
        .map(|home| home.join("projects/my-app").to_string_lossy().into_owned())
        .unwrap_or_else(|| "/home/you/projects/my-app".to_owned());
    let input = TextInput::new(&dialog.path)
        .label("Project path")
        .placeholder(placeholder)
        .width(None)
        .autofocus()
        .invalid(dialog.error.is_some())
        .auto_complete(rune::AutoComplete::List)
        .active_descendant(active.map(|index| format!("remote-project-suggestion-{index}")))
        .on_edit(|s: &mut App| {
            &mut s
                .remote_project
                .as_mut()
                .expect("the remote project dialog is open")
                .path
        })
        .on_change(|s: &mut App, _tx: &mut Tx| {
            if let Some(dialog) = s.remote_project.as_mut() {
                dialog.active = None;
                dialog.error = None;
            }
        })
        .on_submit(|s: &mut App, _: &mut Tx| crate::open_remote_project(s))
        .build(k)
        .key("remote-project-path")
        .on_key_preview(crate::remote_project_key);
    let field = Field::new().label("Project path").control(input).build(k);
    let mut path_block = col()
        .key("remote-project-path-block")
        .w_full()
        .gap(space::S2)
        .child(field);
    if let Some(error) = &dialog.error {
        path_block = path_block.child(
            text(error.clone())
                .key("remote-project-error")
                .font(type_::SECTION)
                .color(t.error)
                .wrap()
                .w_full(),
        );
    }
    if let Some(suggestions) = folder_suggestions_box(&assist, active, t) {
        path_block = path_block.child(suggestions);
    }
    let mut form = col()
        .key("remote-project-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(path_block);
    form = form.child(
        text(format!(
            "Start typing to see folders on {}. ~/ uses its home folder.",
            environment.name
        ))
        .font(type_::LABEL)
        .color(t.text3)
        .wrap(),
    );
    let form = form.child(
        row()
            .w_full()
            .pt(space::S2)
            .gap(space::S2)
            .child(el().grow(1.0).min_w(0.0))
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .on_press(crate::close_remote_project)
                    .build(k),
            )
            .child(
                Button::new("Open")
                    .variant(ButtonVariant::Submit)
                    .on_press(crate::open_remote_project)
                    .build(k),
            ),
    );
    Dialog::new("remote-project-dialog", "Open a new project")
        .open(true)
        .width(540.0)
        .fit()
        .on_close(crate::close_remote_project)
        .child(form)
        .build(k, layer);
}

/// The folder suggestion list under the remote path field.
fn folder_suggestions_box(
    assist: &crate::RemoteProjectAssist,
    active: Option<usize>,
    t: &Theme,
) -> Option<El> {
    let mut body = Vec::new();
    if assist.loading {
        body.push(
            text("Looking for folders…")
                .key("remote-folder-loading")
                .w_full()
                .px(space::S2)
                .py(space::S1)
                .font(type_::SECTION)
                .color(t.text3),
        );
    } else if let Some(error) = &assist.error {
        body.push(
            text(format!("Folder suggestions unavailable: {error}"))
                .key("remote-folder-error")
                .w_full()
                .px(space::S2)
                .py(space::S1)
                .font(type_::SECTION)
                .color(t.error)
                .wrap(),
        );
    } else if assist.unmatched {
        body.push(
            text("No matching folders.")
                .key("remote-folder-unmatched")
                .w_full()
                .px(space::S2)
                .py(space::S1)
                .font(type_::SECTION)
                .color(t.text3),
        );
    } else if !assist.suggestions.is_empty() {
        for (index, suggestion) in assist.suggestions.iter().enumerate() {
            let selected = active == Some(index);
            let completion = suggestion.completion.clone();
            let row = row()
                .key(format!("remote-project-suggestion-{index}"))
                .role("option")
                .label(suggestion.completion.clone())
                .a11y_selected(selected)
                .w_full()
                .h(30.0)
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
                    t.row_hover
                })
                .on_hover(move |s: &mut App| {
                    if let Some(dialog) = s.remote_project.as_mut()
                        && dialog.active != Some(index)
                    {
                        dialog.active = Some(index);
                    }
                })
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    crate::complete_remote_project(s, &completion);
                    tx.focus("remote-project-path", false);
                })
                .child(icon(&icons::FOLDER, 14.0).color(t.text3))
                .child(
                    text(suggestion.name.clone())
                        .font(type_::BODY)
                        .color(if selected { t.accent_text } else { t.text })
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            body.push(row);
        }
        body.push(
            row()
                .key("remote-folder-hints")
                .w_full()
                .min_h(22.0)
                .px(space::S2)
                .pt(space::S1)
                .gap(space::S3)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
                .child(text("Up/Down choose").font(type_::SECTION).color(t.text3))
                .child(text("Tab complete").font(type_::SECTION).color(t.text3))
                .child(text("Enter open").font(type_::SECTION).color(t.text3)),
        );
    }
    if body.is_empty() {
        return None;
    }
    Some(
        col()
            .key("remote-project-suggestions")
            .role("listbox")
            .w_full()
            .fill(t.elevated)
            .border(1.0, t.border)
            .radius(radius::SM)
            .padding(space::S1)
            .gap(2.0)
            .children(body),
    )
}

fn workspace_popover(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    if !s.workspace_picker.open {
        return;
    }
    let sessions = visible_sessions(&s.sidebar_sessions(), now_ms(), &s.prefs.archived_sessions);
    let rows: Vec<El> = workspace_options(&sessions, &s.cfg.workspace, s.workspace_home.as_deref())
        .into_iter()
        .enumerate()
        .map(|(index, option)| {
            let current = option.workspace == s.cfg.workspace;
            let workspace = option.workspace.clone();
            let count = match option.sessions {
                0 => "no sessions".to_owned(),
                1 => "1 session".to_owned(),
                n => format!("{n} sessions"),
            };
            row()
                .key(format!("workspace-option-{index}"))
                .role("button")
                .label(format!("Open project {}", option.label))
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
                    s.workspace_picker.open = false;
                    s.open_workspace(&workspace);
                })
                .child(
                    icon(
                        if current {
                            &icons::FOLDER_OPEN
                        } else {
                            &icons::FOLDER
                        },
                        14.0,
                    )
                    .color(if current { t.accent_text } else { t.text3 }),
                )
                .child(
                    text(option.label)
                        .font(type_::LABEL)
                        .color(if current { t.accent_text } else { t.text })
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(text(count).font(mono_ui()).color(t.text3))
        })
        .collect();
    let open_new = row()
        .key("workspace-open-new")
        .role("button")
        .label("Open a new project")
        .w_full()
        .px(space::S3)
        .py(7.0)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .hover(t.elevated)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.workspace_picker.open = false;
            crate::open_new_project(s, tx);
        })
        .child(icon(&icons::FOLDER_PLUS, 14.0).color(t.text3))
        .child(
            text("Open a new project")
                .font(type_::LABEL)
                .color(t.text)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    rune_kit::Popover::new("workspace-picker")
        .anchor_key("workspace-title")
        .open(true)
        .width(340.0)
        .title("Projects")
        .on_close(|s: &mut App| s.workspace_picker.open = false)
        .child(
            col()
                .key("workspace-picker-body")
                .w_full()
                .gap(2.0)
                .child(
                    col()
                        .key("workspace-options")
                        .w_full()
                        .max_h(320.0)
                        .scroll(ScrollSpec::default())
                        .gap(2.0)
                        .children(rows),
                )
                .child(
                    el().key("workspace-picker-separator")
                        .w_full()
                        .h(1.0)
                        .fill(t.border),
                )
                .child(open_new),
        )
        .build(k, layer);
}

fn workspace_header(
    t: &Theme,
    group_index: usize,
    key: &str,
    workspace: Option<&std::path::Path>,
    label: &str,
    active: bool,
    collapsed: bool,
) -> El {
    let toggle_key = key.to_owned();
    let mut header = row()
        .key(format!("workspace-header-{group_index}"))
        .w_full()
        .px(space::S2)
        .py(space::S1)
        .radius(radius::SM)
        .gap(space::S2)
        .center_y()
        .hover_group()
        .child(
            text(label.to_owned())
                .font(type_::SECTION)
                .color(if active { t.text2 } else { t.text3 })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if let Some(workspace) = workspace {
        let workspace = workspace.to_path_buf();
        header = header.child(
            workspace_header_button(
                t,
                format!("workspace-new-{group_index}"),
                format!("New conversation in {label}"),
            )
            .group_opacity(0.0, 1.0)
            .on_press(move |s: &mut App| {
                crate::open_new_session(s, Some(workspace.clone()));
            })
            .child(icon(&icons::CIRCLE_PLUS, 15.0).color(t.text3)),
        );
    }
    header.child(
        workspace_header_button(
            t,
            format!("workspace-toggle-{group_index}"),
            format!(
                "{} workspace {}",
                if collapsed { "Expand" } else { "Collapse" },
                label
            ),
        )
        .group_opacity(if collapsed { 1.0 } else { 0.0 }, 1.0)
        .on_press(move |s: &mut App| s.toggle_workspace_collapsed(&toggle_key))
        .child(
            icon(
                if collapsed {
                    &icons::CHEVRON_RIGHT
                } else {
                    &icons::CHEVRON_DOWN
                },
                15.0,
            )
            .color(t.text3),
        ),
    )
}

/// One hover-revealed control at the end of a workspace header.
fn workspace_header_button(t: &Theme, key: String, label: String) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .size(22.0, 22.0)
        .center()
        .radius(radius::SM)
        .fill(Color::TRANSPARENT)
        .hover(t.elevated)
        .press(t.border)
}

fn older_sessions_row(
    t: &Theme,
    group_index: usize,
    key: &str,
    hidden: usize,
    expanded: bool,
) -> El {
    let toggle_key = key.to_owned();
    let label = if expanded {
        "Hide older sessions".to_owned()
    } else {
        match hidden {
            1 => "Show 1 older session".to_owned(),
            n => format!("Show {n} older sessions"),
        }
    };
    row()
        .key(format!("older-sessions-{group_index}"))
        .role("button")
        .label(label.clone())
        .w_full()
        .pl(space::S2 + 14.0 + space::S2)
        .pr(space::S2)
        .center_y()
        .hover_group()
        .press_color(t.text)
        .on_press(move |s: &mut App| s.toggle_older_sessions(&toggle_key))
        .child(
            text(label)
                .font(type_::LABEL)
                .color(t.text3)
                .group_color(t.text2)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn session_row(
    s: &App,
    t: &Theme,
    k: &rune_kit::Kit,
    sessions: &[crate::state::SessionRow],
    index: usize,
    show_workspace: bool,
) -> El {
    let session = &sessions[index];
    let path = session.path.clone();
    let key = session.path.to_string_lossy().into_owned();
    let active = session.active;
    let running = s.session_busy(&key) || (active && s.turn_pending());
    let outcome = s.session_outcome(&key);
    let drafted = s.session_has_draft(&key);
    let default_title = one_line(&session.title);
    let title = one_line(s.session_title(&key, &default_title));
    let editing = s
        .renaming_session
        .as_ref()
        .is_some_and(|rename| rename.key == key);
    let metadata = ago_text(session.saved_ms);
    let bg = if active {
        t.elevated
    } else {
        Color::TRANSPARENT
    };
    let mut row = row()
        .key(format!("session-{index}"))
        .w_full()
        .pl(space::S2 + 14.0 + space::S2)
        .pr(space::S2)
        .py(6.0)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .fill(bg)
        .hover(t.elevated);
    if !editing {
        let press_key = key.clone();
        let press_path = path.clone();
        let temp_draft = crate::state::is_temp_draft_key(&press_key);
        row = row.on_press(move |s: &mut App| {
            if temp_draft {
                crate::switch_to_draft(s, &press_key);
            } else if s.multi_session && s.is_session_open(&press_key) {
                crate::switch_to_open_session(s, &press_key);
            } else if !s.loading_session {
                crate::state::resume_session(s, press_key.clone(), press_path.clone());
            }
        });
        if !temp_draft {
            let menu_key = key.clone();
            let menu_title = title.clone();
            let menu_default_title = default_title.clone();
            row = row.on_secondary_press(
                move |s: &mut App, press: rune::PointerPress, _tx: &mut Tx| {
                    s.session_menu = Some(crate::state::SessionMenu {
                        key: menu_key.clone(),
                        title: menu_title.clone(),
                        default_title: menu_default_title.clone(),
                        point: press,
                    });
                },
            );
        }
    }
    let mut content = col().grow(1.0).min_w(0.0).gap(2.0);
    content = if editing {
        let edit = &s
            .renaming_session
            .as_ref()
            .expect("the rename field is open")
            .edit;
        content.child(
            TextInput::new(edit)
                .label("Session name")
                .plain()
                .width(None)
                .select_all_on_focus(true)
                .without_field_menu()
                .on_edit_opt(|s: &mut App| {
                    s.renaming_session.as_mut().map(|rename| &mut rename.edit)
                })
                .on_submit(|s: &mut App, _tx: &mut Tx| s.commit_session_rename())
                .on_blur(|s: &mut App, _tx: &mut Tx| s.commit_session_rename())
                .on_key(|s: &mut App, ev: &rune::KeyEvent, _tx: &mut Tx| {
                    if ev.key == rune::Key::Escape {
                        s.cancel_session_rename();
                        true
                    } else {
                        false
                    }
                })
                .build(k)
                .w_full()
                .min_w(0.0),
        )
    } else {
        content.child(
            text(title)
                .font(type_::LABEL)
                .truncate()
                .w_full()
                .min_w(0.0)
                .color(if active { t.accent_text } else { t.text }),
        )
    };
    let (status, status_color) = if running {
        ("Running".to_owned(), t.running)
    } else if let Some(outcome) = outcome {
        let (label, color) = match outcome {
            crate::state::TurnOutcome::Done => ("Done", t.ok),
            crate::state::TurnOutcome::Failed => ("Failed", t.error),
            crate::state::TurnOutcome::Interrupted => ("Interrupted", t.warn),
        };
        (label.to_owned(), color)
    } else if drafted {
        ("Drafted".to_owned(), t.info)
    } else {
        (metadata, t.text3)
    };
    content = if show_workspace {
        let project = workspace_label(session.workspace.as_deref(), s.workspace_home.as_deref());
        content.child(
            rune::row()
                .w_full()
                .min_w(0.0)
                .gap(space::S2)
                .center_y()
                .justify_between()
                .child(
                    text(project)
                        .font(type_::MONO_CAPTION.mono())
                        .color(t.text3)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(status)
                        .font(type_::MONO_CAPTION.mono())
                        .color(status_color),
                ),
        )
    } else {
        content.child(
            text(status)
                .font(type_::MONO_CAPTION.mono())
                .color(status_color)
                .truncate()
                .w_full(),
        )
    };
    row = row.child(content);
    row
}

/// The sidebar's session context menu. It mounts over the sidebar's own
/// trigger element and closes on an outside press, Escape, or a pick.
fn session_menu(s: &App, _t: &Theme, k: &rune_kit::Kit, trigger: El, layer: &mut Vec<El>) -> El {
    let Some(menu) = &s.session_menu else {
        return trigger;
    };
    let key = menu.key.clone();
    let title = menu.title.clone();
    let default_title = menu.default_title.clone();
    let filed = s.session_archived(&menu.key);
    let archive_key = menu.key.clone();
    context_menu("session-menu", trigger, Some(menu.point))
        .item(
            rune_kit::MenuItem::new("Rename").on_select(move |s: &mut App| {
                s.begin_session_rename(&key, &title, &default_title);
            }),
        )
        .item(
            rune_kit::MenuItem::new(if filed { "Unarchive" } else { "Archive" }).on_select(
                move |s: &mut App| {
                    if filed {
                        s.unarchive_session(&archive_key);
                    } else {
                        s.archive_session(&archive_key);
                    }
                },
            ),
        )
        .on_close(|s: &mut App| s.session_menu = None)
        .build(k, layer)
}

// --- Main pane -----------------------------------------------------------

fn transcript(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let mut content = col()
        .key("transcript-content")
        .w_full()
        .max_w(MESSAGE_FRAME_W)
        .self_center()
        .min_w(0.0)
        .selection_group(true)
        .px(MESSAGE_PAD_X)
        .pt(space::S3)
        .pb(space::S3);
    if s.rows.is_empty() && s.live.is_none() && !s.turn_pending() && s.activity.is_empty() {
        content = content.child(empty_state(s, t, k));
    } else {
        let live_shown = s.live.as_ref().is_some_and(|live| !live.text.is_empty());
        let count = s.rows.len() + usize::from(live_shown) + s.queued.len();
        if count > 0 {
            let row_theme = *t;
            let row_kit = k.clone();
            content = content.child(
                col()
                    .key("transcript-rows")
                    .w_full()
                    .min_w(0.0)
                    .gap(10.0)
                    .growth(GrowthSpec::default())
                    .virtual_rows_key_with(
                        count,
                        72.0,
                        |_: &App, index, emit| row_key(index, emit),
                        move |s: &App, index| {
                            transcript_row(s, &row_theme, &row_kit, index, live_shown)
                        },
                    ),
            );
        }
    }

    // The bar attaches after the content child: it wraps the
    // viewport as built, so the content must be inside it first.
    col()
        .key("transcript")
        .w_full()
        .min_w(0.0)
        .scroll(ScrollSpec::stick_bottom())
        .grow(1.0)
        .min_h(0.0)
        .child(content)
        .scroll_bar_styled(rune_kit::ScrollBarStyle::from_kit(k).always_visible())
}

fn main_pane(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let transcript = transcript(s, t, k);
    let mut parts = Vec::new();
    parts.push(transcript);
    parts.push(live_activity(s, t, k));
    parts.push(composer(s, t, k));
    col()
        .key("main")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.ground)
        // A dropped image file attaches, same as the paperclip pick.
        .on_drop_files(|s: &mut App, paths: &[std::path::PathBuf], _tx: &mut Tx| {
            if !s.vision_enabled() {
                s.notices.push(crate::state::Notice {
                    text: "this agent or model does not accept images".to_owned(),
                    kind: crate::state::NoticeKind::Info,
                });
                return;
            }
            let room = 6usize.saturating_sub(s.pending.len());
            for path in paths.iter().take(room) {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "dropped image".to_owned());
                match std::fs::read(path) {
                    Ok(bytes) => attach_bytes(s, &name, &bytes),
                    Err(_) => s.notices.push(crate::state::Notice {
                        text: format!("cannot read {name}"),
                        kind: crate::state::NoticeKind::Error,
                    }),
                }
            }
        })
        .children(parts)
}

/// The transcript's first screen: the welcome, or the onboarding when
/// no provider is usable yet.
fn empty_state(s: &App, t: &Theme, _k: &rune_kit::Kit) -> El {
    let environment = s.active_environment().cloned();
    let onboarding = s.backend.is_none() && environment.is_none();
    let remote_disconnected = s.backend.is_none() && environment.is_some();
    let mut parts: Vec<El> = Vec::new();
    parts.push(el().key("empty-mark").size(72.0, 72.0).pixels(&logo()));
    let project = s
        .cfg
        .workspace
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "your project".into());
    let headline = TextStyle::new(22.0, 700.0);
    parts.push(
        text(if onboarding {
            "Welcome to Rhema.".to_owned()
        } else {
            format!("Dream, shape and raise {project}.")
        })
        .font(headline)
        .color(t.text),
    );
    if remote_disconnected {
        let environment = environment.expect("remote_disconnected implies an environment");
        parts.push(
            text(if s.environment_connecting {
                format!("Connecting to {}…", environment.host)
            } else if s.reconnect_due.is_some() {
                format!("Reconnecting to {}…", environment.host)
            } else {
                "The remote broker is not connected.".to_owned()
            })
            .font(type_::BODY)
            .color(t.text2)
            .wrap(),
        );
    }
    if remote_disconnected && !s.environment_connecting {
        parts.push(
            el().key("refresh-connection")
                .role("button")
                .label("Refresh connection")
                .h(30.0)
                .px(space::S3)
                .center_y()
                .gap(6.0)
                .radius(radius::SM)
                .fill(t.accent)
                .hover(t.accent.alpha(0.85))
                .on_press(|s: &mut App| s.refresh_connection())
                .child(icon(&icons::REFRESH_CW, 14.0).color(t.on_accent))
                .child(
                    text("Refresh connection")
                        .font(type_::LABEL)
                        .color(t.on_accent),
                ),
        );
    }
    if onboarding {
        parts.push(
            text(
                "No provider is connected yet. Add one - an API key or a local server -\nand the session starts right away.",
            )
            .font(type_::BODY)
            .color(t.text2)
            .wrap(),
        );
    }
    if onboarding {
        parts.push(
            el().key("onboarding-cta")
                .role("button")
                .label("Open settings, Providers")
                .h(30.0)
                .px(space::S3)
                .center_y()
                .radius(radius::SM)
                .fill(t.accent)
                .hover(t.accent.alpha(0.85))
                .on_press(|s: &mut App| {
                    s.settings_open = true;
                    s.settings.section = SettingsSection::Providers;
                })
                .child(
                    text("Open settings, Providers")
                        .font(type_::LABEL)
                        .color(t.on_accent),
                ),
        );
    }
    col()
        .key("empty-state")
        .w_full()
        .items_center()
        .pt(56.0)
        .px(8.0)
        .gap(12.0)
        .children(parts)
}

// --- Rows ----------------------------------------------------------------

/// A stable key for transcript row `index`, written into a stack buffer so
/// keying a long history allocates nothing.
fn row_key(index: usize, emit: &mut dyn FnMut(&str)) {
    let mut buf = [0u8; 24];
    buf[0] = b'r';
    let mut digits = [0u8; 20];
    let mut n = index;
    let mut len = 0;
    loop {
        digits[len] = b'0' + (n % 10) as u8;
        len += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for (i, digit) in digits[..len].iter().rev().enumerate() {
        buf[1 + i] = *digit;
    }
    if let Ok(key) = std::str::from_utf8(&buf[..1 + len]) {
        emit(key);
    }
}

/// One transcript row: history rows, then the streaming answer, then
/// queued prompts. `index` addresses the combined list.
fn transcript_row(s: &App, t: &Theme, k: &rune_kit::Kit, index: usize, live_shown: bool) -> El {
    if index < s.rows.len() {
        return row_view(s, t, k, &s.rows[index], index);
    }
    let after_rows = index - s.rows.len();
    if live_shown && after_rows == 0 {
        let Some(live) = &s.live else {
            return el();
        };
        return col()
            .key("live-assistant")
            .w_full()
            .child(assistant_content(
                s,
                t,
                k,
                live.text.as_str(),
                "live-content",
            ));
    }
    let queued_index = after_rows - usize::from(live_shown);
    let Some(queued) = s.queued.get(queued_index) else {
        return el();
    };
    user_row(
        s,
        t,
        k,
        &queued.prompt,
        &queued.sent,
        s.rows.len() + queued_index,
    )
}

fn row_view(s: &App, t: &Theme, k: &rune_kit::Kit, row_data: &Row, index: usize) -> El {
    let _ = s;
    match row_data {
        Row::User { text, images } => user_row(s, t, k, text, images, index),
        Row::Assistant { text, .. } => col()
            .key(format!("assistant-{index}"))
            .w_full()
            .min_w(0.0)
            .child(assistant_content(
                s,
                t,
                k,
                text.as_str(),
                &format!("assistant-{index}-content"),
            )),
        Row::Tool(tool) => tool_row(s, t, tool, index),
        Row::Meta(note) => text(note.clone())
            .key(format!("meta-{index}"))
            .font(mono_ui())
            .color(t.text3)
            .wrap_anywhere()
            .pt(4.0),
        Row::Automatic(line) => col()
            .key(format!("automatic-{index}"))
            .w_full()
            .px(space::S3)
            .py(space::S2)
            .radius(radius::MD)
            .fill(t.surface)
            .border(1.0, t.border)
            .child(
                text(line.split_whitespace().collect::<Vec<_>>().join(" "))
                    .font(type_::LABEL)
                    .color(t.text2)
                    .wrap_anywhere(),
            ),
        Row::TurnError(err) => col()
            .key(format!("error-{index}"))
            .w_full()
            .gap(4.0)
            .px(space::S3)
            .py(space::S2)
            .radius(radius::MD)
            .fill(t.error.alpha(0.10))
            .child(text("turn failed").font(type_::SECTION).color(t.error))
            .child(text(err.clone()).font(type_::LABEL).color(t.error).wrap()),
    }
}

const ATTACHMENT_MAX_WIDTH: f32 = 132.0;
const ATTACHMENT_MAX_HEIGHT: f32 = 96.0;

fn attachment_tile_size(pixel_size: (u32, u32)) -> (f32, f32) {
    let (width, height) = pixel_size;
    if width == 0 || height == 0 {
        return (ATTACHMENT_MAX_WIDTH, ATTACHMENT_MAX_HEIGHT);
    }
    let scale = (ATTACHMENT_MAX_WIDTH / width as f32).min(ATTACHMENT_MAX_HEIGHT / height as f32);
    (width as f32 * scale, height as f32 * scale)
}

fn user_row(
    s: &App,
    t: &Theme,
    k: &rune_kit::Kit,
    prompt: &str,
    images: &[crate::state::SentImage],
    index: usize,
) -> El {
    let mut bubble = col()
        .key(format!("user-{index}"))
        .max_w(560.0)
        .min_w(0.0)
        .self_end()
        .radius(14.0)
        .fill(t.bubble);
    if !images.is_empty() {
        const IMAGES_PER_ROW: usize = 3;
        let mut strip = col().key(format!("user-images-{index}")).gap(space::S2);
        // Four tiles would exceed the bubble once gaps and padding are included.
        for (row_index, chunk) in images.chunks(IMAGES_PER_ROW).enumerate() {
            let mut image_row = row()
                .key(format!("user-images-{index}-{row_index}"))
                .gap(space::S2);
            for (n, image) in chunk.iter().enumerate() {
                let n = row_index * IMAGES_PER_ROW + n;
                let preview = s.previews.get(&image.b64);
                let (width, height) =
                    attachment_tile_size(preview.map(rune::Pixels::size).unwrap_or((0, 0)));
                let mut tile = el()
                    .key(format!("user-image-{index}-{n}"))
                    .size(width, height)
                    .radius(radius::SM)
                    .fill(t.surface)
                    .border(1.0, t.border);
                if let Some(preview) = preview {
                    let pixels = preview.clone();
                    let (width, height) = preview.size();
                    let natural = [width.max(1) as f32, height.max(1) as f32];
                    tile = tile
                        .pixels(preview)
                        .focusable(true)
                        .role("button")
                        .label("Enlarge attached image")
                        .on_press(move |s: &mut App, _tx: &mut Tx| {
                            s.open_image(crate::state::ViewingImage {
                                alt: "Attached image".to_owned(),
                                pixels: pixels.clone(),
                                natural,
                            });
                        });
                }
                image_row = image_row.child(tile);
            }
            strip = strip.child(image_row);
        }
        bubble = bubble.child(strip.px(space::S3).pt(space::S2));
    }
    bubble.child(
        text(prompt.to_owned())
            .font(content_style(s, k))
            .color(t.text)
            .selectable(true)
            .wrap_anywhere()
            .px(space::S3)
            .py(space::S2)
            .max_w(560.0)
            .self_end(),
    )
}

fn tool_row(s: &App, t: &Theme, tool: &crate::state::ToolRow, index: usize) -> El {
    let is_bash = tool.name == "bash";
    let failed = tool.error || tool.exit.is_some_and(|code| code != 0);

    // One line per call: the sentence the command reads as, or the
    // raw command when no intent models it. Quieter than assistant
    // prose and indented under it, like the terminal's own tool lines.
    // A sudo/doas command reads bold and warn-yellow, rhema-code's
    // elevated mark; a failed call ends with a red `Failed.`
    let command = is_bash
        .then(|| tool.pretty_args())
        .filter(|command| !command.trim().is_empty());
    let title = tool.display_title();
    let lines: Vec<(&'static rune::Icon, String, bool)>;
    let label_mono;
    if let Some((icon, label)) =
        crate::intents::native_summary(&tool.name, &tool.args, &tool.output)
    {
        lines = vec![(icon, label, false)];
        label_mono = false;
    } else if let Some(interpretations) =
        command.as_deref().and_then(crate::intents::interpretations)
    {
        lines = interpretations
            .into_iter()
            .map(|interpretation| {
                (
                    interpretation.icon,
                    interpretation.label,
                    interpretation.elevated,
                )
            })
            .collect();
        label_mono = false;
    } else {
        label_mono = command.is_none() && title.is_none();
        let label = if let Some(command) = command.as_deref() {
            format!("Ran command {command}")
        } else {
            tool.label()
        };
        let label = if label.trim().is_empty() {
            tool.name.clone()
        } else {
            label
        };
        lines = vec![(&icons::SQUARE_TERMINAL, label, false)];
    }

    // A bash `see` call shows the model pictures; surface the same files
    // under the tool row. Staged markers name the files the shell
    // actually read, which also covers paths built from variables.
    let viewed = if is_bash && !tool.running {
        crate::intents::shown_images(
            command.as_deref().unwrap_or_default(),
            &tool.output,
            !failed,
        )
    } else {
        Vec::new()
    };

    let line_count = lines.len();

    let mut column = col()
        .key(format!("tool-{index}"))
        .w_full()
        .pl(26.0)
        .py(2.0)
        .gap(2.0);
    for (n, (line_icon, mut line_label, elevated)) in lines.into_iter().enumerate() {
        if elevated {
            line_label.push_str("  ·  elevated");
        }
        let label_style = if label_mono {
            mono_ui()
        } else if elevated {
            TextStyle {
                weight: 700.0,
                ..type_::LABEL
            }
        } else {
            type_::LABEL
        };
        let mut line_row = row()
            .key(format!("tool-line-{index}-{n}"))
            .w_full()
            .gap(10.0)
            .center_y()
            .child(icon(line_icon, 12.0).color(if elevated { t.warn } else { t.text3 }))
            .child(
                text(line_label.replace('\n', " "))
                    .font(label_style)
                    .color(if elevated {
                        t.warn
                    } else if tool.running {
                        t.running
                    } else {
                        t.text2
                    })
                    .min_w(0.0)
                    .truncate(),
            );
        if failed && n + 1 == line_count {
            line_row = line_row.child(text("Failed.").font(type_::LABEL).color(t.error));
        }
        column = column.child(line_row);
    }
    if !viewed.is_empty() {
        let items: Vec<crate::gallery::GalleryItem> = viewed
            .into_iter()
            .map(|path| crate::gallery::GalleryItem {
                alt: path.clone(),
                src: path,
            })
            .collect();
        let session = s.active_session.as_deref().unwrap_or("");
        let key = format!("{session}:tool-{index}-images");
        column = column.child(crate::gallery::view(s, t, &items, &key).pt(space::S2));
    }
    column
}

// --- Live work + composer ------------------------------------------------

/// Live work stays outside the transcript and outlives the foreground
/// turn. Subagents pin first, then at most four shells, as in the TUI.
/// The region scrolls at a bounded height so it cannot displace the composer.
fn live_activity(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    if s.activity.is_empty() {
        return el();
    }
    let mut rows = col()
        .key("live-activity-content")
        .w_full()
        .max_w(MESSAGE_FRAME_W)
        .self_center()
        .px(MESSAGE_PAD_X)
        .pt(space::S2)
        .gap(4.0);
    for subagent in &s.activity.subagents {
        rows = rows.child(live_subagent_row(t, subagent));
    }
    for job in s.activity.jobs.iter().take(4) {
        rows = rows.child(live_job_row(t, job));
    }
    col()
        .key("live-activity")
        .w_full()
        .max_h(144.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(rows)
        .scroll_bar_styled(rune_kit::ScrollBarStyle::from_kit(k))
}

fn live_subagent_row(t: &Theme, subagent: &LiveSubagent) -> El {
    let mut details = Vec::new();
    if let Some(context) = subagent.context_tokens {
        let mut figure = format_tokens(Some(context));
        if let Some(window) = subagent.context_window {
            figure.push_str(&format!("/{}", format_tokens(Some(window))));
        }
        details.push(figure);
    }
    if let Some(cost) = subagent.cost_usd {
        details.push(cost_text(cost));
    }
    details.push(live_elapsed(subagent.started_ms));
    let phase = one_line(&subagent.phase);
    let phase = if phase.is_empty() {
        "running".to_owned()
    } else {
        phase
    };
    let identity = crate::intents::subagent_label(&subagent.id);
    let phase_end = identity.len() + " · ".len() + phase.len();
    let line = format!("{identity} · {phase} · {}", details.join(" · "));
    row()
        .key(format!("live-subagent-{}", subagent.id))
        .w_full()
        .min_h(24.0)
        .pl(4.0)
        .gap(4.0)
        .center_y()
        .child(icon(&icons::BETA, 13.0).color(t.text3))
        .child(
            Spinner::new()
                .size(12.0)
                .color(t.info)
                .build(&palette::kit(*t)),
        )
        .child(
            text(line)
                .font(mono_ui())
                .color(t.text3)
                .spans([
                    rune::Span::new(0, identity.len()).color(t.info),
                    rune::Span::new(identity.len(), phase_end).color(t.running),
                ])
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
}

fn live_job_row(t: &Theme, job: &LiveJob) -> El {
    let identity = job.run_key.as_deref().unwrap_or(&job.id);
    let command = one_line(&job.command);
    let status = one_line(&job.status);
    let status = if status.is_empty() {
        "running".to_owned()
    } else {
        status
    };
    let line = format!("{command} · {status} {}", live_elapsed(job.started_ms));
    let status_end = line.len();
    row()
        .key(format!("live-job-{identity}"))
        .w_full()
        .min_h(24.0)
        .pl(4.0)
        .gap(4.0)
        .center_y()
        .child(icon(&icons::PLAY, 12.0).color(t.text3))
        .child(
            text(line)
                .font(mono_ui())
                .color(t.text)
                .spans([rune::Span::new(command.len(), status_end).color(t.running)])
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
}

pub(crate) fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn live_elapsed(started_ms: u64) -> String {
    format_elapsed(now_ms().saturating_sub(started_ms))
}

fn format_elapsed(elapsed_ms: u64) -> String {
    let secs = elapsed_ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}min {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}min", secs / 3600, (secs % 3600) / 60)
    }
}

fn cost_text(cost: f64) -> String {
    if cost >= 0.01 || cost == 0.0 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.4}")
    }
}

fn composer_cancels(turn_pending: bool, has_prompt: bool) -> bool {
    turn_pending && !has_prompt
}

fn composer(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let running = s.running;
    let has_prompt = !s.composer.text.trim().is_empty() || !s.pending.is_empty();
    let cancelling = composer_cancels(s.turn_pending(), has_prompt);
    let border = if running { t.border_strong } else { t.accent };
    let placeholder = if s.backend.is_some() {
        "What should we shape?"
    } else {
        "Connect a provider to start…"
    };
    let field = rune::text_input(&s.composer, content_style(s, k))
        .key("composer-input")
        .label("Prompt")
        .w_full()
        // The line box is shorter than the 28 pt controls at the default
        // text size. Sharing their minimum height keeps the text on their line.
        .min_h(28.0)
        .placeholder(placeholder, t.text3)
        .color(t.text)
        .on_edit(|s: &mut App| &mut s.composer)
        .on_input_change(|s: &mut App, _tx: &mut Tx| {
            crate::persist_drafts(s);
            crate::slash::edited(s);
        })
        // The completion list owns these keys while it has rows; the
        // rest reaches the text field as usual.
        .on_key_preview(crate::slash::key)
        .on_submit(|s: &mut App, tx: &mut Tx| submit(s, tx))
        // A pasted image attaches instead of landing in the text;
        // plain text still pastes as usual (false falls through).
        .on_input_paste(
            |s: &mut App, content: &rune::ClipboardContent, _tx: &mut Tx| {
                let Some(image) = content.image() else {
                    return false;
                };
                if !s.vision_enabled() {
                    s.notices.push(crate::state::Notice {
                        text: "this agent or model does not accept images".to_owned(),
                        kind: crate::state::NoticeKind::Info,
                    });
                    return true;
                }
                attach_bytes(s, "pasted image.png", image.png());
                true
            },
        );
    // One line at rest, growing to three, scrolling inside past that
    // with the caret kept in view.
    let input = rune::auto_grow(field, 1, 3);

    let can_attach = s.backend.is_some();
    let attach = el()
        .key("attach")
        .role("button")
        .label("Attach images")
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .on_press(pick_images)
        .child(icon(&icons::PAPERCLIP, 14.0).color(if can_attach { t.text2 } else { t.text3 }));

    let send_button = el()
        .key("send")
        .role("button")
        .label(if cancelling { "Cancel" } else { "Send" })
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .fill(if cancelling {
            Color::TRANSPARENT
        } else {
            t.accent
        })
        .hover(if cancelling {
            Color::TRANSPARENT
        } else {
            t.accent.alpha(0.85)
        })
        .on_press(move |s: &mut App, tx: &mut Tx| {
            if cancelling {
                cancel(s);
            } else {
                submit(s, tx);
            }
        })
        .child(
            icon(
                if cancelling {
                    &icons::X
                } else {
                    &icons::ARROW_UP
                },
                15.0,
            )
            .color(if cancelling { t.text2 } else { t.on_accent }),
        );

    col()
        .key("composer")
        .w_full()
        .px(MESSAGE_PAD_X)
        .pt(space::S3)
        .pb(space::S2)
        .child(
            col()
                .key("composer-box")
                .w_full()
                .max_w(MESSAGE_COLUMN_W)
                .self_center()
                .pl(space::S2)
                .pr(6.0)
                .py(6.0)
                .gap(6.0)
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, border)
                // The slash completion list opens upward out of the input.
                .children(crate::slash::popup(s, t, k))
                .children((!s.pending.is_empty()).then(|| {
                    row().key("pending-strip").w_full().gap(space::S2).children(
                        s.pending
                            .iter()
                            .enumerate()
                            .map(|(n, image)| pending_chip(t, image, n)),
                    )
                }))
                .child(
                    row()
                        .key("composer-line")
                        .w_full()
                        .items_end()
                        .gap(space::S1)
                        .child(attach.py(2.0))
                        .child(input.grow(1.0).min_w(0.0))
                        .child(send_button.pb(1.0)),
                ),
        )
}

/// One picked image waiting in the composer: its thumbnail with a
/// remove badge.
fn pending_chip(t: &Theme, image: &crate::state::PendingImage, n: usize) -> El {
    rune::col()
        .key(format!("pending-{n}"))
        .role("button")
        .label(format!("Remove {}", image.name))
        .size(44.0, 44.0)
        .items_end()
        .pt(2.0)
        .pr(2.0)
        .radius(radius::SM)
        .fill(t.surface)
        .border(1.0, t.border)
        .hover(t.border_strong)
        .on_press(move |s: &mut App| {
            s.pending.remove(n);
            crate::persist_drafts(s);
        })
        .pixels_fit(&image.preview, rune::SurfaceFit::Fit)
        .child(
            icon(&icons::X, 9.0)
                .color(t.text)
                .radius(7.0)
                .fill(t.ground.alpha(0.9)),
        )
}

/// Opens the image picker and attaches the chosen files to the next prompt.
pub(crate) fn pick_images(s: &mut App, tx: &mut Tx) {
    if !s.vision_enabled() {
        s.notices.push(crate::state::Notice {
            text: "this agent or model does not accept images".to_owned(),
            kind: crate::state::NoticeKind::Info,
        });
        return;
    }
    let options = rune::FileDialogOptions {
        title: "Attach images".into(),
        filters: vec![(
            "Images".into(),
            ["png", "jpg", "jpeg", "gif", "webp"]
                .iter()
                .map(|ext| (*ext).to_owned())
                .collect(),
        )],
        ..Default::default()
    };
    tx.pick_files(
        options,
        |s: &mut App, answer: rune::FileHandlesResult, _tx: &mut Tx| {
            let Ok(Some(handles)) = answer else {
                return;
            };
            let room = 6usize.saturating_sub(s.pending.len());
            for handle in handles.into_iter().take(room) {
                attach_file(s, &handle);
            }
        },
    );
}

/// Reads a picked file into the pending strip.
fn attach_file(s: &mut App, handle: &rune::FileHandle) {
    let name = handle.name().to_owned();
    let Ok(bytes) = handle.read_bytes() else {
        s.notices.push(crate::state::Notice {
            text: format!("cannot read {name}"),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    };
    attach_bytes(s, &name, &bytes);
}

/// Puts one image's bytes in the pending strip: sniffed, base64 for
/// the provider, a preview for the chip. The pick dialog, a clipboard
/// paste, and a file drop all land here.
fn attach_bytes(s: &mut App, name: &str, bytes: &[u8]) {
    const MAX_BYTES: usize = 15 * 1024 * 1024;
    if bytes.len() > MAX_BYTES {
        s.notices.push(crate::state::Notice {
            text: format!("{name} is over 15 MB"),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    let Some(media) = rhema_core::message::ImageMediaType::sniff(bytes) else {
        s.notices.push(crate::state::Notice {
            text: format!("{name} is not a PNG, JPEG, GIF, or WebP"),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    };
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    let preview = s
        .images
        .as_ref()
        .map(|cache| cache.load(bytes).pixels().clone())
        .unwrap_or_default();
    s.pending.push(crate::state::PendingImage {
        name: name.to_owned(),
        media,
        b64,
        preview,
    });
    crate::persist_drafts(s);
}

fn submit(s: &mut App, tx: &mut Tx) {
    // A highlighted completion row takes Enter first, the way the
    // terminal's palette does: its completed text is what runs.
    let prompt = crate::slash::highlighted_completion(s)
        .unwrap_or_else(|| s.composer.text.trim().to_owned());
    if crate::slash::is_slash_input(&prompt) && crate::slash::dispatch(s, &prompt, tx) {
        // The command ran in the window (or was declined in-band); the
        // input goes the way an accepted prompt's does.
        s.composer = rune::TextEdit::default();
        crate::persist_drafts(s);
        return;
    }
    submit_text(s, prompt);
}

/// Pushes the prompt as a sent row and hands it to the worker; the
/// path both the composer press and the test hook take. Pending
/// attachments ride along and the strip clears.
pub(crate) fn submit_text(s: &mut App, prompt: String) {
    if prompt.is_empty() && s.pending.is_empty() {
        return;
    }
    if s.backend.is_none() || s.environment_connecting {
        let text = if s.environment_connecting {
            "Wait for the environment switch to finish before sending."
        } else {
            "The agent is not connected."
        };
        s.notices.push(crate::state::Notice {
            text: text.to_owned(),
            kind: crate::state::NoticeKind::Info,
        });
        return;
    }
    let pending = std::mem::take(&mut s.pending);
    let pending_backup = pending.clone();
    let composer_backup = if s.composer.text.is_empty() {
        prompt.clone()
    } else {
        s.composer.text.clone()
    };
    s.composer = rune::TextEdit::default();
    crate::persist_drafts(s);
    // The bubble shows immediately, below the live answer when queued.
    let images: Vec<rhema_core::message::Image> = pending
        .iter()
        .map(|image| rhema_core::message::Image::new(image.media, image.b64.clone()))
        .collect();
    let sent: Vec<crate::state::SentImage> = pending
        .into_iter()
        .map(|image| {
            s.previews.insert(image.b64.clone(), image.preview);
            crate::state::SentImage::pending(image.b64)
        })
        .collect();
    let defer = s.turn_pending();
    let prompt_id = crate::state::next_prompt_id();
    crate::record_submission(s, prompt.clone(), sent, defer, prompt_id);
    if s.cmds
        .send(crate::state::Cmd::Submit {
            prompt,
            images,
            session: Some(s.active_session.clone().unwrap_or_default()),
            prompt_id,
            generation: Some(s.backend_generation),
        })
        .is_err()
    {
        if defer {
            s.queued.pop();
        } else {
            s.awaiting_turn = false;
            s.rows.pop();
        }
        // The send never reached the worker: give the unsent text and
        // attachments back instead of discarding what the user wrote.
        s.pending = pending_backup;
        let mut composer = rune::TextEdit::default();
        composer.replace_text(composer_backup);
        s.composer = composer;
        crate::persist_drafts(s);
        s.notices.push(crate::state::Notice {
            text: "the agent connection is closed".to_owned(),
            kind: crate::state::NoticeKind::Error,
        });
    }
}

/// Stops the foreground turn and drops prompts still waiting for their
/// own Running generation. The agent drains the same parked prompts.
pub(crate) fn cancel(s: &mut App) {
    s.queued.clear();
    // Keep an accepted, not-yet-running prompt pending until its
    // cancelled Running/Idle pair arrives. Otherwise a new prompt can
    // slip in and inherit the old turn's terminal update.
    s.cmds.send(crate::state::Cmd::Cancel).ok();
}

/// Decodes previews for pending attachments restored from disk, whose
/// pixel handles start empty.
pub(crate) fn hydrate_pending_previews(s: &mut App) {
    let Some(cache) = s.images.clone() else {
        return;
    };
    for image in &mut s.pending {
        if image.preview.size() == (0, 0) && !image.b64.is_empty() {
            let bytes = image.bytes();
            if !bytes.is_empty() {
                image.preview = cache.load(bytes).pixels().clone();
            }
        }
    }
}

/// Decodes previews for rows that came back with images and no
/// pixels yet: the worker has no image cache, the UI thread does.
pub(crate) fn hydrate_previews(s: &mut App) {
    let Some(cache) = s.images.as_ref() else {
        return;
    };
    let views = std::iter::once(&s.active).chain(s.open_sessions.values());
    let row_images = views
        .clone()
        .flat_map(|view| view.rows.iter())
        .filter_map(|row| match row {
            Row::User { images, .. } => Some(images),
            _ => None,
        })
        .flat_map(|images| images.iter());
    let queued_images =
        views.flat_map(|view| view.queued.iter().flat_map(|queued| queued.sent.iter()));
    let missing = row_images
        .chain(queued_images)
        .filter(|image| !s.previews.contains_key(&image.b64))
        .map(|image| (image.b64.clone(), image.bytes()))
        .collect::<Vec<_>>();
    for (b64, bytes) in missing {
        if !bytes.is_empty() {
            let pixels = cache.load(bytes).pixels().clone();
            s.previews.insert(b64, pixels);
        }
    }
}

// --- Status bar ----------------------------------------------------------

/// The full-width bar under the window. The sidebar section shows the
/// current profile; the main section shows the live agent state on the left
/// and the model, thinking effort, and session telemetry on the right.
fn status_bar(s: &App, t: &Theme) -> El {
    let mut right = row()
        .key("status-right")
        .h_full()
        .shrink_by(10.0)
        .min_w(0.0)
        .gap(space::S1)
        .center_y()
        .child(status_model(s, t))
        .children(status_effort(s, t));
    if s.backend.is_some() {
        if let Some(context) = status_context(s, t) {
            right = right.child(context);
        }
        right = right.child(status_cost(s, t));
        if let Some(allowance) = status_allowance(s, t) {
            right = right.child(allowance);
        }
    }

    let left = row()
        .key("status-left")
        .h_full()
        .shrink_by(100.0)
        .min_w(0.0)
        .gap(space::S1)
        .center_y()
        .children(status_state(s, t));

    let main = row()
        .key("status-main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .px(space::S3)
        .gap(space::S2)
        .center_y()
        .child(left)
        .child(spacer())
        .child(right);

    let mut bar = row()
        .key("status-bar")
        .w_full()
        .h(STATUS_H)
        .fill(t.surface)
        .border_sides([HAIR, 0.0, 0.0, 0.0], t.border);
    if s.sidebar_open {
        bar = bar.child(
            row()
                .key("status-sidebar")
                .w(SIDEBAR_W)
                .h_full()
                .px(space::S3)
                .center_y()
                .border_sides([0.0, HAIR, 0.0, 0.0], t.border)
                .child(status_profile(s, t)),
        );
    }
    bar.child(main)
}

/// One status bar item: full bar height, a click target that highlights on
/// hover when the caller gives it a press handler.
fn status_item(key: &'static str) -> El {
    row().key(key).h_full().px(space::S2).gap(6.0).center_y()
}

pub(crate) fn capitalize_first(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The current profile, shown in the sidebar section of the status bar.
fn status_profile(s: &App, t: &Theme) -> El {
    let name = s.active_profile_name();
    let label = capitalize_first(if name.is_empty() { "local" } else { name });
    status_item("status-profile")
        .role("button")
        .label("Profile settings".to_owned())
        .help(format!("Profile: {label}"))
        .max_w(SIDEBAR_W)
        .shrink_by(2.0)
        .radius(radius::SM)
        .hover(t.elevated)
        .press(t.border)
        .on_press(|s: &mut App| {
            s.settings_open = true;
            s.settings.section = SettingsSection::Profiles;
        })
        .child(
            text(label)
                .font(mono_ui())
                .color(t.text2)
                .min_w(0.0)
                .truncate(),
        )
}

/// The model picker item: provider mark, model name, and a chevron.
/// Clicking it opens the catalog popover above the bar.
fn status_model(s: &App, t: &Theme) -> El {
    let connected = s.backend.is_some();
    let has_model = s
        .backend
        .as_ref()
        .and_then(|backend| backend.model.as_deref())
        .is_some_and(|model| !model.is_empty());
    let qualified = s.model_qualified().unwrap_or_else(|| "no model".to_owned());
    status_item("status-model")
        .role("button")
        .label("Switch model".to_owned())
        .help(format!("Model: {qualified}"))
        .shrink()
        .min_w(0.0)
        .radius(radius::SM)
        .hover(t.elevated)
        .press(t.border)
        .on_press(|s: &mut App| {
            s.effort_picker = false;
            if s.backend.is_some() {
                if s.picker.open {
                    s.picker.open = false;
                } else {
                    s.picker.open_favorites();
                    if matches!(s.catalog, CatalogState::Idle | CatalogState::Failed(_)) {
                        s.catalog = CatalogState::Fetching;
                    }
                    // Refresh every open so a catalog that came up empty
                    // (or a provider added since) heals without a restart.
                    // Cache-ready rows stay visible until the reply lands.
                    if s.cmds.send(crate::state::Cmd::FetchCatalog).is_err()
                        && matches!(s.catalog, CatalogState::Fetching)
                    {
                        s.catalog =
                            CatalogState::Failed("The agent connection is closed.".to_owned());
                    }
                }
            } else {
                s.settings_open = true;
                s.settings.section = SettingsSection::Providers;
            }
        })
        .child(icon(active_provider_icon(s), 13.0).color(if connected { t.text2 } else { t.error }))
        .child(
            text(status_model_label(s))
                .font(mono_ui())
                .color(if has_model { t.text2 } else { t.error })
                .min_w(0.0)
                .truncate(),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(if connected { t.text3 } else { t.error }))
}

/// The thinking effort, shown only when the level changes the request.
fn status_effort(s: &App, t: &Theme) -> Option<El> {
    let word = effort_word(s.thinking)?;
    let open = s.effort_picker;
    Some(
        status_item("status-effort")
            .role("button")
            .label("Switch thinking effort".to_owned())
            .help(format!("Thinking effort: {word}"))
            .shrink()
            .min_w(0.0)
            .radius(radius::SM)
            .hover(t.elevated)
            .press(t.border)
            .on_press(move |s: &mut App| {
                s.picker.open = false;
                s.effort_picker = !open;
            })
            .child(icon(&icons::LIGHTBULB, 13.0).color(t.text3))
            .child(text(word).font(mono_ui()).color(t.text3))
            .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text3)),
    )
}

/// The named thinking levels the active model offers, in scale order.
/// Older brokers omit the list; offer every named level then.
pub(crate) fn effort_levels(s: &App) -> Vec<rhema_core::request::ThinkingEffort> {
    use rhema_core::request::ThinkingEffort as E;
    s.backend
        .as_ref()
        .map(|backend| backend.reasoning_levels.clone())
        .filter(|levels| !levels.is_empty())
        .unwrap_or_else(|| E::NAMED.to_vec())
}

/// Switches the session's thinking effort and closes the dropdown.
pub(crate) fn select_effort(s: &mut App, effort: rhema_core::request::ThinkingEffort) {
    if s.turn_pending() {
        s.notices.push(crate::state::Notice {
            text: "Wait for the current turn before changing the thinking effort.".to_owned(),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    if s.cmds.send(crate::state::Cmd::SetEffort(effort)).is_err() {
        s.notices.push(crate::state::Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    s.effort_picker = false;
}

/// The thinking-effort dropdown above the status bar.
fn effort_popover(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    if !s.effort_picker {
        return;
    }
    let current = s.thinking;
    let rows: Vec<El> = effort_levels(s)
        .into_iter()
        .enumerate()
        .map(|(index, effort)| {
            let word = effort_word(effort).unwrap_or("Default");
            let selected = effort == current;
            row()
                .key(format!("effort-option-{index}"))
                .role("button")
                .label(format!("Use {word} thinking effort"))
                .checked(selected)
                .w_full()
                .px(space::S3)
                .py(7.0)
                .gap(space::S2)
                .center_y()
                .radius(radius::SM)
                .fill(if selected {
                    t.accent.alpha(0.10)
                } else {
                    Color::TRANSPARENT
                })
                .hover(if selected {
                    t.accent.alpha(0.14)
                } else {
                    t.elevated
                })
                .on_press(move |s: &mut App| select_effort(s, effort))
                .child(
                    text(word)
                        .font(mono_ui())
                        .color(if selected { t.accent_text } else { t.text })
                        .grow(1.0),
                )
                .child(if selected {
                    icon(&icons::CHECK, 14.0).color(t.accent_text)
                } else {
                    el()
                })
        })
        .collect();
    rune_kit::Popover::new("effort-picker")
        .anchor_key("status-effort")
        .placement(rune_kit::Placement::TopEnd)
        .open(true)
        .width(200.0)
        .surface_fill(t.surface)
        .on_close(|s: &mut App| s.effort_picker = false)
        .child(
            col()
                .key("effort-picker-body")
                .w_full()
                .gap(2.0)
                .children(rows),
        )
        .build(k, layer);
}

/// The provider mark for the model the active backend serves.
pub(crate) fn active_provider_icon(s: &App) -> &'static rune::Icon {
    let Some(backend) = s.backend.as_ref() else {
        return &icons::BOT;
    };
    if backend.kind != "acp" && !backend.kind.is_empty() {
        return crate::state::provider_icon(&backend.kind);
    }
    let Some(instance) = backend.instance.as_deref().filter(|name| !name.is_empty()) else {
        return &icons::BOT;
    };
    if let Some(icon) = provider_icon_for_instance(s, instance) {
        return icon;
    }
    crate::state::instance_provider_icon(instance).unwrap_or(&icons::BOT)
}

/// ACP names a model's instance by its normalized namespace (`OpenCode Go`
/// becomes `opencode-go`). Match that against the provider rows first, then
/// the local profile, then the catalog kinds.
fn provider_icon_for_instance(s: &App, instance: &str) -> Option<&'static rune::Icon> {
    provider_entry_for_instance(s, instance).map(|entry| entry.icon)
}

/// The catalog entry behind a model row's instance namespace, matching the
/// provider rows first and then the local profile's saved instances.
pub(crate) fn provider_entry_for_instance(
    s: &App,
    instance: &str,
) -> Option<&'static crate::state::ProviderEntry> {
    use crate::state::{lookup_provider_entry, normalize_instance_name};
    let wanted = normalize_instance_name(instance);
    if let Some(rows) = s.provider_rows.as_ref()
        && let Some(row) = rows
            .iter()
            .find(|row| normalize_instance_name(&row.name) == wanted)
        && let Some(entry) = lookup_provider_entry(&row.kind)
    {
        return Some(entry);
    }
    let profile = s.cfg.profile();
    profile
        .instances
        .iter()
        .find(|(name, _)| normalize_instance_name(name) == wanted)
        .and_then(|(_, entry)| lookup_provider_entry(&entry.provider))
}

/// The model name the status bar spells: the catalog's display name when
/// it is loaded for the active model, otherwise the bare model id.
fn status_model_label(s: &App) -> String {
    let Some(backend) = s.backend.as_ref() else {
        return "no model".to_owned();
    };
    let Some(model) = backend.model.as_deref().filter(|model| !model.is_empty()) else {
        return "no model".to_owned();
    };
    if let CatalogState::Ready(rows) = &s.catalog {
        let qualified = s.model_qualified();
        if let Some(row) = rows
            .iter()
            .find(|row| Some(row.qualified()) == qualified)
            .or_else(|| rows.iter().find(|row| row.selected))
            && !row.card.display_name.trim().is_empty()
        {
            return row.card.display_name.clone();
        }
    }
    model.rsplit('/').next().unwrap_or(model).to_owned()
}

/// The context gauge, when a usage figure or a window is known.
fn status_context(s: &App, t: &Theme) -> Option<El> {
    let used = s
        .last_usage
        .map(|usage| u64::from(usage.input_tokens) + u64::from(usage.output_tokens));
    let (label, fraction) = context_status(used, s.context_window)?;
    let color = if fraction >= 0.85 { t.warn } else { t.text3 };
    Some(
        status_item("status-context")
            .help(format!("Context window: {label}"))
            .child(icon(&icons::GAUGE, 13.0).color(color))
            .child(text(label).font(mono_ui()).color(color)),
    )
}

/// The context gauge's label and fill fraction: `14.2k/1.0M (1.4%)`.
fn context_status(used: Option<u64>, limit: Option<u64>) -> Option<(String, f32)> {
    if used.is_none() && limit.is_none() {
        return None;
    }
    let used = used.unwrap_or(0);
    let mut label = format_tokens(Some(used));
    let mut fraction = 0.0;
    if let Some(limit) = limit {
        label.push_str(&format!("/{}", format_tokens(Some(limit))));
        if limit > 0 {
            fraction = (used as f64 / limit as f64).clamp(0.0, 1.0) as f32;
            label.push_str(&format!(" ({:.1}%)", fraction * 100.0));
        }
    }
    Some((label, fraction))
}

/// The session's accumulated cost.
fn status_cost(s: &App, t: &Theme) -> El {
    status_item("status-cost")
        .help("Session cost")
        .child(text(cost_text(s.cost)).font(mono_ui()).color(t.text3))
}

/// The active instance's remaining allowance, when the environment reports
/// one for the profile's active instance.
fn status_allowance(s: &App, t: &Theme) -> Option<El> {
    let instance = s.backend.as_ref()?.instance.as_deref()?;
    let (name, allowance) = allowance_for_instance(&s.provider_allowances, instance)?;
    let mut badge = allowance.amount.clone();
    if !allowance.kind.is_empty() {
        badge.push(' ');
        badge.push_str(&allowance.kind);
    }
    Some(
        status_item("status-allowance")
            .help(format!("{name} allowance: {badge}"))
            .shrink()
            .child(icon(&icons::WALLET, 13.0).color(t.text3))
            .child(
                text(badge)
                    .font(mono_ui())
                    .color(t.text3)
                    .min_w(0.0)
                    .truncate(),
            ),
    )
}

/// The active instance's reported allowance. ACP names the backend
/// instance by its normalized model namespace (`opencode-go`), while the
/// usage map is keyed by the user's instance name (`OpenCode Go`).
fn allowance_for_instance<'a>(
    allowances: &'a std::collections::BTreeMap<String, crate::state::ProviderAllowance>,
    instance: &str,
) -> Option<(&'a str, &'a crate::state::ProviderAllowance)> {
    if let Some((name, allowance)) = allowances.get_key_value(instance)
        && !allowance.amount.trim().is_empty()
    {
        return Some((name.as_str(), allowance));
    }
    let wanted = crate::state::normalize_instance_name(instance);
    if wanted.is_empty() {
        return None;
    }
    allowances
        .iter()
        .find(|(name, allowance)| {
            crate::state::normalize_instance_name(name) == wanted
                && !allowance.amount.trim().is_empty()
        })
        .map(|(name, allowance)| (name.as_str(), allowance))
}

/// The live agent state: connecting, a disconnected remote environment, or
/// the running phase with queued prompts. Idle states show nothing.
fn status_state(s: &App, t: &Theme) -> Option<El> {
    let (label, color, spinning) = if s.environment_connecting {
        ("Connecting…".to_owned(), t.warn, true)
    } else if s.backend.is_none() {
        s.active_environment()?;
        if s.reconnect_due.is_some() {
            ("Reconnecting…".to_owned(), t.warn, false)
        } else {
            ("Disconnected".to_owned(), t.error, false)
        }
    } else if s.turn_pending() {
        let (mut label, color) = if let Some(live) = s.live.as_ref() {
            match live.phase {
                crate::state::LivePhase::Retrying { .. } => ("Retrying".to_owned(), t.error),
                crate::state::LivePhase::Running => ("Running".to_owned(), t.info),
                crate::state::LivePhase::Thinking => ("Thinking".to_owned(), t.running),
            }
        } else if s.running || s.awaiting_turn {
            ("Running".to_owned(), t.info)
        } else {
            ("Queued".to_owned(), t.info)
        };
        if !s.queued.is_empty() {
            label.push_str(&format!(" · {} queued", s.queued.len()));
        }
        (label, color, true)
    } else {
        return None;
    };

    let mut item = status_item("status-state")
        .shrink()
        .min_w(0.0)
        .help(format!("Agent state: {label}"));
    if spinning {
        item = item.child(
            Loader::new()
                .size(12.0)
                .color(color)
                .essential(true)
                .build(&palette::kit(*t)),
        );
    }
    item = item.child(
        text(label)
            .font(mono_ui())
            .color(color)
            .min_w(0.0)
            .truncate(),
    );
    if s.backend.is_none() && s.active_environment().is_some() && !s.environment_connecting {
        item = item.child(
            el().key("status-refresh")
                .role("button")
                .label("Refresh connection")
                .help("Refresh connection")
                .h(20.0)
                .px(space::S2)
                .center_y()
                .gap(5.0)
                .radius(radius::SM)
                .hover(t.elevated)
                .on_press(|s: &mut App| s.refresh_connection())
                .child(icon(&icons::REFRESH_CW, 12.0).color(t.text2))
                .child(text("Refresh").font(type_::LABEL).color(t.text2)),
        );
    }
    Some(item)
}

fn spacer() -> El {
    el().grow(1.0).min_w(0.0)
}

fn folder_label(prefix: &str, parents: &[String], folder: &str) -> String {
    let mut out = String::new();
    if !prefix.is_empty() {
        out.push_str(prefix);
    }
    for parent in parents {
        out.push_str(parent);
        out.push('/');
    }
    out.push_str(folder);
    out
}

pub(crate) fn effort_word(effort: rhema_core::request::ThinkingEffort) -> Option<&'static str> {
    use rhema_core::request::ThinkingEffort as E;
    match effort {
        E::Default => None,
        E::Minimal => Some("Minimal"),
        E::Low => Some("Low"),
        E::Medium => Some("Medium"),
        E::High => Some("High"),
        E::Max => Some("Max"),
    }
}

pub(crate) fn window_title(workspace: &std::path::Path, home: Option<&std::path::Path>) -> String {
    let (prefix, parents, folder) = footer_folder(workspace, home);
    format!(
        "\u{3c1} \u{b7} {}",
        folder_label(&prefix, &parents, &folder)
    )
}

pub(crate) fn format_tokens(tokens: Option<u64>) -> String {
    match tokens {
        None => "?".to_owned(),
        Some(tokens) if tokens >= 1_000_000 => format!("{:.1}M", tokens as f64 / 1_000_000.0),
        Some(tokens) if tokens >= 10_000 => format!("{}k", tokens / 1_000),
        Some(tokens) => format!("{tokens}"),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0)
}

fn ago_text(saved_ms: u64) -> String {
    let now = now_ms();
    let mins = now.saturating_sub(saved_ms) / 60_000;
    if mins < 1 {
        "just now".to_owned()
    } else if mins < 60 {
        format!("{mins}m ago")
    } else {
        let hours = mins / 60;
        if hours < 24 {
            format!("{hours}h ago")
        } else {
            format!("{}d ago", hours / 24)
        }
    }
}

/// The TUI's footer folder: the home and its `Documents` trimmed, at
/// most two parents kept, `…/` when more fell off.
pub fn footer_folder(
    workspace: &std::path::Path,
    home: Option<&std::path::Path>,
) -> (String, Vec<String>, String) {
    const PARENTS: usize = 2;
    let mut rel = std::path::PathBuf::from(workspace.to_string_lossy().replace('\\', "/"));
    if let Some(home) = home {
        let home = std::path::PathBuf::from(home.to_string_lossy().replace('\\', "/"));
        if let Ok(stripped) = rel.strip_prefix(&home) {
            rel = stripped.to_path_buf();
        }
        if let Ok(stripped) = rel.strip_prefix("Documents") {
            rel = stripped.to_path_buf();
        }
    }
    let text = rel.to_string_lossy();
    let absolute = text.starts_with('/') || text.chars().nth(1) == Some(':');
    let names: Vec<&str> = text
        .split('/')
        .filter(|name| !name.is_empty() && !(name.len() == 2 && name.ends_with(':')))
        .collect();
    let Some(folder) = names.last() else {
        let fallback = workspace
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_owned());
        return (String::new(), Vec::new(), fallback);
    };
    let truncated = names.len() > PARENTS + 1;
    let keep = names.len().min(PARENTS + 1);
    let parents: Vec<String> = names[names.len() - keep..names.len() - 1]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let prefix = if truncated {
        "…/".to_owned()
    } else if absolute {
        "/".to_owned()
    } else {
        String::new()
    };
    (prefix, parents, (*folder).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_label_starts_with_a_capital() {
        assert_eq!(capitalize_first("personal"), "Personal");
        assert_eq!(capitalize_first("OpenCode Go"), "OpenCode Go");
        assert_eq!(capitalize_first(""), "");
    }

    #[test]
    fn attachment_tiles_keep_their_image_aspect_ratio() {
        let assert_ratio = |pixels: (u32, u32), expected: (f32, f32)| {
            let actual = attachment_tile_size(pixels);
            assert!(
                (actual.0 - expected.0).abs() < 0.001,
                "{pixels:?}: {actual:?}"
            );
            assert!(
                (actual.1 - expected.1).abs() < 0.001,
                "{pixels:?}: {actual:?}"
            );
            assert!((actual.0 / actual.1 - pixels.0 as f32 / pixels.1 as f32).abs() < 0.001);
        };
        assert_ratio((400, 100), (132.0, 33.0));
        assert_ratio((100, 400), (24.0, 96.0));
        assert_ratio((320, 200), (132.0, 82.5));
        assert_eq!(attachment_tile_size((0, 0)), (132.0, 96.0));
    }

    #[test]
    fn the_window_title_uses_the_rhema_code_folder_rule() {
        use std::path::Path;

        let home = Path::new("/home/u");
        assert_eq!(
            window_title(Path::new("/home/u/Documents/prjs/rhema"), Some(home)),
            "ρ · prjs/rhema"
        );
        assert_eq!(
            window_title(Path::new("/home/u/prjs/a/b/c/d/e"), Some(home)),
            "ρ · …/c/d/e"
        );
        assert_eq!(
            window_title(Path::new("/var/log/app"), Some(home)),
            "ρ · /var/log/app"
        );
        assert_eq!(
            window_title(Path::new("/home/u/Documents/prjs/rhema"), None),
            "ρ · …/Documents/prjs/rhema"
        );
    }

    #[test]
    fn a_running_composer_only_cancels_when_it_has_no_prompt() {
        assert!(composer_cancels(true, false));
        assert!(!composer_cancels(true, true));
        assert!(!composer_cancels(false, false));
        assert!(!composer_cancels(false, true));
    }

    #[test]
    fn live_ages_read_like_the_tui() {
        assert_eq!(format_elapsed(0), "0s");
        assert_eq!(format_elapsed(59_999), "59s");
        assert_eq!(format_elapsed(65_000), "1min 5s");
        assert_eq!(format_elapsed(3_600_000), "1h 0min");
        assert_eq!(format_elapsed(3_780_000), "1h 3min");
    }

    #[test]
    fn live_costs_keep_small_amounts_visible() {
        assert_eq!(cost_text(0.0), "$0.00");
        assert_eq!(cost_text(0.0042), "$0.0042");
        assert_eq!(cost_text(0.0134), "$0.01");
        assert_eq!(cost_text(1.234), "$1.23");
    }

    #[test]
    fn sessions_group_by_workspace_in_recency_order() {
        let session = |workspace: Option<&str>, saved_ms: u64| crate::state::SessionRow {
            path: std::path::PathBuf::from(format!("session-{saved_ms}")),
            title: format!("Session {saved_ms}"),
            saved_ms,
            active: false,
            workspace: workspace.map(std::path::PathBuf::from),
        };
        let sessions = vec![
            session(Some("/home/u/prjs/rhema-desktop"), 300),
            session(Some("/home/u/prjs/rhema"), 200),
            session(Some("/home/u/prjs/rhema-desktop"), 100),
            session(None, 50),
        ];

        let groups = workspace_groups(&sessions);
        assert_eq!(groups.len(), 3);
        assert_eq!(
            groups[0].workspace.as_deref(),
            Some(std::path::Path::new("/home/u/prjs/rhema-desktop"))
        );
        assert_eq!(groups[0].sessions, vec![0, 2]);
        assert_eq!(
            groups[1].workspace.as_deref(),
            Some(std::path::Path::new("/home/u/prjs/rhema"))
        );
        assert_eq!(groups[1].sessions, vec![1]);
        assert_eq!(groups[2].workspace, None);
        assert_eq!(groups[2].sessions, vec![3]);
    }

    #[test]
    fn active_sessions_flatten_running_first() {
        let session = |id: &str, active: bool| crate::state::SessionRow {
            path: std::path::PathBuf::from(id),
            title: id.to_owned(),
            saved_ms: 0,
            active,
            workspace: Some(std::path::PathBuf::from(format!("/home/u/prjs/{id}"))),
        };
        let sessions = vec![
            session("idle-open", false),
            session("running", false),
            session("saved-closed", false),
            session("shown", true),
        ];
        let active = active_session_indices(
            &sessions,
            |key| matches!(key, "idle-open" | "running"),
            |_, key| key == "running",
        );
        assert_eq!(active, vec![1, 0, 3]);
    }

    #[test]
    fn sessions_show_the_last_day_or_the_newest_sessions_day() {
        use chrono::TimeZone;

        let at = |month, day, hour| {
            chrono::Local
                .with_ymd_and_hms(2026, month, day, hour, 0, 0)
                .single()
                .expect("a local time")
                .timestamp_millis() as u64
        };
        let now = at(12, 22, 18);
        let session = |workspace: &str, id: &str, saved_ms: u64| crate::state::SessionRow {
            path: std::path::PathBuf::from(id),
            title: id.to_owned(),
            saved_ms,
            active: false,
            workspace: Some(std::path::PathBuf::from(workspace)),
        };
        let sessions = vec![
            session("/a", "a-fresh", at(12, 22, 10)),
            session("/a", "a-long-ago", at(12, 20, 12)),
            session("/a", "a-boundary", now - SESSION_RECENT_MS),
            session("/b", "b-newest", at(12, 20, 15)),
            session("/b", "b-same-day", at(12, 20, 9)),
            session("/b", "b-day-before", at(12, 19, 23)),
        ];
        let kept: Vec<String> = visible_sessions(&sessions, now, &[])
            .into_iter()
            .map(|row| row.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, vec!["a-fresh", "b-newest", "b-same-day"]);
    }

    #[test]
    fn archived_sessions_file_behind_the_older_toggle_without_moving_the_rest() {
        use chrono::TimeZone;

        let at = |month, day, hour| {
            chrono::Local
                .with_ymd_and_hms(2026, month, day, hour, 0, 0)
                .single()
                .expect("a local time")
                .timestamp_millis() as u64
        };
        let now = at(12, 22, 18);
        let session = |workspace: &str, id: &str, saved_ms: u64| crate::state::SessionRow {
            path: std::path::PathBuf::from(id),
            title: id.to_owned(),
            saved_ms,
            active: false,
            workspace: Some(std::path::PathBuf::from(workspace)),
        };
        let archived =
            |keys: &[&str]| -> Vec<String> { keys.iter().map(|key| (*key).to_owned()).collect() };

        // Archiving a fresh session hides it while the other fresh ones stay.
        let sessions = vec![
            session("/a", "a-fresh", at(12, 22, 10)),
            session("/a", "a-archived", at(12, 22, 11)),
            session("/a", "a-old", at(12, 20, 12)),
        ];
        let filed = archived(&["a-archived"]);
        let kept: Vec<String> = visible_sessions(&sessions, now, &filed)
            .into_iter()
            .map(|row| row.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, vec!["a-fresh"]);
        assert_eq!(
            default_window(&sessions, now, &filed),
            vec![true, false, false]
        );

        // Archiving the workspace's only fresh session hands the window to
        // the newest archived-free day.
        let sessions = vec![
            session("/a", "a-archived", at(12, 22, 11)),
            session("/a", "a-old", at(12, 20, 12)),
            session("/a", "a-old-same-day", at(12, 20, 9)),
            session("/a", "a-day-before", at(12, 19, 23)),
        ];
        let kept: Vec<String> = visible_sessions(&sessions, now, &filed)
            .into_iter()
            .map(|row| row.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, vec!["a-old", "a-old-same-day"]);
    }

    #[test]
    fn workspace_keys_separate_saved_paths_from_the_ungrouped_bucket() {
        let key = |workspace: Option<&str>| workspace_key(workspace.map(std::path::Path::new));
        assert_eq!(key(Some("/home/u/prjs/rhema")), "/home/u/prjs/rhema");
        assert_eq!(
            key(Some("/home/u/prjs/rhema-desktop")),
            "/home/u/prjs/rhema-desktop"
        );
        assert_eq!(key(None), "");
    }

    #[test]
    fn workspace_labels_keep_same_named_projects_apart() {
        let home = std::path::Path::new("/home/u");
        assert_eq!(
            workspace_label(
                Some(std::path::Path::new("/home/u/prjs/a/rhema")),
                Some(home)
            ),
            "prjs/a/rhema"
        );
        assert_eq!(
            workspace_label(
                Some(std::path::Path::new("/home/u/prjs/b/rhema")),
                Some(home)
            ),
            "prjs/b/rhema"
        );
        assert_eq!(workspace_label(None, Some(home)), "Other workspaces");
    }

    #[test]
    fn project_options_lead_with_the_current_workspace() {
        let home = std::path::Path::new("/home/u");
        let session = |workspace: Option<&str>, saved_ms: u64| crate::state::SessionRow {
            path: std::path::PathBuf::from(format!("session-{saved_ms}")),
            title: format!("Session {saved_ms}"),
            saved_ms,
            active: false,
            workspace: workspace.map(std::path::PathBuf::from),
        };
        let sessions = vec![
            session(Some("/home/u/prjs/rhema-desktop"), 300),
            session(Some("/home/u/prjs/rhema"), 200),
            session(Some("/home/u/prjs/rhema-desktop"), 100),
            session(None, 50),
        ];
        let options = workspace_options(
            &sessions,
            std::path::Path::new("/home/u/prjs/rhema"),
            Some(home),
        );
        let listed: Vec<(&std::path::Path, usize)> = options
            .iter()
            .map(|option| (option.workspace.as_path(), option.sessions))
            .collect();
        assert_eq!(
            listed,
            vec![
                (std::path::Path::new("/home/u/prjs/rhema"), 1),
                (std::path::Path::new("/home/u/prjs/rhema-desktop"), 2),
            ]
        );
        assert_eq!(options[0].label, "prjs/rhema");
        assert_eq!(options[1].label, "prjs/rhema-desktop");

        let unsaved = workspace_options(
            &sessions,
            std::path::Path::new("/home/u/prjs/krane"),
            Some(home),
        );
        assert_eq!(
            unsaved[0].workspace,
            std::path::Path::new("/home/u/prjs/krane")
        );
        assert_eq!(unsaved[0].sessions, 0);
        assert_eq!(unsaved[0].label, "prjs/krane");
    }

    #[test]
    fn the_title_bar_shows_a_custom_or_reported_session_title() {
        use std::collections::BTreeMap;

        let session = |id: &str, title: &str, active: bool| crate::state::SessionRow {
            path: std::path::PathBuf::from(id),
            title: title.to_owned(),
            saved_ms: 0,
            active,
            workspace: None,
        };
        assert_eq!(
            titlebar_session_title(
                &[session("a", "New session", true)],
                Some("a"),
                &BTreeMap::new(),
                None,
                None
            ),
            None
        );
        assert_eq!(
            titlebar_session_title(
                &[session("a", "Saved session", true)],
                Some("a"),
                &BTreeMap::new(),
                None,
                None
            ),
            None
        );
        assert_eq!(
            titlebar_session_title(
                &[session("a", "Fix the retry ladder", true)],
                Some("a"),
                &BTreeMap::new(),
                None,
                None
            )
            .as_deref(),
            Some("Fix the retry ladder")
        );
        assert_eq!(
            titlebar_session_title(
                &[session("a", "Fix the retry ladder", true)],
                Some("a"),
                &BTreeMap::new(),
                None,
                Some("Fix the retry ladder")
            ),
            None
        );
        let long_prompt = "x".repeat(90);
        let clipped_title = format!("{}...", "x".repeat(77));
        assert_eq!(
            titlebar_session_title(
                &[session("a", &clipped_title, true)],
                Some("a"),
                &BTreeMap::new(),
                None,
                Some(&long_prompt)
            ),
            None
        );
        assert_eq!(
            titlebar_session_title(
                &[session("a", "Fix the retry ladder", true)],
                Some("a"),
                &BTreeMap::new(),
                None,
                Some(&long_prompt)
            )
            .as_deref(),
            Some("Fix the retry ladder")
        );
        let custom = BTreeMap::from([("a".to_owned(), "  Renamed\n session  ".to_owned())]);
        assert_eq!(
            titlebar_session_title(
                &[session("a", "New session", true)],
                Some("a"),
                &custom,
                None,
                Some("Fix the retry ladder, and also look at the flaky CI tests")
            )
            .as_deref(),
            Some("Renamed session")
        );
        assert_eq!(
            titlebar_session_title(&[], Some("a"), &custom, Some("New session"), None).as_deref(),
            Some("Renamed session")
        );
    }

    #[test]
    fn context_gauge_formats_the_used_window_and_percent() {
        assert_eq!(context_status(None, None), None);
        assert_eq!(context_status(Some(0), None), Some(("0".to_owned(), 0.0)));
        let (label, fraction) = context_status(Some(15_000), Some(1_000_000)).unwrap();
        assert_eq!(label, "15k/1.0M (1.5%)");
        assert!((fraction - 0.015).abs() < 1e-6);
        let (label, fraction) = context_status(Some(900), Some(1_000)).unwrap();
        assert_eq!(label, "900/1000 (90.0%)");
        assert!(fraction >= 0.85);
    }

    #[test]
    fn allowance_lookup_matches_normalized_instance_names() {
        let map = std::collections::BTreeMap::from([
            (
                "OpenCode Go".to_owned(),
                crate::state::ProviderAllowance {
                    amount: "$4.12".to_owned(),
                    kind: String::new(),
                },
            ),
            (
                "Z.ai Plan".to_owned(),
                crate::state::ProviderAllowance {
                    amount: "238/300".to_owned(),
                    kind: "premium".to_owned(),
                },
            ),
        ]);
        let (name, allowance) = allowance_for_instance(&map, "opencode-go").unwrap();
        assert_eq!(name, "OpenCode Go");
        assert_eq!(allowance.amount, "$4.12");
        let (name, allowance) = allowance_for_instance(&map, "z.ai-plan").unwrap();
        assert_eq!(name, "Z.ai Plan");
        assert_eq!(allowance.kind, "premium");
        assert!(allowance_for_instance(&map, "OpenCode Go").is_some());
        assert!(allowance_for_instance(&map, "unsupported").is_none());

        let empty = std::collections::BTreeMap::from([(
            "Unsupported".to_owned(),
            crate::state::ProviderAllowance {
                amount: "  ".to_owned(),
                kind: String::new(),
            },
        )]);
        assert!(allowance_for_instance(&empty, "unsupported").is_none());
        assert!(allowance_for_instance(&empty, "Unsupported").is_none());
    }

    #[test]
    fn effort_words_show_only_when_the_level_changes() {
        use rhema_core::request::ThinkingEffort as E;
        assert_eq!(effort_word(E::Default), None);
        assert_eq!(effort_word(E::Minimal), Some("Minimal"));
        assert_eq!(effort_word(E::Low), Some("Low"));
        assert_eq!(effort_word(E::Medium), Some("Medium"));
        assert_eq!(effort_word(E::High), Some("High"));
        assert_eq!(effort_word(E::Max), Some("Max"));
    }
}
