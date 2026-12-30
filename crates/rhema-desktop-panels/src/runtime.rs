//! The panel runtime: startup, frame polling, session actions and event
//! reactions. Draft persistence, global keys, remote folder suggestions,
//! and the deterministic scene fixtures live in submodules.

use crate::state::{App, CatalogState, Cmd, LivePhase, LiveTurn, Row, ToolRow, UiEvent};
use crate::{palette, state, view};
use rhema_acp_client::config;
use rune::{Key, KeyEvent, Tx};

pub fn initial_state(
    cfg: config::Cfg,
    prefs: config::Prefs,
    cmds: std::sync::mpsc::Sender<Cmd>,
    events: std::sync::mpsc::Receiver<UiEvent>,
    waker: state::Waker,
    test_prompt: Option<String>,
) -> App {
    let sidebar_open = prefs.sidebar_open.unwrap_or(true);
    let appearance = prefs.appearance.unwrap_or(palette::Appearance::Dark);
    let colors = palette::initial_palette(prefs.colors.as_deref(), &cfg.doc.rest);
    let content_size = prefs.content_size.unwrap_or(view::CONTENT_SIZE_DEFAULT);
    let saved_drafts_on_disk = config::load_drafts(&cfg.home);
    let drafts = saved_drafts_on_disk
        .clone()
        .into_iter()
        .filter_map(|(id, saved)| {
            let draft = draft_from_saved(saved);
            has_draft_content(&draft.composer.text, &draft.pending, &draft.files)
                .then_some((id, draft))
        })
        .collect();
    let backend_state = state::BackendState::new(cfg, prefs);
    let markdown_images =
        crate::images::MarkdownImages::new(waker.clone()).with_commands(cmds.clone());
    markdown_images.set_scope(backend_state.prefs.active_environment.clone());
    App {
        backend_state,
        events,
        cmds,
        waker,
        test_prompt,
        sidebar_open,
        sidebar_active_only: false,
        appearance,
        colors,
        composer: rune::TextEdit::default(),
        settings_open: false,
        settings: state::SettingsUi {
            size_field: rune_kit::NumberFieldState::new(Some(f64::from(content_size))),
            ..Default::default()
        },
        login: None,
        picker: state::ModelPicker::default(),
        effort_picker: false,
        workspace_picker: state::WorkspacePicker::default(),
        environment_picker: false,
        palette: state::CommandPalette::default(),
        slash: state::SlashMenu::default(),
        pending: Vec::new(),
        pending_files: Vec::new(),
        drafts,
        active_draft: Some(state::new_draft_key()),
        saved_drafts_on_disk,
        images: None,
        previews: std::collections::HashMap::new(),
        markdown_images,
        gallery_pages: std::collections::HashMap::new(),
        image_zoom: rune_kit::ImageZoom::new(),
        viewing: None,
        session_menu: None,
        renaming_session: None,
        window_title: None,
        focused_once: false,
        reconnect_attempt: 0,
        reconnect_due: None,
        network_online: None,
        project_error: None,
        remote_project: None,
        remote_folders: std::collections::HashMap::new(),
        remote_folder_listing: rune::Latest::default()
            .debounce(std::time::Duration::from_millis(220)),
    }
}
/// The startup hook: installs the frame waker and flushes whatever the
/// worker already queued.
pub fn setup(s: &mut App, waker: rune::runtime::Waker) {
    let frame_waker = waker.clone();
    s.waker.set(move || frame_waker());
    s.images = Some(std::sync::Arc::new(rune::ImageCache::new(waker.clone())));
    s.remote_folder_listing.set_waker(waker.clone());
    crate::view::hydrate_previews(s);
    crate::view::hydrate_pending_previews(s);
    // A saved remote environment attaches when the window opens. The
    // worker leaves that connection to this startup refresh so the same
    // attempt, retry ladder, and progress state as the Refresh button run.
    s.refresh_connection_on_startup();
    waker();
}

