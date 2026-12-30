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
    let titlebar = chrome_titlebar(s, &t, env.inset_leading, env.inset_trailing)
        .absolute(0.0, env.inset_top)
        .w_full();
    overlays.push(titlebar);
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

/// The titlebar panel positioned by the host's platform insets.
pub fn titlebar_panel(s: &App, leading: f32, trailing: f32) -> (El, Vec<El>) {
    let t = theme_of(s);
    let el = chrome_titlebar(s, &t, leading, trailing);
    (el, Vec::new())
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
/// workspace, a press on a picture opening the full-window preview, and
/// a press on a link copying its URL (http(s) links also open in the
/// browser).
fn markdown(s: &App, text: &str, reference: &str) -> Markdown {
    let text = crate::gallery::link_images(text);
    let mut m = Markdown::new(text)
        .selectable(true)
        .wrap_code(true)
        .wrap_anywhere(true)
        // A press copies the link's destination, and an http(s) link
        // also opens in the browser; other schemes stay copy-only.
        .on_link_tx(|s: &mut App, url: &str, tx: &mut Tx| {
            tx.copy(url);
            if (url.starts_with("http://") || url.starts_with("https://"))
                && let Err(err) = tx.open_url(url)
            {
                s.notices.push(crate::state::Notice {
                    text: format!("Could not open the browser: {err}"),
                    kind: crate::state::NoticeKind::Error,
                });
            }
        });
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

mod chrome;
mod composer;
mod controller;
mod rows;
mod sidebar;
mod status;
mod transcript;

pub(crate) use chrome::*;
pub(crate) use composer::*;
pub(crate) use controller::*;
pub(crate) use rows::*;
pub(crate) use sidebar::*;
pub(crate) use status::*;
pub(crate) use transcript::*;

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
