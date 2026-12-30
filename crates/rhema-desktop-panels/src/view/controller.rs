//! State-changing view actions: attach files, submit, cancel, hydrate previews, pick effort.

use super::*;

/// The most attachments one prompt carries, images and files together.
/// Six 15 MB attachments match the broker wire's frame budget.
const MAX_ATTACHMENTS: usize = 6;

/// Free composer attachment slots, or `None` with a notice when the strip
/// is full.
fn attachment_room(s: &mut App) -> Option<usize> {
    let used = s.pending.len() + s.pending_files.len();
    let room = MAX_ATTACHMENTS.saturating_sub(used);
    if room == 0 {
        s.notices.push(crate::state::Notice {
            text: format!("at most {MAX_ATTACHMENTS} attachments per prompt"),
            kind: crate::state::NoticeKind::Info,
        });
        return None;
    }
    Some(room)
}

/// Attaches dropped files: an image becomes a provider image block,
/// every other file links by path. Files need no vision; only images do.
pub(crate) fn attach_dropped_paths(s: &mut App, paths: &[std::path::PathBuf]) {
    for path in paths {
        if attachment_room(s).is_none() {
            return;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "dropped file".to_owned());
        // The image sniff reads only the magic bytes, so dropping a
        // video never pulls the whole file into memory.
        let head = read_head(path);
        let is_image = head
            .as_deref()
            .and_then(rhema_core::message::ImageMediaType::sniff)
            .is_some();
        if is_image {
            if !s.vision_enabled() {
                // The agent refuses image blocks, but it can still open
                // the file from disk like any other.
                attach_file_path(s, path);
                continue;
            }
            match std::fs::read(path) {
                Ok(bytes) => attach_bytes(s, &name, &bytes),
                Err(_) => s.notices.push(crate::state::Notice {
                    text: format!("cannot read {name}"),
                    kind: crate::state::NoticeKind::Error,
                }),
            }
        } else {
            attach_file_path(s, path);
        }
    }
}

/// The first bytes of a file, enough for format sniffing.
fn read_head(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 64];
    let read = file.read(&mut head).ok()?;
    head[..read].to_vec().into()
}

/// Opens the file picker and attaches the chosen files to the next
/// prompt. Images ride the image route; everything else links by path.
pub(crate) fn pick_files(s: &mut App, tx: &mut Tx) {
    let Some(room) = attachment_room(s) else {
        return;
    };
    let options = rune::FileDialogOptions {
        title: "Attach files".into(),
        // No filter: every file type attaches, which is the point.
        filters: Vec::new(),
        ..Default::default()
    };
    tx.pick_files(
        options,
        move |s: &mut App, answer: rune::FileHandlesResult, _tx: &mut Tx| {
            let Ok(Some(handles)) = answer else {
                return;
            };
            let room =
                room.min(MAX_ATTACHMENTS.saturating_sub(s.pending.len() + s.pending_files.len()));
            for handle in handles.into_iter().take(room) {
                attach_handle(s, &handle);
            }
        },
    );
}