/// Drains the worker's event feed before every frame's input routes.
pub fn poll(s: &mut App, elapsed: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if s.markdown_images.poll() {
        changed = true;
    }
    if poll_remote_folders(s) {
        changed = true;
    }
    if s.image_zoom.poll(elapsed, tx) {
        changed = true;
    }
    while let Ok(event) = s.events.try_recv() {
        apply_window_event(s, event);
        changed = true;
    }
    let had_reconnect = s.reconnect_due.is_some();
    if let Some(wait) = s.poll_reconnect(std::time::Instant::now()) {
        tx.wake_after(wait);
    } else if had_reconnect {
        changed = true;
    }
    s.markdown_images
        .set_scope(s.prefs.active_environment.clone());
    if crate::settings::poll_login(s, tx) {
        changed = true;
    }
    // The composer takes focus once, so the window opens ready to type.
    if !s.focused_once {
        s.focused_once = true;
        tx.focus("composer-input", false);
    }
    // The test hook fires on the UI thread, through the same submit the
    // composer presses.
    if s.backend.is_some()
        && !s.environment_connecting
        && let Some(prompt) = s.test_prompt.take()
    {
        crate::view::submit_text(s, prompt);
    }
    // The window title reads like the TUI's terminal title: mark, then
    // the workspace folder the footer spells.
    let mut title = view::window_title(&s.cfg.workspace, s.workspace_home.as_deref());
    if let Some(environment) = s.active_environment() {
        title = format!("{} · {title}", environment.name);
    }
    if s.window_title.as_deref() != Some(title.as_str()) {
        tx.set_title(title.clone());
        s.window_title = Some(title);
        changed = true;
    }
    changed
}

/// Refreshes a disconnected remote attachment once the host network is
/// online, including the initial status reported at startup.
pub fn on_network_change(s: &mut App, status: rune::NetworkStatus, _tx: &mut Tx) {
    let online = status.is_online();
    s.network_online = Some(online);
    if online
        && s.active_environment().is_some()
        && s.backend.is_none()
        && !s.environment_connecting
    {
        s.refresh_connection();
    }
}
/// Why a new conversation cannot start right now, when it cannot.
pub(crate) fn new_session_block(s: &App) -> Option<&'static str> {
    if s.backend.is_none() || s.environment_connecting {
        Some(if s.environment_connecting {
            "Wait for the environment switch to finish before starting a session."
        } else {
            "The agent is not connected."
        })
    } else {
        None
    }
}

/// Lets the user pick a folder for a fresh conversation in another project.
pub(crate) fn open_new_project(s: &mut App, tx: &mut Tx) {
    s.project_error = None;
    if let Some(text) = new_session_block(s) {
        s.project_error = Some(text.to_owned());
        s.notices.push(state::Notice {
            text: text.to_owned(),
            kind: state::NoticeKind::Info,
        });
        return;
    }
    if s.active_environment().is_some() {
        open_remote_project_dialog(s);
        return;
    }
    let options = rune::FileDialogOptions {
        title: "Open a new project".into(),
        directory: Some(s.cfg.workspace.clone()),
        ..Default::default()
    };
    tx.open_folder(options, |s: &mut App, result, _tx| match result {
        Ok(Some(folder)) => {
            let folder =
                rhema_acp_client::files::normalize_path(folder.canonicalize().unwrap_or(folder));
            open_new_session(s, Some(folder));
        }
        Ok(None) => {}
        Err(err) => {
            let text = format!("cannot open the folder picker: {err}");
            s.project_error = Some(text.clone());
            s.notices.push(state::Notice {
                text,
                kind: state::NoticeKind::Error,
            });
        }
    });
}
/// Switches to a new conversation draft in the current project or the
/// given workspace. The backend creates no agent session until the first
/// prompt is sent.
pub(crate) fn open_new_session(s: &mut App, workspace: Option<std::path::PathBuf>) {
    if let Some(text) = new_session_block(s) {
        s.notices.push(state::Notice {
            text: text.to_owned(),
            kind: state::NoticeKind::Info,
        });
        return;
    }
    let target = workspace.unwrap_or_else(|| s.cfg.workspace.clone());
    if s.active_session.is_none() {
        // Already on a draft: keep its text under its own temporary key and
        // start a fresh draft without waiting for the backend round trip.
        let before = s.view_key();
        let current_workspace = s.cfg.workspace.clone();
        stash_draft(s, before.as_deref(), &current_workspace);
        let key = state::new_draft_key();
        s.active_draft = Some(key.clone());
        restore_draft(s, Some(&key));
        persist_drafts(s);
    } else {
        // apply_event sees the selected session become None and stashes the
        // old composer under the session id while restoring this new draft.
        s.active_draft = Some(state::new_draft_key());
    }
    apply_event(
        s,
        UiEvent::SessionDraft {
            workspace: target.clone(),
        },
    );
    if s.cmds.send(Cmd::NewSessionIn(target)).is_err() {
        s.notices.push(state::Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: state::NoticeKind::Error,
        });
    }
}
/// Shows or hides the session sidebar and persists the choice.
pub(crate) fn toggle_sidebar(s: &mut App) {
    s.sidebar_open = !s.sidebar_open;
    if !s.sidebar_open {
        s.session_menu = None;
    }
    s.prefs.sidebar_open = Some(s.sidebar_open);
    save_ui_prefs(s);
}

