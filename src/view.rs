//! The window's view: the title bar, the sessions sidebar, the
//! transcript, the composer, and the status strip. The TUI's look,
//! carried to a window: near-black ground, jade accent, hairline
//! borders, monospace commands, dim telemetry.

use std::time::{SystemTime, UNIX_EPOCH};

use rune::tok::{radius, space, type_};
use rune::{Color, Cx, El, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Markdown, ScrollBar, Spinner, root};

use crate::icons;
use crate::palette::{self, Appearance, Theme};
use crate::state::{App, CatalogState, Row, SettingsSection};

pub(crate) const TITLEBAR_H: f32 = 44.0;
const SIDEBAR_W: f32 = 264.0;
const HAIR: f32 = 1.0;

/// The frame the app renders.
pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let t = theme_of(s);
    let k = palette::kit(t);
    let mut overlays = Vec::new();

    // Where the platform's window controls sit over the bar: the
    // macOS traffic lights hold the leading edge, so the brand clears
    // them; nothing sits over the bar on Linux.
    let insets = cx.chrome_insets();
    let titlebar = chrome_titlebar(s, &t, insets.leading);
    let body = row()
        .key("body")
        .grow(1.0)
        .min_h(0.0)
        .children(s.sidebar_open.then(|| sidebar(s, &t)))
        .child(main_pane(s, cx, &t, &k));

    let shell = col()
        .key("shell")
        .w_full()
        .h_full()
        .fill(t.ground)
        .color(t.text)
        // The macOS full-screen menu bar covers this much of the top
        // when it reveals itself.
        .mt(insets.top)
        .child(titlebar)
        .child(el().key("hairline-title").w_full().h(HAIR).fill(t.border))
        .child(body);

    crate::settings::dialog(s, &t, &k, &mut overlays);
    crate::settings::model_popover(s, &t, &k, &mut overlays);
    root(shell, overlays)
}

/// One decoded copy of the rhema mark, shared by every frame.
fn logo() -> rune::Pixels {
    static LOGO: std::sync::OnceLock<rune::Pixels> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        let bytes = include_bytes!("../assets/logo.png");
        let (w, h, rgba) = rune::image::png_rgba_bytes(bytes).expect("the bundled logo decodes");
        rune::Pixels::from_rgba(w, h, rgba)
    })
    .clone()
}

/// The chrome's mono style: JetBrains Mono at 13, for tool rows,
/// captions, and the model chip. The kit's own mono is 12 and stays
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

fn theme_of(s: &App) -> Theme {
    match s.appearance {
        Appearance::Dark => palette::dark(),
        Appearance::Light => palette::light(),
    }
}

// --- Title bar -----------------------------------------------------------

fn chrome_titlebar(s: &App, t: &Theme, leading_controls: f32) -> El {
    let (prefix, parents, folder) = footer_folder(&s.cfg.workspace, &s.cfg.home.home);
    let workspace_chip = row()
        .key("workspace-chip")
        .h(24.0)
        .px(space::S2)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.surface)
        .child(icon(&icons::FOLDER, 13.0).color(t.text3))
        .child(
            text(folder_label(&prefix, &parents, &folder))
                .font(mono_ui())
                .color(t.text2),
        );

    row()
        .key("titlebar")
        .w_full()
        .h(TITLEBAR_H)
        .pl(leading_controls.max(space::S3))
        .pr(space::S2)
        .gap(space::S2)
        .center_y()
        .window_drag()
        .child(workspace_chip)
        .child(spacer())
        .child(title_button(
            s,
            "tb-sidebar",
            "Toggle session sidebar",
            &icons::PANEL_LEFT,
            t,
            |s: &mut App| {
                s.sidebar_open = !s.sidebar_open;
            },
        ))
        .child(title_button(
            s,
            "tb-new",
            "New conversation (Ctrl+N)",
            &icons::PLUS,
            t,
            |s: &mut App| {
                s.cmds.send(crate::state::Cmd::NewSession).ok();
            },
        ))
        .child(title_button(
            s,
            "tb-settings",
            "Settings (Ctrl+,)",
            &icons::SETTINGS,
            t,
            |s: &mut App| {
                s.settings_open = true;
            },
        ))
        .child(spacer_in(24.0))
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