/// Reads a picked file into the pending strip.
pub(crate) fn attach_handle(s: &mut App, handle: &rune::FileHandle) {
    let name = handle.name().to_owned();
    let path = handle.path().map(|path| path.to_path_buf());
    // Sniff the magic bytes first, so picking a video never reads the
    // whole file into memory.
    let is_image = path
        .as_deref()
        .and_then(read_head)
        .as_deref()
        .and_then(rhema_core::message::ImageMediaType::sniff)
        .is_some();
    let image_block = is_image && s.vision_enabled();
    if !image_block {
        // A file links by path, which a picker handle supplies; an
        // image the agent cannot take as a block links the same way.
        match path {
            Some(path) => attach_file_path(s, &path),
            None => s.notices.push(crate::state::Notice {
                text: format!("{name} has no path to link"),
                kind: crate::state::NoticeKind::Error,
            }),
        }
        return;
    }
    let Ok(bytes) = handle.read_bytes() else {
        s.notices.push(crate::state::Notice {
            text: format!("cannot read {name}"),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    };
    attach_bytes(s, &name, &bytes);
}

/// Links one file by path: a chip now, a `resource` or `resource_link`
/// block when the prompt sends. The bytes are read only if the file is
/// small enough to embed.
pub(crate) fn attach_file_path(s: &mut App, path: &std::path::Path) {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string());
    let Ok(metadata) = std::fs::metadata(path) else {
        s.notices.push(crate::state::Notice {
            text: format!("cannot read {name}"),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    };
    if !metadata.is_file() {
        s.notices.push(crate::state::Notice {
            text: format!("{name} is not a file"),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    let size = metadata.len();
    let remote = s.active_environment().is_some();
    if remote && size > rhema_acp_client::files::MAX_FILE_BYTES as u64 {
        s.notices.push(crate::state::Notice {
            text: format!(
                "{name} is over the {} MB a remote environment accepts",
                rhema_acp_client::files::MAX_FILE_BYTES / (1024 * 1024)
            ),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    let canonical = rhema_acp_client::files::normalize_path(
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf()),
    );
    s.pending_files.push(crate::state::PendingFile {
        name,
        path: canonical,
        mime: rhema_acp_client::files::mime_for_path(path).to_owned(),
        size,
    });
    crate::persist_drafts(s);
}

/// Puts one image's bytes in the pending strip: sniffed, base64 for
/// the provider, a preview for the chip. The pick dialog, a clipboard
/// paste, and a file drop all land here.
pub(crate) fn attach_bytes(s: &mut App, name: &str, bytes: &[u8]) {
    const MAX_BYTES: usize = rhema_acp_client::files::MAX_FILE_BYTES;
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
    if prompt.is_empty() && !s.has_attachments() {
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
    // A remote environment cannot follow a path link, so every file
    // embeds there and stays under the embed cap. A local file embeds
    // too when small; a larger one only links its path.
    let remote = s.active_environment().is_some();
    let attachments = std::mem::take(&mut s.pending_files);
    let pending_files_backup = attachments.clone();
    let mut files = Vec::new();
    let mut unread = Vec::new();
    // An image the agent cannot take as an image block still helps as
    // a path the agent can open with its tools.
    let takes_images = s.vision_enabled();
    for attachment in attachments {
        let is_image = read_head(&attachment.path)
            .as_deref()
            .and_then(rhema_core::message::ImageMediaType::sniff)
            .is_some();
        let embeds = !(is_image && !takes_images)
            && (remote || attachment.size <= rhema_acp_client::files::MAX_FILE_BYTES as u64);
        // `None` means the read failed and the file stays behind;
        // `Some(None)` is a file that links by path.
        let read = if embeds {
            std::fs::read(&attachment.path).ok().map(|bytes| {
                use base64::Engine as _;
                Some(base64::engine::general_purpose::STANDARD.encode(bytes))
            })
        } else {
            Some(None)
        };
        let Some(b64) = read else {
            // An unreadable file stays behind, with a notice; the rest
            // of the prompt still sends.
            s.notices.push(crate::state::Notice {
                text: format!("cannot read {}", attachment.name),
                kind: crate::state::NoticeKind::Error,
            });
            unread.push(attachment);
            continue;
        };
        files.push(rhema_acp_client::state::PromptFile {
            name: attachment.name.clone(),
            path: attachment.path.to_string_lossy().into_owned(),
            mime: attachment.mime.clone(),
            size: attachment.size,
            b64,
        });
    }
    s.pending_files = unread;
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
    let sent_files: Vec<crate::state::SentFile> = files
        .iter()
        .map(|file| crate::state::SentFile {
            name: file.name.clone(),
            mime: file.mime.clone(),
            size: file.size,
        })
        .collect();
    let defer = s.turn_pending();
    let prompt_id = crate::state::next_prompt_id();
    crate::record_submission(s, prompt.clone(), sent, sent_files, defer, prompt_id);
    if s.cmds
        .send(crate::state::Cmd::Submit {
            prompt,
            images,
            files,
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
        s.pending_files = pending_files_backup;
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
    // File chips render from their path; only image previews decode.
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
