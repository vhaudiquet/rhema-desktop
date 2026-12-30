//! Live work strip and composer: input, attachments and send/cancel controls.

use super::*;

// --- Live work + composer ------------------------------------------------

/// Live work stays outside the transcript and outlives the foreground
/// turn. Subagents pin first, then at most four shells, as in the TUI.
/// The region scrolls at a bounded height so it cannot displace the composer.
pub(crate) fn live_activity(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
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

pub(crate) fn live_subagent_row(t: &Theme, subagent: &LiveSubagent) -> El {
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

pub(crate) fn live_job_row(t: &Theme, job: &LiveJob) -> El {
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

pub(crate) fn live_elapsed(started_ms: u64) -> String {
    format_elapsed(now_ms().saturating_sub(started_ms))
}

pub(crate) fn format_elapsed(elapsed_ms: u64) -> String {
    let secs = elapsed_ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}min {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}min", secs / 3600, (secs % 3600) / 60)
    }
}

pub(crate) fn cost_text(cost: f64) -> String {
    if cost >= 0.01 || cost == 0.0 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.4}")
    }
}

pub(crate) fn composer_cancels(turn_pending: bool, has_prompt: bool) -> bool {
    turn_pending && !has_prompt
}

pub(crate) fn composer(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let running = s.running;
    let has_prompt = !s.composer.text.trim().is_empty() || s.has_attachments();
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
        .label("Attach files")
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .on_press(pick_files)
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
                .children((s.has_attachments()).then(|| {
                    row().key("pending-strip").w_full().gap(space::S2).children(
                        s.pending
                            .iter()
                            .enumerate()
                            .map(|(n, image)| pending_chip(t, image, n))
                            .chain(
                                s.pending_files
                                    .iter()
                                    .enumerate()
                                    .map(|(n, file)| pending_file_chip(t, file, n)),
                            ),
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

/// One linked file waiting in the composer: its name and size on a
/// removable chip.
pub(crate) fn pending_file_chip(t: &Theme, file: &crate::state::PendingFile, n: usize) -> El {
    let label = format!("Remove {}", file.name);
    row()
        .key(format!("pending-file-{n}"))
        .role("button")
        .label(label)
        .items_center()
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.surface)
        .border(1.0, t.border)
        .hover(t.border_strong)
        .px(space::S2)
        .py(space::S1)
        .max_w(240.0)
        .on_press(move |s: &mut App| {
            s.pending_files.remove(n);
            crate::persist_drafts(s);
        })
        .child(icon(&icons::FILE_TEXT, 13.0).shrink().color(t.text2))
        .child(
            text(file.name.clone())
                .font(TextStyle::new(12.0, 500.0))
                .color(t.text)
                .min_w(0.0)
                .shrink()
                .wrap_anywhere(),
        )
        .child(
            text(crate::view::rows::human_size(file.size))
                .font(TextStyle::new(11.0, 400.0))
                .color(t.text3)
                .shrink(),
        )
        .child(icon(&icons::X, 9.0).shrink().color(t.text3))
}

/// One picked image waiting in the composer: its thumbnail with a
/// remove badge.
pub(crate) fn pending_chip(t: &Theme, image: &crate::state::PendingImage, n: usize) -> El {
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
