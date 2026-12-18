//! The window's view: the title bar, the sessions sidebar, the
//! transcript, the composer, and the status strip. The TUI's look,
//! carried to a window: near-black ground, jade accent, hairline
//! borders, monospace commands, dim telemetry.

use std::time::{SystemTime, UNIX_EPOCH};

use rune::tok::{radius, space, type_};
use rune::{Color, Cx, El, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Markdown, Spinner, root};

use crate::icons;
use crate::palette::{self, Appearance, Theme};
use crate::state::{App, CatalogState, Row, SettingsSection};

pub(crate) const TITLEBAR_H: f32 = 44.0;
const STATUSBAR_H: f32 = 26.0;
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
        .child(
            el()
                .key("hairline-title")
                .w_full()
                .h(HAIR)
                .fill(t.border),
        )
        .child(body)
        .child(statusbar(s, &t));

    crate::settings::dialog(s, &t, &k, &mut overlays);
    crate::settings::model_popover(s, &t, &k, &mut overlays);
    root(shell, overlays)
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
    let mark = row()
        .key("mark")
        .size(20.0, 20.0)
        .center()
        .radius(6.0)
        .fill(t.accent)
        .child(text("ῥ").font(type_::LABEL).color(t.on_accent));
    let wordmark = text("rhema")
        .font(type_::TITLE)
        .color(t.text);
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
                .font(type_::MONO_CAPTION.mono())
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
        .child(mark)
        .child(wordmark)
        .child(workspace_chip)
        .child(spacer())
        .child(title_button(s, "tb-sidebar", "Toggle session sidebar", &icons::PANEL_LEFT, t, |s: &mut App| {
            s.sidebar_open = !s.sidebar_open;
        }))
        .child(title_button(s, "tb-new", "New conversation (Ctrl+N)", &icons::PLUS, t, |s: &mut App| {
            s.cmds.send(crate::state::Cmd::NewSession).ok();
        }))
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
    el()
        .key(key)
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
        .child(
            text("Sessions")
                .font(type_::SECTION)
                .color(t.text3),
        )
        .child(spacer())
        .child(
            el()
                .key("sidebar-new")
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
        .scroll(ScrollSpec::default())
        .grow(1.0)
        .min_h(0.0)
        .px(space::S2);
    for index in 0..s.sessions.len() {
        list = list.child(session_row(s, t, index));
    }
    if s.sessions.is_empty() {
        list = list.child(
            text(if s.loading_session { "Loading…" } else { "No saved sessions yet" })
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
        .child(text(profile).font(type_::LABEL).color(t.text2))
        .child(spacer());

    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .h_full()
        .fill(t.surface)
        .child(header)
        .child(list)
        .child(
            el()
                .key("hairline-sidebar")
                .w_full()
                .h(HAIR)
                .fill(t.border),
        )
        .child(footer)
}

fn session_row(s: &App, t: &Theme, index: usize) -> El {
    let session = &s.sessions[index];
    let path = session.path.clone();
    let active = session.active;
    let title = session.title.clone();
    let when = ago_text(session.saved_ms);
    let bg = if active { t.elevated } else { Color::TRANSPARENT };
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
            if !s.running {
                s.loading_session = true;
                s.cmds.send(crate::state::Cmd::Resume(path.clone())).ok();
            }
        })
        .child(
            col()
                .gap(2.0)
                .child(
                    text(title)
                        .font(type_::LABEL)
                        .color(if active { t.accent_text } else { t.text })
                        .max_h(32.0),
                )
                .child(text(when).font(type_::MONO_CAPTION.mono()).color(t.text3)),
        )
}

// --- Main pane -----------------------------------------------------------