/// Switches to another already-open session without a worker round trip.
pub(crate) fn switch_to_open_session(s: &mut App, key: &str) -> bool {
    let before = s.view_key();
    let before_workspace = s.cfg.workspace.clone();
    if !s.switch_session(key) {
        return false;
    }
    s.loading_session = false;
    s.loading_session_target = None;
    s.active_draft = None;
    stash_draft(s, before.as_deref(), &before_workspace);
    let after = s.view_key();
    restore_draft(s, after.as_deref());
    persist_drafts(s);
    let _ = s.cmds.send(Cmd::SelectSession(after.clone()));
    if s.settings_open && s.settings.section == state::SettingsSection::Mcp {
        crate::settings::send_mcp(s, crate::mcp::Command::List);
    }
    crate::view::hydrate_previews(s);
    true
}
/// Merges this window's changed preference fields into the shared prefs
/// file under the cross-process lock, then sends the merged snapshot to
/// the worker, which merges its live environment metadata and models.
pub(crate) fn save_ui_prefs(s: &mut App) {
    let merged = config::merge_prefs(&s.cfg.home, &s.prefs_base, &s.prefs);
    s.prefs = merged.clone();
    s.prefs_base = merged.clone();
    let _ = s.cmds.send(Cmd::PrefsChanged(Box::new(merged)));
}

/// Switches the color palette and saves the choice beside the config.
pub(crate) fn set_colors(s: &mut App, colors: palette::Palette) {
    if s.colors == colors {
        return;
    }
    s.colors = colors;
    let mut prefs = s.prefs.clone();
    prefs.colors = Some(colors.stored_name().to_owned());
    s.prefs = prefs;
    save_ui_prefs(s);
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0)
}
mod drafts;
mod events;
mod keys;
mod remote_folders;
mod scenes;

