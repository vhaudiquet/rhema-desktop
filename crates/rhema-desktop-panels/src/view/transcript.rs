//! Transcript list, main pane composition and the empty state.

use super::*;

// --- Main pane -----------------------------------------------------------

pub(crate) fn transcript(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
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

pub(crate) fn main_pane(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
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
            attach_dropped_paths(s, paths);
        })
        .children(parts)
}

/// The transcript's first screen: the welcome, or the onboarding when
/// no provider is usable yet.
pub(crate) fn empty_state(s: &App, t: &Theme, _k: &rune_kit::Kit) -> El {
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
