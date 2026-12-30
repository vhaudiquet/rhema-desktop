//! Draft persistence and per-session draft switching.

use super::*;

pub(crate) fn has_draft_content(
    text: &str,
    pending: &[state::PendingImage],
    files: &[state::PendingFile],
) -> bool {
    !text.trim().is_empty() || !pending.is_empty() || !files.is_empty()
}

/// Converts one saved draft into the window's composer state.
pub(crate) fn draft_from_saved(saved: config::SavedDraft) -> state::ComposerDraft {
    let mut composer = rune::TextEdit::default();
    composer.replace_text(saved.text);
    let pending = saved
        .images
        .into_iter()
        .map(|image| state::PendingImage {
            name: image.name,
            media: image.media,
            b64: image.b64,
            preview: rune::Pixels::new(),
        })
        .collect();
    let files = saved
        .files
        .into_iter()
        .map(|file| state::PendingFile {
            name: file.name,
            path: file.path,
            mime: file.mime,
            size: file.size,
        })
        .collect();
    state::ComposerDraft {
        composer,
        pending,
        files,
        workspace: saved.workspace,
    }
}

/// Serializes composer text and pending attachments for disk.
pub(crate) fn saved_from_parts(
    text: &str,
    pending: &[state::PendingImage],
    files: &[state::PendingFile],
    workspace: Option<std::path::PathBuf>,
) -> config::SavedDraft {
    config::SavedDraft {
        text: text.to_owned(),
        images: pending
            .iter()
            .map(|image| config::SavedDraftImage {
                name: image.name.clone(),
                media: image.media,
                b64: image.b64.clone(),
            })
            .collect(),
        files: files
            .iter()
            .map(|file| config::SavedDraftFile {
                name: file.name.clone(),
                path: file.path.clone(),
                mime: file.mime.clone(),
                size: file.size,
            })
            .collect(),
        workspace,
    }
}

/// Every unsent draft the sidebar can show: hidden sessions plus the
/// active composer under its session id.
pub(crate) fn saved_drafts(s: &App) -> std::collections::BTreeMap<String, config::SavedDraft> {
    let mut drafts = std::collections::BTreeMap::new();
    for (id, draft) in &s.drafts {
        if has_draft_content(&draft.composer.text, &draft.pending, &draft.files) {
            drafts.insert(
                id.clone(),
                saved_from_parts(
                    &draft.composer.text,
                    &draft.pending,
                    &draft.files,
                    draft.workspace.clone(),
                ),
            );
        }
    }
    if has_draft_content(&s.composer.text, &s.pending, &s.pending_files) {
        let key = s.active_session.clone().or_else(|| s.active_draft.clone());
        if let Some(id) = key {
            let workspace = state::is_temp_draft_key(&id).then(|| {
                if s.active.workspace.as_os_str().is_empty() {
                    s.cfg.workspace.clone()
                } else {
                    s.active.workspace.clone()
                }
            });
            drafts.insert(
                id,
                saved_from_parts(&s.composer.text, &s.pending, &s.pending_files, workspace),
            );
        }
    }
    drafts
}

/// Writes the unsent drafts to disk so they survive a restart and
/// show again when their session is opened. Only this window's changes
/// merge into the shared file, keeping another window's drafts.
pub(crate) fn persist_drafts(s: &mut App) {
    let current = saved_drafts(s);
    s.saved_drafts_on_disk = config::merge_drafts(&s.cfg.home, &s.saved_drafts_on_disk, &current);
}

/// Switches to one of this window's local temporary new-conversation
/// drafts, preserving the current composer under its own key.
pub(crate) fn switch_to_draft(s: &mut App, key: &str) {
    if s.active_session.is_none() && s.active_draft.as_deref() == Some(key) {
        return;
    }
    let workspace = s
        .drafts
        .get(key)
        .and_then(|draft| draft.workspace.clone())
        .unwrap_or_else(|| s.cfg.workspace.clone());
    if s.active_session.is_none() {
        let before = s.view_key();
        let current_workspace = s.cfg.workspace.clone();
        stash_draft(s, before.as_deref(), &current_workspace);
        s.active_draft = Some(key.to_owned());
        restore_draft(s, Some(key));
        persist_drafts(s);
    } else {
        s.active_draft = Some(key.to_owned());
    }
    apply_event(
        s,
        UiEvent::SessionDraft {
            workspace: workspace.clone(),
        },
    );
    if s.cmds.send(Cmd::NewSessionIn(workspace)).is_err() {
        s.notices.push(state::Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: state::NoticeKind::Error,
        });
    }
    crate::view::hydrate_pending_previews(s);
}
/// Records the transcript side of an accepted prompt in the shared state.
pub(crate) fn record_submission(
    s: &mut App,
    prompt: String,
    sent: Vec<state::SentImage>,
    files: Vec<state::SentFile>,
    defer: bool,
    id: u64,
) {
    rhema_acp_client::reduce::record_submission_with_id(
        &mut s.backend_state,
        prompt,
        sent,
        files,
        defer,
        id,
    );
}
pub(crate) fn stash_draft(s: &mut App, id: Option<&str>, current_workspace: &std::path::Path) {
    let Some(id) = id else {
        return;
    };
    if !has_draft_content(&s.composer.text, &s.pending, &s.pending_files) {
        s.drafts.remove(id);
        return;
    }
    let workspace = state::is_temp_draft_key(id).then(|| {
        s.drafts
            .get(id)
            .and_then(|draft| draft.workspace.clone())
            .unwrap_or_else(|| current_workspace.to_path_buf())
    });
    s.drafts.insert(
        id.to_owned(),
        state::ComposerDraft {
            composer: std::mem::take(&mut s.composer),
            pending: std::mem::take(&mut s.pending),
            files: std::mem::take(&mut s.pending_files),
            workspace,
        },
    );
}

pub(crate) fn restore_draft(s: &mut App, id: Option<&str>) {
    let draft = id.and_then(|id| s.drafts.remove(id)).unwrap_or_default();
    s.composer = draft.composer;
    s.pending = draft.pending;
    s.pending_files = draft.files;
    crate::view::hydrate_pending_previews(s);
}