fn main_pane(s: &App, cx: &mut Cx<App>, t: &Theme, k: &rune_kit::Kit) -> El {
    let _ = cx;
    let transcript = col()
        .key("transcript")
        .w_full()
        .px(20.0)
        .pt(space::S3)
        .pb(space::S3)
        .gap(10.0)
        .scroll(ScrollSpec::stick_bottom())
        .grow(1.0)
        .min_h(0.0);

    let mut content = col().key("transcript-content").w_full().gap(10.0);
    if s.rows.is_empty() && s.live.is_none() && !s.running {
        content = content.child(empty_state(s, t, k));
    }
    for (index, row) in s.rows.iter().enumerate() {
        content = content.child(row_view(s, t, k, row, index));
    }
    if let Some(live) = &s.live {
        if !live.text.is_empty() {
            content = content.child(
                col()
                    .key("live-assistant")
                    .w_full()
                    .child(Markdown::new(live.text.as_str()).build(k)),
            );
        }
    }

    let mut parts = Vec::new();
    parts.push(transcript.child(content));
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
        .min_h(0.0)
        .fill(t.ground)
        .children(parts)
}

/// The transcript's first screen: the welcome, or the onboarding when
/// no provider is usable yet.
fn empty_state(s: &App, t: &Theme, _k: &rune_kit::Kit) -> El {
    let onboarding = s.backend.is_none();
    let mut parts: Vec<El> = Vec::new();
    parts.push(
        row()
            .key("empty-mark")
            .size(40.0, 40.0)
            .center()
            .radius(10.0)
            .fill(t.accent)
            .child(text("\u{3df}").font(type_::BODY).color(t.on_accent)),
    );
    parts.push(
        text(if onboarding {
            "Welcome to Rhema."
        } else {
            "Rhema, at your desk."
        })
        .font(type_::TITLE)
        .color(t.text),
    );
    parts.push(
        text(if onboarding {
            "No provider is connected yet. Add one - an API key or a local server -\nand the session starts right away."
        } else {
            "The same agent as rhema-code: skills, bash, and your workspace.\nAsk for a change and it will make it."
        })
        .font(type_::BODY)
        .color(t.text2),
    );
    if onboarding {
        parts.push(
            el()
                .key("onboarding-cta")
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
                .child(text("Open settings, Providers").font(type_::LABEL).color(t.on_accent)),
        );
    }
    col()
        .key("empty-state")
        .w_full()
        .pt(56.0)
        .px(8.0)
        .gap(12.0)
        .children(parts)
}

// --- Rows ----------------------------------------------------------------

fn row_view(s: &App, t: &Theme, k: &rune_kit::Kit, row_data: &Row, index: usize) -> El {
    let _ = s;
    match row_data {
        Row::User(prompt) => user_row(t, prompt, index),
        Row::Assistant { text, .. } => col()
            .key(format!("assistant-{index}"))
            .w_full()
            .child(Markdown::new(text.as_str()).build(k)),
        Row::Tool(tool) => tool_row(t, tool, index),
        Row::Meta(note) => text(note.clone())
            .key(format!("meta-{index}"))
            .font(type_::MONO_CAPTION.mono())
            .color(t.text3)
            .pt(4.0),
        Row::TurnError(err) => col()
            .key(format!("error-{index}"))
            .w_full()
            .gap(4.0)
            .px(space::S3)
            .py(space::S2)
            .radius(radius::MD)
            .fill(t.error.alpha(0.10))
            .child(
                text("turn failed")
                    .font(type_::SECTION)
                    .color(t.error),
            )
            .child(text(err.clone()).font(type_::LABEL).color(t.error)),
        Row::ApprovalDone { command, approved } => row()
            .key(format!("approval-done-{index}"))
            .w_full()
            .gap(space::S2)
            .center_y()
            .child(
                icon(if *approved { &icons::SQUARE_TERMINAL } else { &icons::X }, 12.0)
                    .color(if *approved { t.ok } else { t.error }),
            )
            .child(
                text(if *approved {
                    format!("approved · {command}")
                } else {
                    format!("denied · {command}")
                })
                .font(type_::MONO_CAPTION.mono())
                .color(t.text3),
            ),
    }
}

fn user_row(t: &Theme, prompt: &str, index: usize) -> El {
    col()
        .key(format!("user-{index}"))
        .w_full()
        .child(
            text(prompt.to_owned())
                .font(type_::BODY)
                .color(t.text)
                .px(space::S3)
                .py(space::S2)
                .max_w(560.0)
                .self_end()
                .radius(14.0)
                .fill(t.surface),
        )
}

