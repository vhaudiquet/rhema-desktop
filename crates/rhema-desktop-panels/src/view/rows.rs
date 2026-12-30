//! Transcript row renderers: user messages, tools and attachment tiles.

use super::*;

// --- Rows ----------------------------------------------------------------

/// A stable key for transcript row `index`, written into a stack buffer so
/// keying a long history allocates nothing.
pub(crate) fn row_key(index: usize, emit: &mut dyn FnMut(&str)) {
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
pub(crate) fn transcript_row(
    s: &App,
    t: &Theme,
    k: &rune_kit::Kit,
    index: usize,
    live_shown: bool,
) -> El {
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
        &queued.files,
        s.rows.len() + queued_index,
    )
}

pub(crate) fn row_view(s: &App, t: &Theme, k: &rune_kit::Kit, row_data: &Row, index: usize) -> El {
    let _ = s;
    match row_data {
        Row::User {
            text,
            images,
            files,
        } => user_row(s, t, k, text, images, files, index),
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

pub(crate) const ATTACHMENT_MAX_WIDTH: f32 = 132.0;
pub(crate) const ATTACHMENT_MAX_HEIGHT: f32 = 96.0;

pub(crate) fn attachment_tile_size(pixel_size: (u32, u32)) -> (f32, f32) {
    let (width, height) = pixel_size;
    if width == 0 || height == 0 {
        return (ATTACHMENT_MAX_WIDTH, ATTACHMENT_MAX_HEIGHT);
    }
    let scale = (ATTACHMENT_MAX_WIDTH / width as f32).min(ATTACHMENT_MAX_HEIGHT / height as f32);
    (width as f32 * scale, height as f32 * scale)
}

/// A byte count the way an attachment chip reads it: whole units, one
/// decimal only past 10.
pub(crate) fn human_size(size: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let size = size as f64;
    if size >= GB {
        format!("{:.1} GB", size / GB)
    } else if size >= MB {
        format!("{:.1} MB", size / MB)
    } else if size >= KB {
        format!("{:.0} KB", size / KB)
    } else {
        format!("{size} B")
    }
}

/// One linked file in a sent prompt: its icon, name, and size.
pub(crate) fn sent_file_chip(
    t: &Theme,
    file: &crate::state::SentFile,
    n: usize,
    index: usize,
) -> El {
    row()
        .key(format!("user-file-{index}-{n}"))
        .items_center()
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.surface)
        .border(1.0, t.border)
        .px(space::S2)
        .py(space::S1)
        .max_w(300.0)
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
            text(human_size(file.size))
                .font(TextStyle::new(11.0, 400.0))
                .color(t.text3)
                .shrink(),
        )
}

pub(crate) fn user_row(
    s: &App,
    t: &Theme,
    k: &rune_kit::Kit,
    prompt: &str,
    images: &[crate::state::SentImage],
    files: &[crate::state::SentFile],
    index: usize,
) -> El {
    let mut bubble = col()
        .key(format!("user-{index}"))
        .max_w(560.0)
        .min_w(0.0)
        .self_end()
        .radius(14.0)
        .fill(t.bubble);
    if !files.is_empty() {
        let mut strip = col().key(format!("user-files-{index}")).gap(space::S2);
        for (n, file) in files.iter().enumerate() {
            strip = strip.child(sent_file_chip(t, file, n, index));
        }
        bubble = bubble.child(strip.px(space::S3).pt(space::S2));
    }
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

pub(crate) fn tool_row(s: &App, t: &Theme, tool: &crate::state::ToolRow, index: usize) -> El {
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