pub(crate) use drafts::*;
pub(crate) use events::*;
pub use keys::on_key;
pub(crate) use remote_folders::*;
pub use scenes::{PanelScene, scenes};

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_acp_client::state::BackendInfo;

    fn event_app(home: &std::path::Path) -> (App, std::sync::mpsc::Receiver<crate::state::Cmd>) {
        let (cmds, cmds_rx) = std::sync::mpsc::channel();
        let (_events_tx, events) = std::sync::mpsc::channel();
        let cfg = config::Cfg {
            home: config::Home::under_home(home),
            doc: Default::default(),
            profile_name: String::new(),
            workspace: home.to_path_buf(),
        };
        let s = crate::initial_state(
            cfg,
            Default::default(),
            cmds,
            events,
            state::Waker::default(),
            None,
        );
        (s, cmds_rx)
    }

    fn backend_ready(model: &str) -> UiEvent {
        UiEvent::BackendReady(BackendInfo {
            kind: "openai".to_owned(),
            instance: None,
            model: Some(model.to_owned()),
            vision: None,
            reasoning_levels: Vec::new(),
        })
    }

    #[test]
    fn an_attach_seeds_a_saved_default_only_without_one() {
        let dir = std::env::temp_dir().join(format!("rhema-restore-gate-{}", std::process::id()));
        let (mut s, cmds_rx) = event_app(&dir);
        s.prefs.active_environment = Some("k6".to_owned());
        s.prefs
            .environment_models
            .insert("environment:k6".to_owned(), "subq/kimi-k3".to_owned());

        // The backend already names a default: a click here, another
        // window, or the remote saved it, and the memory must not revert it.
        // Booted precedes BackendReady and carries that default.
        s.default_model = Some("other/model".to_owned());
        apply_event(&mut s, backend_ready("other/model"));
        assert!(cmds_rx.try_recv().is_err(), "no restore may be sent");

        // A backend without a default adopts the desktop's saved choice.
        s.default_model = None;
        apply_event(&mut s, backend_ready("other/model"));
        assert!(matches!(
            cmds_rx.try_recv(),
            Ok(Cmd::SetDefaultModel(model)) if model == "subq/kimi-k3"
        ));
    }

    use rhema_acp_client::reduce::{
        fold_live_text, push_text_delta, resume_live_turn, reveal_user_bubble, set_qualified_model,
        steer_transcript, submit_transcript,
    };

    #[test]
    fn saved_drafts_restore_text_and_attachments() {
        let saved = config::SavedDraft {
            text: "remember this".to_owned(),
            images: vec![config::SavedDraftImage {
                name: "shot.png".to_owned(),
                media: rhema_core::message::ImageMediaType::Png,
                b64: "aGVsbG8=".to_owned(),
            }],
            files: vec![config::SavedDraftFile {
                name: "demo.mp4".to_owned(),
                path: std::path::PathBuf::from("/home/u/demo.mp4"),
                mime: "video/mp4".to_owned(),
                size: 4_000_000,
            }],
            workspace: None,
        };
        let draft = draft_from_saved(saved.clone());

        assert_eq!(draft.composer.text, "remember this");
        assert_eq!(draft.pending.len(), 1);
        assert_eq!(draft.pending[0].name, "shot.png");
        assert_eq!(draft.files.len(), 1);
        assert_eq!(
            draft.files[0].path,
            std::path::PathBuf::from("/home/u/demo.mp4")
        );
        assert_eq!(
            saved_from_parts(&draft.composer.text, &draft.pending, &draft.files, None),
            saved
        );
    }

    #[test]
    fn human_size_reads_like_a_chip() {
        use crate::view::human_size;
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(40 * 1024), "40 KB");
        assert_eq!(human_size(4_000_000), "3.8 MB");
        assert_eq!(human_size(2 * 1024 * 1024 * 1024), "2.0 GB");
    }

    #[test]
    fn a_linked_file_rides_the_submit_and_the_user_row() {
        let dir = std::env::temp_dir().join(format!(
            "rhema-file-attach-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.txt");
        std::fs::write(&path, b"hello notes").unwrap();

        let (mut s, cmds_rx) = event_app(&dir);
        apply_event(&mut s, backend_ready("subq/kimi-k3"));
        crate::view::attach_file_path(&mut s, &path);
        assert_eq!(s.pending_files.len(), 1);
        assert_eq!(s.pending_files[0].mime, "text/plain");
        assert_eq!(s.pending_files[0].size, 11);

        crate::view::submit_text(&mut s, "summarize this".to_owned());
        let sent = cmds_rx
            .try_recv()
            .expect("the submit command reaches the worker");
        let Cmd::Submit { files, .. } = sent else {
            panic!("expected a submit command");
        };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "notes.txt");
        assert_eq!(files[0].mime, "text/plain");
        // A local file this small embeds its bytes.
        assert_eq!(files[0].b64.as_deref(), Some("aGVsbG8gbm90ZXM="));
        // The strip cleared, and the user row carries the chip data.
        assert!(s.pending_files.is_empty());
        assert!(matches!(
            s.active.rows.last(),
            Some(Row::User { files, .. }) if files.len() == 1 && files[0].name == "notes.txt"
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_oversized_local_file_links_instead_of_embedding() {
        let dir = std::env::temp_dir().join(format!(
            "rhema-file-link-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.mp4");
        std::fs::write(
            &path,
            vec![0u8; rhema_acp_client::files::MAX_FILE_BYTES + 1],
        )
        .unwrap();

        let (mut s, cmds_rx) = event_app(&dir);
        apply_event(&mut s, backend_ready("subq/kimi-k3"));
        crate::view::attach_file_path(&mut s, &path);
        crate::view::submit_text(&mut s, "what is in this video".to_owned());
        let sent = cmds_rx
            .try_recv()
            .expect("the submit command reaches the worker");
        let Cmd::Submit { files, .. } = sent else {
            panic!("expected a submit command");
        };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].mime, "video/mp4");
        // Over the cap the path links and no bytes ride the command.
        assert_eq!(files[0].b64, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_remote_environment_refuses_an_oversized_file_at_attach() {
        let dir = std::env::temp_dir().join(format!(
            "rhema-file-remote-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.mp4");
        std::fs::write(
            &path,
            vec![0u8; rhema_acp_client::files::MAX_FILE_BYTES + 1],
        )
        .unwrap();

        let (mut s, _cmds_rx) = event_app(&dir);
        apply_event(&mut s, backend_ready("subq/kimi-k3"));
        let environment = crate::remote::RemoteEnvironment {
            name: "k6".to_owned(),
            icon: "server".to_owned(),
            host: "dev@example.com".to_owned(),
            ..crate::remote::RemoteEnvironment::empty()
        };
        s.prefs.environments = vec![environment];
        s.prefs.active_environment = Some("k6".to_owned());

        crate::view::attach_file_path(&mut s, &path);
        // The remote strip stays empty and the notice says why.
        assert!(s.pending_files.is_empty());
        assert!(
            s.notices
                .iter()
                .any(|notice| notice.text.contains("remote environment"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn submitted_prompts_keep_their_bubbles_and_queue_order() {
        let mut rows = Vec::new();
        let mut awaiting = false;
        let mut queued = Vec::new();
        submit_transcript(
            &mut rows,
            &mut awaiting,
            &mut queued,
            "first".into(),
            Vec::new(),
            Vec::new(),
            false,
        );
        submit_transcript(
            &mut rows,
            &mut awaiting,
            &mut queued,
            "second".into(),
            Vec::new(),
            Vec::new(),
            true,
        );
        assert!(awaiting);
        assert_eq!(queued.len(), 1);
        assert!(matches!(
            rows.as_slice(),
            [Row::User { text, .. }] if text == "first"
        ));
        assert_eq!(queued[0].prompt, "second");
    }

    #[test]
    fn queued_bubbles_follow_the_answer_before_them() {
        let mut rows = vec![Row::User {
            text: "first".to_owned(),
            images: Vec::new(),
            files: Vec::new(),
        }];
        let mut awaiting = true;
        let mut queued = vec![state::QueuedPrompt {
            prompt: "second".to_owned(),
            sent: Vec::new(),
            files: Vec::new(),
            id: 0,
        }];

        reveal_user_bubble(&mut rows, &mut awaiting, &mut queued);
        assert_eq!(queued.len(), 1);
        assert_eq!(rows.len(), 1);
        rows.push(Row::Assistant {
            text: "first answer".to_owned(),
            streaming: false,
        });
        reveal_user_bubble(&mut rows, &mut awaiting, &mut queued);

        assert!(queued.is_empty());
        assert!(matches!(
            rows.as_slice(),
            [
                Row::User { text: first, .. },
                Row::Assistant { text: answer, .. },
                Row::User { text: second, .. }
            ] if first == "first" && answer == "first answer" && second == "second"
        ));
    }

    #[test]
    fn steering_folds_the_old_answer_before_its_bubble() {
        let mut rows = vec![Row::User {
            text: "first".to_owned(),
            images: Vec::new(),
            files: Vec::new(),
        }];
        let mut live = Some(LiveTurn {
            text: "first answer".to_owned(),
            ..LiveTurn::default()
        });
        let mut awaiting = false;
        let mut queued = vec![
            state::QueuedPrompt {
                prompt: "steer".to_owned(),
                sent: Vec::new(),
                files: Vec::new(),
                id: 0,
            },
            state::QueuedPrompt {
                prompt: "parked".to_owned(),
                sent: Vec::new(),
                files: Vec::new(),
                id: 0,
            },
        ];

        assert!(steer_transcript(
            &mut rows,
            &mut live,
            &mut awaiting,
            &mut queued
        ));
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].prompt, "parked");
        assert!(!awaiting);
        assert!(matches!(
            rows.as_slice(),
            [
                Row::User { text: first, .. },
                Row::Assistant { text: answer, .. },
                Row::User { text: steering, .. }
            ] if first == "first" && answer == "first answer" && steering == "steer"
        ));
        push_text_delta(&mut rows, &mut live, "steered answer".to_owned());
        assert_eq!(rows.len(), 3);
        assert!(live.is_some_and(|live| live.text == "steered answer"));
    }

    #[test]
    fn a_stale_steering_marker_does_not_split_the_answer() {
        let mut rows = Vec::new();
        let mut live = Some(LiveTurn {
            text: "still current".to_owned(),
            ..LiveTurn::default()
        });
        let mut awaiting = false;
        let mut queued = Vec::new();

        assert!(!steer_transcript(
            &mut rows,
            &mut live,
            &mut awaiting,
            &mut queued
        ));
        assert!(rows.is_empty());
        assert!(live.is_some_and(|live| live.text == "still current"));
    }

    #[test]
    fn a_resumed_answer_continues_in_one_live_row() {
        let mut rows = vec![
            Row::User {
                text: "question".to_owned(),
                images: Vec::new(),
                files: Vec::new(),
            },
            Row::Assistant {
                text: "hel".to_owned(),
                streaming: false,
            },
        ];
        let mut live = None;
        let mut running = false;
        let mut awaiting = false;
        resume_live_turn(
            &mut rows,
            &mut live,
            &mut running,
            &mut awaiting,
            Some("hel".to_owned()),
        );
        assert!(running);
        assert_eq!(rows.len(), 1);
        push_text_delta(&mut rows, &mut live, "lo".to_owned());
        fold_live_text(&mut rows, live.take().unwrap());
        assert!(matches!(
            rows.as_slice(),
            [
                Row::User { .. },
                Row::Assistant { text, streaming: false }
            ] if text == "hello"
        ));
    }

    #[test]
    fn the_footer_keeps_the_acp_instance_and_slashed_model_id() {
        let mut backend = state::BackendInfo {
            kind: "acp".to_owned(),
            instance: Some("rhema".to_owned()),
            model: Some("old-model".to_owned()),
            vision: None,
            reasoning_levels: Vec::new(),
        };
        set_qualified_model(&mut backend, "glm-coding-plan/glm-5.3-flash");
        assert_eq!(
            backend.qualified_model().as_deref(),
            Some("glm-coding-plan/glm-5.3-flash")
        );

        set_qualified_model(&mut backend, "openrouter/vendor/model");
        assert_eq!(
            backend.qualified_model().as_deref(),
            Some("openrouter/vendor/model")
        );

        set_qualified_model(&mut backend, "plain-model");
        assert_eq!(backend.qualified_model().as_deref(), Some("plain-model"));
    }

    #[test]
    fn standalone_text_chunks_form_one_assistant_row() {
        let mut rows = Vec::new();
        let mut live = None;
        push_text_delta(&mut rows, &mut live, "Reasoning is now".to_owned());
        push_text_delta(&mut rows, &mut live, " medium.".to_owned());
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            &rows[0],
            Row::Assistant { text, streaming: false } if text == "Reasoning is now medium."
        ));
    }

    #[test]
    fn remote_folder_queries_split_the_typed_path() {
        let home = std::path::Path::new("/home/dev");
        let query = remote_folder_query("~/pro", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "pro");

        let query = remote_folder_query("", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("~", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("~/prjs/", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev/prjs");
        assert_eq!(query.raw_parent, "~/prjs/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("~/prjs/rhe", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev/prjs");
        assert_eq!(query.raw_parent, "~/prjs/");
        assert_eq!(query.prefix, "rhe");

        let query = remote_folder_query("/srv/pri", Some(home)).unwrap();
        assert_eq!(query.directory, "/srv");
        assert_eq!(query.raw_parent, "/srv/");
        assert_eq!(query.prefix, "pri");

        let query = remote_folder_query("/", Some(home)).unwrap();
        assert_eq!(query.directory, "/");
        assert_eq!(query.raw_parent, "/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("proj", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "proj");

        assert_eq!(remote_folder_query("~/pro", None), None);
        assert_eq!(remote_folder_query("~other/x", Some(home)), None);
        assert_eq!(remote_folder_query("other/x", Some(home)), None);
    }

    #[test]
    fn remote_folder_suggestions_filter_and_complete_paths() {
        let home = std::path::Path::new("/home/dev");
        let names: Vec<String> = [
            ".config",
            "Downloads",
            "Notes",
            "Projects",
            "projects",
            "projects-old",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let query = remote_folder_query("~/pro", Some(home)).unwrap();
        assert_eq!(
            filter_remote_suggestions(&names, &query),
            vec![
                RemoteSuggestion {
                    name: "projects".to_owned(),
                    completion: "~/projects/".to_owned(),
                },
                RemoteSuggestion {
                    name: "projects-old".to_owned(),
                    completion: "~/projects-old/".to_owned(),
                },
            ]
        );

        let hidden = remote_folder_query("~/.c", Some(home)).unwrap();
        assert_eq!(
            filter_remote_suggestions(&names, &hidden),
            vec![RemoteSuggestion {
                name: ".config".to_owned(),
                completion: "~/.config/".to_owned(),
            }]
        );

        let all = remote_folder_query("~/", Some(home)).unwrap();
        let completions: Vec<String> = filter_remote_suggestions(&names, &all)
            .into_iter()
            .map(|suggestion| suggestion.completion)
            .collect();
        assert_eq!(
            completions,
            [
                "~/Downloads/",
                "~/Notes/",
                "~/Projects/",
                "~/projects/",
                "~/projects-old/",
            ]
        );
    }

    #[test]
    fn remote_folder_suggestions_keep_every_match() {
        let home = std::path::Path::new("/home/dev");
        let names: Vec<String> = (0..12).map(|index| format!("project-{index:02}")).collect();
        let query = remote_folder_query("~/", Some(home)).unwrap();
        let suggestions = filter_remote_suggestions(&names, &query);
        assert_eq!(suggestions.len(), names.len());
        assert_eq!(suggestions[11].name, "project-11");
    }

    #[test]
    fn remote_project_paths_expand_the_remote_home() {
        let home = std::path::Path::new("/home/dev");
        assert_eq!(
            remote_project_path("  ~/prjs/rhema  ", Some(home)).unwrap(),
            std::path::PathBuf::from("/home/dev/prjs/rhema")
        );
        assert_eq!(
            remote_project_path("~", Some(home)).unwrap(),
            std::path::PathBuf::from("/home/dev")
        );
        assert_eq!(
            remote_project_path("/srv/projects/app", Some(home)).unwrap(),
            std::path::PathBuf::from("/srv/projects/app")
        );
        assert!(remote_project_path("   ", Some(home)).is_err());
        assert!(remote_project_path("~/prjs/rhema", None).is_err());
    }
}