fn tool_row(t: &Theme, tool: &crate::state::ToolRow, index: usize) -> El {
    let (badge, badge_color) = if tool.running {
        ("…".to_owned(), t.running)
    } else if tool.error {
        ("[err]".to_owned(), t.error)
    } else if let Some(code) = tool.exit {
        if code == 0 {
            ("[0]".to_owned(), t.text3)
        } else {
            (format!("[{code}]"), t.error)
        }
    } else {
        ("[ok]".to_owned(), t.text3)
    };
    let id = tool.id.clone();
    let is_bash = tool.name == "bash";

    // The sentence the command reads as, over the command itself.
    // Unmodeled commands (`cargo test`) and non-bash tools keep the
    // raw command for a label and skip the duplicate line beneath.
    let command = is_bash.then(|| tool.pretty_args());
    let (head_icon, head_label, label_mono, command_line) = match command
        .as_deref()
        .and_then(crate::intents::summary)
    {
        Some((icon, sentence, more)) => {
            let mut label = sentence;
            if more > 0 {
                label.push_str(&format!("  ·  +{more}"));
            }
            (icon, label, false, command)
        }
        None => (
            &icons::SQUARE_TERMINAL,
            command.clone().unwrap_or_else(|| tool.label()),
            true,
            None,
        ),
    };

    let head = row()
        .key(format!("tool-head-{index}"))
        .w_full()
        .gap(8.0)
        .center_y()
        .on_press(move |s: &mut App| {
            if let Some(tool) = crate::state::tool_row_mut(&mut s.rows, &id) {
                tool.expanded = !tool.expanded;
            }
        })
        .child(icon(head_icon, 13.0).color(t.text3))
        .child(
            text(head_label)
                .font(if label_mono {
                    type_::MONO_CAPTION.mono()
                } else {
                    type_::LABEL
                })
                .color(if tool.running { t.running } else { t.text })
                .grow(1.0)
                .min_w(0.0),
        )
        .child(text(badge).font(type_::MONO_CAPTION.mono()).color(badge_color));

    let mut card = col()
        .key(format!("tool-{index}"))
        .w_full()
        .gap(2.0)
        .child(head);
    if let Some(command) = command_line {
        let first_line = command.lines().next().unwrap_or("").to_owned();
        if !first_line.is_empty() {
            card = card.child(
                text(format!("$ {first_line}"))
                    .font(type_::MONO_CAPTION.mono())
                    .color(t.text3)
                    .pl(21.0),
            );
        }
    }
    if !tool.output.is_empty() {
        if tool.expanded || tool.output_lines <= 3 {
            let body = if tool.expanded {
                tool.output.clone()
            } else {
                tool.output
                    .lines()
                    .rev()
                    .take(3)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            card = card.child(
                text(body)
                    .font(type_::MONO_CAPTION.mono())
                    .color(if tool.error { t.error } else { t.text3 })
                    .pl(21.0)
                    .max_h(240.0),
            );
        } else {
            card = card.child(
                text(format!("{} lines · click to expand", tool.output_lines))
                    .font(type_::MONO_CAPTION.mono())
                    .color(t.text3)
                    .pl(21.0),
            );
        }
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
                        .child(
                            text("Run this command?")
                                .font(type_::TITLE)
                                .color(t.text),
                        )
                        .child(
                            text(command_display)
                                .font(type_::MONO_CAPTION.mono())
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
                                    let _ = answer.send(false);
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Always")
                                .variant(ButtonVariant::Outline)
                                .on_press(move |s: &mut App, _tx: &mut Tx| {
                                    let _ = pending_answer(&command_always, s, true);
                                    s.cmds
                                        .send(crate::state::Cmd::AllowAlways(command_always.clone()))
                                        .ok();
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Allow")
                                .variant(ButtonVariant::Submit)
                                .on_press(move |s: &mut App, _tx: &mut Tx| {
                                    let _ = pending_answer(&command, s, true);
                                })
                                .build(k),
                        ),
                ),
        )
}

fn pending_answer(_command: &str, s: &mut App, approved: bool) -> Result<(), ()> {
    if let Some(pending) = s.pending_approval.take() {
        let _ = pending.answer.send(approved);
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
    let live = s.live.clone().unwrap_or_default();
    let elapsed = now_ms().saturating_sub(live.started_ms).div_ceil(1000);
    let phase = match &live.phase {
        crate::state::LivePhase::Thinking => ("thinking".to_owned(), t.running),
        crate::state::LivePhase::Running => ("running".to_owned(), t.info),
        crate::state::LivePhase::Retrying { error, attempt, total, deadline_ms } => {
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
        .child(
            text(format!("{elapsed}s"))
                .font(type_::MONO_CAPTION.mono())
                .color(t.text3),
        )
        .child(
            text("· esc cancels")
                .font(type_::MONO_CAPTION.mono())
                .color(t.text3),
        );
    if !live.thinking_tail.is_empty() {
        strip = strip.child(spacer()).child(
            text(format!("· {}", live.thinking_tail))
                .font(type_::MONO_CAPTION.mono())
                .color(t.text3)
                .max_w(520.0),
        );
    }
    strip
}

fn composer(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let _ = k;
    let running = s.running;
    let border = if running { t.border_strong } else { t.accent };
    let placeholder = if s.backend.is_some() {
        "Ask rhema to change something…"
    } else {
        "Connect a provider to start…"
    };
    let input = rune::text_input(&s.composer, type_::BODY.mono())
        .key("composer-input")
        .label("Prompt")
        .w_full()
        .min_h(44.0)
        .max_h(160.0)
        .padding(space::S3)
        .placeholder(placeholder, t.text3)
        .color(t.text)
        .on_edit(|s: &mut App| &mut s.composer)
        .on_submit(|s: &mut App, _tx: &mut Tx| submit(s));

    let send_button = el()
        .key("send")
        .role("button")
        .label("Send")
        .size(30.0, 30.0)
        .center()
        .radius(radius::SM)
        .fill(if running { Color::TRANSPARENT } else { t.accent })
        .hover(if running { Color::TRANSPARENT } else { t.accent.alpha(0.85) })
        .on_press(|s: &mut App| submit(s))
        .child(
            icon(if running { &icons::X } else { &icons::ARROW_UP }, 15.0)
                .color(if running { t.text2 } else { t.on_accent }),
        );

    let hints = row()
        .key("hints")
        .w_full()
        .px(4.0)
        .pt(4.0)
        .gap(space::S2)
        .child(
            text("enter send · shift+enter newline")
                .font(type_::MONO_CAPTION.mono())
                .color(t.text3),
        )
        .child(spacer())
        .child(model_chip(s, t));

    col()
        .key("composer")
        .w_full()
        .px(16.0)
        .pb(space::S2)
        .gap(4.0)
        .child(
            row()
                .key("composer-box")
                .w_full()
                .min_h(48.0)
                .px(space::S2)
                .py(6.0)
                .gap(space::S2)
                .center_y()
                .radius(radius::MD)
                .fill(t.surface)
                .border(if running { 1.0 } else { 1.0 }, border)
                .child(
                    row()
                        .gap(4.0)
                        .pt(2.0)
                        .child(
                            text("❯")
                                .font(type_::BODY.mono())
                                .color(if running { t.text3 } else { t.accent_text }),
                        ),
                )
                .child(input.grow(1.0).min_w(0.0))
                .child(send_button),
        )
        .child(hints)
}

fn model_chip(s: &App, t: &Theme) -> El {
    let model = s
        .footer_model()
        .unwrap_or_else(|| "no model".to_owned());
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
        .child(text(model).font(type_::MONO_CAPTION.mono()).color(t.text2))
        .child(text(effort).font(type_::MONO_CAPTION.mono()).color(t.accent_text))
}

fn submit(s: &mut App) {
    let prompt = s.composer.text.trim().to_owned();
    if prompt.is_empty() {
        return;
    }
    s.composer = rune::TextEdit::default();
    // The prompt shows as sent immediately; the worker queues it.
    s.rows.push(Row::User(prompt.clone()));
    s.cmds.send(crate::state::Cmd::Submit(prompt)).ok();
}

// --- Status bar ----------------------------------------------------------

fn statusbar(s: &App, t: &Theme) -> El {
    let (prefix, parents, folder) = footer_folder(&s.cfg.workspace, &s.cfg.home.home);
    let segs = col()
        .key("status-segs")
        .h_full()
        .center_y()
        .child(
            row()
                .gap(4.0)
                .center_y()
                .child(text(" ῥ").font(type_::MONO_CAPTION.mono()).color(t.accent_text))
                .child(dot(t))
                .child(text(s.cfg.profile_name.clone()).font(type_::MONO_CAPTION.mono()).color(t.accent_text))
                .child(dot(t))
                .child(icon(&icons::FOLDER, 11.0).color(t.text3))
                .child(
                    text(folder_label(&prefix, &parents, &folder))
                        .font(type_::MONO_CAPTION.mono())
                        .color(t.text2),
                ),
        );
    // Model / effort / context / cost ride when a backend is resolved.
    let mut right = row()
        .key("status-right")
        .gap(4.0)
        .center_y();
    match s.footer_model() {
        Some(model) => {
            right = right
                .child(dot(t))
                .child(text(model).font(type_::MONO_CAPTION.mono()).color(t.text2));
            let letter = effort_letter(s.thinking);
            if !letter.is_empty() {
                right = right
                    .child(dot(t))
                    .child(text(letter).font(type_::MONO_CAPTION.mono()).color(t.text3));
            }
            let used = s.last_usage.map(|u| u.input_tokens as u64).unwrap_or(0);
            let limit = s.context_window;
            let fraction = limit
                .map(|limit| (used as f64 / limit as f64).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let mut context = format_tokens(Some(used));
            if let Some(limit) = limit {
                context.push_str(&format!("/{} ({:.1}%)", format_tokens(Some(limit)), fraction * 100.0));
            }
            right = right
                .child(dot(t))
                .child(text(context).font(type_::MONO_CAPTION.mono()).color(t.text3))
                .child(dot(t))
                .child(
                    text(cost_text(s.cost))
                        .font(type_::MONO_CAPTION.mono())
                        .color(t.text3),
                );
        }
        None => {
            right = right.child(
                text("· no provider; open settings")
                    .font(type_::MONO_CAPTION.mono())
                    .color(t.error),
            );
        }
    }
    if s.loading_session {
        right = right.child(
            text("· loading session…")
                .font(type_::MONO_CAPTION.mono())
                .color(t.text3),
        );
    }

    row()
        .key("statusbar")
        .w_full()
        .h(STATUSBAR_H)
        .px(space::S2)
        .gap(space::S2)
        .center_y()
        .fill(t.ground)
        .child(segs)
        .child(spacer())
        .child(right)
}

fn dot(t: &Theme) -> El {
    text("·").font(type_::MONO_CAPTION.mono()).color(t.text3)
}

// --- Shared helpers ------------------------------------------------------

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
    format!("\u{3c1} \u{b7} {}", folder_label(&prefix, &parents, &folder))
}

pub(crate) fn format_tokens(tokens: Option<u64>) -> String {
    match tokens {
        None => "?".to_owned(),
        Some(tokens) if tokens >= 1_000_000 => format!("{:.1}M", tokens as f64 / 1_000_000.0),
        Some(tokens) if tokens >= 10_000 => format!("{}k", tokens / 1_000),
        Some(tokens) => format!("{tokens}"),
    }
}

fn cost_text(cost: f64) -> String {
    if cost >= 0.01 || cost == 0.0 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.4}")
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
pub fn footer_folder(workspace: &std::path::Path, home: &std::path::Path) -> (String, Vec<String>, String) {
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