// --- Sidebar -------------------------------------------------------------

fn sidebar(s: &App, t: &Theme) -> El {
    let header = row()
        .key("sidebar-header")
        .w_full()
        .h(44.0)
        .px(space::S3)
        .gap(space::S2)
        .center_y()
        .child(text("Sessions").font(type_::SECTION).color(t.text3))
        .child(spacer())
        .child(
            el().key("sidebar-new")
                .role("button")
                .label("New conversation")
                .size(26.0, 26.0)
                .center()
                .radius(radius::SM)
                .hover(t.elevated)
                .on_press(|s: &mut App| {
                    s.cmds.send(crate::state::Cmd::NewSession).ok();
                })
                .child(icon(&icons::PLUS, 14.0).color(t.text2)),
        );

    let mut list = col()
        .key("session-list")
        .w_full()
        .gap(2.0)
        .scroll(ScrollSpec::stick_bottom())
        .grow(1.0)
        .min_h(0.0)
        .px(space::S2);
    for index in 0..s.sessions.len() {
        list = list.child(session_row(s, t, index));
    }
    if s.sessions.is_empty() {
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

    let profile = s.cfg.profile_name.clone();
    let footer = row()
        .key("sidebar-footer")
        .w_full()
        .h(40.0)
        .px(space::S3)
        .gap(space::S2)
        .center_y()
        .fill(t.surface)
        .child(icon(&icons::SPARKLES, 13.0).color(t.accent_text))
        .child(
            text(profile)
                .font(type_::LABEL)
                .color(t.text2)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .h_full()
        .fill(t.surface)
        .child(header)
        .child(list)
        .child(el().key("hairline-sidebar").w_full().h(HAIR).fill(t.border))
        .child(footer)
}

fn session_row(s: &App, t: &Theme, index: usize) -> El {
    let session = &s.sessions[index];
    let path = session.path.clone();
    let active = session.active;
    let title = session.title.clone();
    let when = ago_text(session.saved_ms);
    let bg = if active {
        t.elevated
    } else {
        Color::TRANSPARENT
    };
    row()
        .key(format!("session-{index}"))
        .w_full()
        .px(space::S2)
        .py(6.0)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .fill(bg)
        .hover(t.elevated)
        .on_press(move |s: &mut App| {
            if !s.turn_pending() {
                s.loading_session = true;
                s.cmds.send(crate::state::Cmd::Resume(path.clone())).ok();
            }
        })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(text(title).font(type_::LABEL).truncate().color(if active {
                    t.accent_text
                } else {
                    t.text
                }))
                .child(text(when).font(mono_ui()).color(t.text3)),
        )
}

// --- Main pane -----------------------------------------------------------

fn main_pane(s: &App, cx: &mut Cx<App>, t: &Theme, k: &rune_kit::Kit) -> El {
    let _ = cx;
    let mut content = col()
        .key("transcript-content")
        .w_full()
        .min_w(0.0)
        .selection_group(true)
        .px(20.0)
        .pt(space::S3)
        .pb(space::S3)
        .gap(10.0);
    if s.rows.is_empty() && s.live.is_none() && !s.turn_pending() {
        content = content.child(empty_state(s, t, k));
    }
    for (index, row) in s.rows.iter().enumerate() {
        content = content.child(row_view(s, t, k, row, index));
    }
    if let Some(live) = &s.live
        && !live.text.is_empty()
    {
        content = content.child(
            col().key("live-assistant").w_full().child(
                Markdown::new(live.text.as_str())
                    .selectable(true)
                    .wrap_code(true)
                    .wrap_anywhere(true)
                    .build(&content_kit(s, k)),
            ),
        );
    }

    // The bar attaches after the content child: it wraps the
    // viewport as built, so the content must be inside it first.
    let transcript = col()
        .key("transcript")
        .w_full()
        .min_w(0.0)
        .scroll(ScrollSpec::stick_bottom())
        .grow(1.0)
        .min_h(0.0)
        .child(content)
        .scroll_bar_styled(rune_kit::ScrollBarStyle::from_kit(k).always_visible());

    let mut parts = Vec::new();
    parts.push(transcript);
    if s.running {
        parts.push(running_strip(s, t));
    }
    if s.pending_approval.is_some() {
        parts.push(approval_card(s, t, k));
    }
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
                    text: "this model does not accept images".to_owned(),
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
    let onboarding = s.backend.is_none();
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

fn row_view(s: &App, t: &Theme, k: &rune_kit::Kit, row_data: &Row, index: usize) -> El {
    let _ = s;
    match row_data {
        Row::User { text, images } => user_row(s, t, k, text, images, index),
        Row::Assistant { text, .. } => col()
            .key(format!("assistant-{index}"))
            .w_full()
            .min_w(0.0)
            .child(
                Markdown::new(text.as_str())
                    .selectable(true)
                    .wrap_code(true)
                    .wrap_anywhere(true)
                    .build(&content_kit(s, k))
                    .min_w(0.0),
            ),
        Row::Tool(tool) => tool_row(t, tool, index),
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
        Row::ApprovalDone { command, approved } => row()
            .key(format!("approval-done-{index}"))
            .w_full()
            .gap(space::S2)
            .center_y()
            .child(
                icon(
                    if *approved {
                        &icons::SQUARE_TERMINAL
                    } else {
                        &icons::X
                    },
                    12.0,
                )
                .color(if *approved { t.ok } else { t.error }),
            )
            .child(
                text(if *approved {
                    format!("approved · {command}")
                } else {
                    format!("denied · {command}")
                })
                .font(mono_ui())
                .color(t.text3)
                .wrap_anywhere(),
            ),
    }
}

fn user_row(
    s: &App,
    t: &Theme,
    k: &rune_kit::Kit,
    prompt: &str,
    images: &[crate::state::SentImage],
    index: usize,
) -> El {
    let mut bubble = col().key(format!("user-{index}")).w_full().self_end();
    if !images.is_empty() {
        let mut strip = row().key(format!("user-images-{index}")).gap(space::S2);
        for (n, image) in images.iter().enumerate() {
            strip = strip.child(
                el().key(format!("user-image-{index}-{n}"))
                    .size(132.0, 96.0)
                    .radius(radius::SM)
                    .fill(t.surface)
                    .border(1.0, t.border)
                    .pixels_fit(&image.preview, rune::SurfaceFit::Fit),
            );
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
            .self_end()
            .radius(14.0)
            .fill(t.bubble),
    )
}

fn tool_row(t: &Theme, tool: &crate::state::ToolRow, index: usize) -> El {
    let id = tool.id.clone();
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
    let (head_icon, mut head_label, label_mono, elevated) =
        match command.as_deref().and_then(crate::intents::summary) {
            Some((icon, sentence, more, elevated)) => {
                let mut label = sentence;
                if more > 0 {
                    label.push_str(&format!("  ·  +{more}"));
                }
                (icon, label, false, elevated)
            }
            None => {
                let label = command.unwrap_or_else(|| tool.label());
                (
                    &icons::SQUARE_TERMINAL,
                    if label.trim().is_empty() {
                        tool.name.clone()
                    } else {
                        label
                    },
                    true,
                    false,
                )
            }
        };
    if elevated {
        head_label.push_str("  ·  elevated");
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

    let mut head = row()
        .key(format!("tool-head-{index}"))
        .w_full()
        .gap(10.0)
        .center_y()
        .on_press(move |s: &mut App| {
            if let Some(tool) = crate::state::tool_row_mut(&mut s.rows, &id) {
                tool.expanded = !tool.expanded;
            }
        })
        .child(icon(head_icon, 12.0).color(if elevated { t.warn } else { t.text3 }))
        .child(
            text(head_label.replace('\n', " "))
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
    if failed {
        head = head.child(text("Failed.").font(type_::LABEL).color(t.error));
    }

    let mut card = col()
        .key(format!("tool-{index}"))
        .w_full()
        .pl(26.0)
        .py(2.0)
        .gap(2.0)
        .child(head);
    if tool.expanded && !tool.output.is_empty() {
        card = card.child(
            text(tool.output.clone())
                .font(mono_ui())
                .color(if tool.error { t.error } else { t.text3 })
                .wrap_anywhere()
                .pl(22.0)
                .max_h(240.0),
        );
    }
    card
}

// --- Approval card -------------------------------------------------------

fn approval_card(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let Some(pending) = &s.pending_approval else {
        return el();
    };
    let command = pending.command.clone();
    let answer = pending.answer.clone();
    let command_always = command.clone();
    let command_display = command.clone();
    row()
        .key("approval-card-wrap")
        .w_full()
        .px(16.0)
        .pb(space::S2)
        .child(
            row()
                .key("approval-card")
                .w_full()
                .padding(space::S3)
                .gap(space::S2)
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, t.border_strong)
                .child(
                    col()
                        .gap(6.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text("Run this command?").font(type_::TITLE).color(t.text))
                        .child(
                            text(command_display)
                                .wrap_anywhere()
                                .font(mono_ui())
                                .color(t.text2),
                        ),
                )
                .child(
                    row()
                        .shrink()
                        .gap(space::S2)
                        .child(
                            Button::new("Deny")
                                .variant(ButtonVariant::Outline)
                                .on_press(move |_s: &mut App, _tx: &mut Tx| {
                                    let _ = answer.send(crate::state::PermissionChoice::Deny);
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Always")
                                .variant(ButtonVariant::Outline)
                                .on_press(move |s: &mut App, _tx: &mut Tx| {
                                    let _ = pending_answer(
                                        s,
                                        crate::state::PermissionChoice::AllowAlways,
                                    );
                                    s.cmds
                                        .send(crate::state::Cmd::AllowAlways(
                                            command_always.clone(),
                                        ))
                                        .ok();
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Allow")
                                .variant(ButtonVariant::Submit)
                                .on_press(move |s: &mut App, _tx: &mut Tx| {
                                    let _ =
                                        pending_answer(s, crate::state::PermissionChoice::Allow);
                                })
                                .build(k),
                        ),
                ),
        )
}

fn pending_answer(s: &mut App, choice: crate::state::PermissionChoice) -> Result<(), ()> {
    if let Some(pending) = s.pending_approval.take() {
        let _ = pending.answer.send(choice);
        Ok(())
    } else {
        Err(())
    }
}

// --- Running strip + composer -------------------------------------------

fn running_strip(s: &App, t: &Theme) -> El {
    if !s.running {
        return el();
    }
    // A running marker without a live turn (the strip rendered in the
    // gap before the first event) counts from now, not the epoch.
    let live = s.live.clone().unwrap_or_else(|| crate::state::LiveTurn {
        started_ms: now_ms(),
        ..crate::state::LiveTurn::default()
    });
    // Clamped so a clock jump mid-run cannot spell nonsense.
    let elapsed = now_ms()
        .saturating_sub(live.started_ms)
        .div_ceil(1000)
        .min(3600);
    let phase = match &live.phase {
        crate::state::LivePhase::Thinking => ("thinking".to_owned(), t.running),
        crate::state::LivePhase::Running => ("running".to_owned(), t.info),
        crate::state::LivePhase::Retrying {
            error,
            attempt,
            total,
            deadline_ms,
        } => {
            let wait = deadline_ms.saturating_sub(now_ms()).div_ceil(1000);
            (
                format!("{error} · attempt {attempt} of {total} · retrying in {wait}s"),
                t.error,
            )
        }
    };
    let mut strip = row()
        .key("running-strip")
        .w_full()
        .px(20.0)
        .py(6.0)
        .gap(space::S2)
        .center_y()
        .child(
            Spinner::new()
                .size(12.0)
                .color(phase.1)
                .build(&palette::kit(*t)),
        )
        .child(text(phase.0).font(type_::LABEL).color(phase.1))
        .child(text(format!("{elapsed}s")).font(mono_ui()).color(t.text3))
        .child(text("· esc cancels").font(mono_ui()).color(t.text3));
    if !live.thinking_tail.is_empty() {
        strip = strip.child(spacer()).child(
            text(format!("· {}", live.thinking_tail))
                .font(mono_ui())
                .color(t.text3)
                .max_w(520.0)
                .truncate(),
        );
    }
    strip
}

fn composer(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let running = s.running;
    let border = if running { t.border_strong } else { t.accent };
    let placeholder = if s.backend.is_some() {
        "Ask rhema to change something…"
    } else {
        "Connect a provider to start…"
    };
    let field = rune::text_input(&s.composer, content_style(s, k))
        .key("composer-input")
        .label("Prompt")
        .w_full()
        .placeholder(placeholder, t.text3)
        .color(t.text)
        .on_edit(|s: &mut App| &mut s.composer)
        .on_submit(|s: &mut App, _tx: &mut Tx| submit(s))
        // A pasted image attaches instead of landing in the text;
        // plain text still pastes as usual (false falls through).
        .on_input_paste(
            |s: &mut App, content: &rune::ClipboardContent, _tx: &mut Tx| {
                let Some(image) = content.image() else {
                    return false;
                };
                if !s.vision_enabled() {
                    s.notices.push(crate::state::Notice {
                        text: "this model does not accept images".to_owned(),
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
        .on_press(|s: &mut App, tx: &mut Tx| {
            if !s.vision_enabled() {
                s.notices.push(crate::state::Notice {
                    text: "this model does not accept images".to_owned(),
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
        })
        .child(icon(&icons::PAPERCLIP, 14.0).color(if can_attach { t.text2 } else { t.text3 }));

    let send_button = el()
        .key("send")
        .role("button")
        .label(if running { "Cancel" } else { "Send" })
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .fill(if running {
            Color::TRANSPARENT
        } else {
            t.accent
        })
        .hover(if running {
            Color::TRANSPARENT
        } else {
            t.accent.alpha(0.85)
        })
        .on_press(|s: &mut App| {
            if s.turn_pending() {
                cancel(s);
            } else {
                submit(s);
            }
        })
        .child(
            icon(if running { &icons::X } else { &icons::ARROW_UP }, 15.0).color(if running {
                t.text2
            } else {
                t.on_accent
            }),
        );

    let foot = row()
        .key("composer-foot")
        .w_full()
        .pt(2.0)
        .child(spacer())
        .child(model_chip(s, t));

    col()
        .key("composer")
        .w_full()
        .px(16.0)
        .pt(space::S3)
        .pb(space::S2)
        .gap(2.0)
        .child(
            col()
                .key("composer-box")
                .w_full()
                .pl(space::S2)
                .pr(6.0)
                .py(6.0)
                .gap(6.0)
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, border)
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
        .child(foot)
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
        })
        .pixels_fit(&image.preview, rune::SurfaceFit::Fit)
        .child(
            icon(&icons::X, 9.0)
                .color(t.text)
                .radius(7.0)
                .fill(t.ground.alpha(0.9)),
        )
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
}

fn model_chip(s: &App, t: &Theme) -> El {
    let model = s.model_qualified().unwrap_or_else(|| "no model".to_owned());
    let effort = effort_letter(s.thinking);
    row()
        .key("model-chip")
        .h(24.0)
        .px(space::S2)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.surface)
        .border(1.0, t.border)
        .on_press(|s: &mut App| {
            if s.backend.is_some() {
                s.picker.open = !s.picker.open;
                if s.picker.open
                    && matches!(s.catalog, CatalogState::Idle | CatalogState::Failed(_))
                {
                    s.catalog = CatalogState::Fetching;
                    s.cmds.send(crate::state::Cmd::FetchCatalog).ok();
                }
            } else {
                s.settings_open = true;
            }
        })
        .child(text(model).font(mono_ui()).color(t.text2))
        .child(text(effort).font(mono_ui()).color(t.accent_text))
}

fn submit(s: &mut App) {
    let prompt = s.composer.text.trim().to_owned();
    submit_text(s, prompt);
}

/// Pushes the prompt as a sent row and hands it to the worker; the
/// path both the composer press and the test hook take. Pending
/// attachments ride along and the strip clears.
pub(crate) fn submit_text(s: &mut App, prompt: String) {
    if prompt.is_empty() && s.pending.is_empty() {
        return;
    }
    if s.backend.is_none() {
        s.notices.push(crate::state::Notice {
            text: "The agent is still connecting.".to_owned(),
            kind: crate::state::NoticeKind::Info,
        });
        return;
    }
    let pending = std::mem::take(&mut s.pending);
    s.composer = rune::TextEdit::default();
    // The prompt shows as sent immediately; the worker queues it.
    let images: Vec<rhema_core::message::Image> = pending
        .iter()
        .map(|image| rhema_core::message::Image::new(image.media, image.b64.clone()))
        .collect();
    let sent: Vec<crate::state::SentImage> = pending
        .into_iter()
        .map(|image| crate::state::SentImage {
            b64: image.b64,
            preview: image.preview,
        })
        .collect();
    let defer = s.turn_pending();
    let queued = crate::state::QueuedPrompt {
        prompt: prompt.clone(),
        sent,
    };
    if defer {
        s.queued.push(queued);
    } else {
        s.rows.push(Row::User {
            text: queued.prompt,
            images: queued.sent,
        });
        s.awaiting_turn = true;
    }
    if s.cmds
        .send(crate::state::Cmd::Submit { prompt, images })
        .is_err()
    {
        if defer {
            s.queued.pop();
        } else {
            s.awaiting_turn = false;
            s.rows.pop();
        }
        s.notices.push(crate::state::Notice {
            text: "the agent connection is closed".to_owned(),
            kind: crate::state::NoticeKind::Error,
        });
    }
}

/// Stops the foreground turn and drops prompts still waiting for their
/// own Running update. The agent drains the same parked prompts.
pub(crate) fn cancel(s: &mut App) {
    s.queued.clear();
    // Keep an accepted, not-yet-running prompt pending until its
    // cancelled Running/Idle pair arrives. Otherwise a new prompt can
    // slip in and inherit the old turn's terminal update.
    s.cmds.send(crate::state::Cmd::Cancel).ok();
}

/// Decodes previews for rows that came back with images and no
/// pixels yet: the worker has no image cache, the UI thread does.
pub(crate) fn hydrate_previews(s: &mut App) {
    let Some(cache) = s.images.as_ref() else {
        return;
    };
    for row in &mut s.rows {
        let Row::User { images, .. } = row else {
            continue;
        };
        for image in images {
            if image.preview.size() == (0, 0) {
                let bytes = image.bytes();
                if !bytes.is_empty() {
                    image.preview = cache.load(bytes).pixels().clone();
                }
            }
        }
    }
}

// --- Status bar ----------------------------------------------------------

fn spacer() -> El {
    el().grow(1.0).min_w(0.0)
}

fn spacer_in(w: f32) -> El {
    el().w(w)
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

fn effort_letter(effort: rhema_core::request::ThinkingEffort) -> &'static str {
    use rhema_core::request::ThinkingEffort as E;
    match effort {
        E::Default => "",
        E::Minimal | E::Low => "L",
        E::Medium => "M",
        E::High | E::Max => "H",
    }
}

pub(crate) fn window_title(workspace: &std::path::Path, home: &std::path::Path) -> String {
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
    home: &std::path::Path,
) -> (String, Vec<String>, String) {
    const PARENTS: usize = 2;
    let mut rel = std::path::PathBuf::from(workspace.to_string_lossy().replace('\\', "/"));
    let home = std::path::PathBuf::from(home.to_string_lossy().replace('\\', "/"));
    if let Ok(stripped) = rel.strip_prefix(&home) {
        rel = stripped.to_path_buf();
    }
    if let Ok(stripped) = rel.strip_prefix("Documents") {
        rel = stripped.to_path_buf();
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
