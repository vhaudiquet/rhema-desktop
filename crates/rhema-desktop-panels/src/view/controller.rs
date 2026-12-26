//! State-changing view actions: attach images, submit, cancel, hydrate previews, pick effort.

use super::*;

/// Attaches image files dropped on the main pane, up to the six-image
/// composer limit.
pub(crate) fn attach_dropped_paths(s: &mut App, paths: &[std::path::PathBuf]) {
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
pub(crate) fn attach_file(s: &mut App, handle: &rune::FileHandle) {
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
pub(crate) fn attach_bytes(s: &mut App, name: &str, bytes: &[u8]) {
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

pub(crate) fn submit(s: &mut App, tx: &mut Tx) {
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
