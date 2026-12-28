//! Event envelope helpers and the window reactions to backend events.

use super::*;

/// Routes one worker event: scoped events pass the generation fence,
/// remote image bytes reach the image cache, and the rest reduce into
/// the window state.
pub(crate) fn apply_window_event(s: &mut App, event: UiEvent) {
    match event {
        UiEvent::ScopedBackendEvent(generation, event) => {
            if generation == s.backend_generation {
                apply_window_event(s, *event);
            }
        }
        UiEvent::ImageData {
            request,
            data,
            error,
        } => {
            if let Some(cache) = s.images.clone() {
                s.markdown_images.complete(&cache, request, data, error);
            }
        }
        event => apply_event(s, event),
    }
}
/// The event inside any session or generation envelope.
pub(crate) fn event_payload(event: &UiEvent) -> &UiEvent {
    match event {
        UiEvent::SessionEvent { event, .. } | UiEvent::ScopedBackendEvent(_, event) => {
            event_payload(event)
        }
        event => event,
    }
}

/// Whether an event applies to the session the window is showing (or
/// makes a new session shown, as a load does).
pub(crate) fn event_targets_active(s: &App, event: &UiEvent) -> bool {
    match event {
        UiEvent::SessionEvent { session, event } => {
            matches!(event.as_ref(), UiEvent::SessionLoaded { .. })
                || s.active_session.as_deref() == Some(session.as_str())
        }
        UiEvent::ScopedBackendEvent(_, event) => event_targets_active(s, event),
        _ => true,
    }
}
/// Applies backend changes, then performs the reactions owned by this window.
pub(crate) fn apply_event(s: &mut App, event: UiEvent) {
    let active_target = event_targets_active(s, &event);
    let mut hydrate = false;
    let mut refresh_mcp = false;
    let before_session = s.active_session.clone();
    let before_view = s.view_key();
    let before_workspace = s.cfg.workspace.clone();
    let inner = event_payload(&event);
    let connection_restored = matches!(
        inner,
        UiEvent::EnvironmentChanged { .. } | UiEvent::BackendReady(_) | UiEvent::BackendSnapshot(_)
    );
    let environment_connecting = matches!(inner, UiEvent::EnvironmentConnecting(true));
    let backend_failed = matches!(inner, UiEvent::BackendFailed(_));
    let failed_target = match inner {
        UiEvent::EnvironmentFailed { target, .. } => Some(target.clone()),
        _ => None,
    };
    let restore_scoped_model = active_target
        && match inner {
            UiEvent::BackendReady(_) => true,
            UiEvent::BackendSnapshot(snapshot) => snapshot.restore_model,
            _ => false,
        };
    let preserve_catalog = active_target
        && match inner {
            UiEvent::PromptSubmitted { .. }
            | UiEvent::BackendSnapshot(_)
            | UiEvent::SessionLoaded { .. } => {
                hydrate = true;
                false
            }
            UiEvent::McpSupport(false) => {
                s.settings.mcp_add = None;
                false
            }
            UiEvent::Mcp {
                action: crate::mcp::Action::Put,
                ..
            } => {
                s.settings.mcp_add = None;
                false
            }
            UiEvent::McpFailed {
                error,
                action: crate::mcp::Action::Put,
            } => {
                if let Some(add) = s.settings.mcp_add.as_mut() {
                    add.error = Some(error.clone());
                    s.mcp.loading = false;
                }
                false
            }
            UiEvent::ModelChanged(_) => {
                s.picker.open = false;
                s.effort_picker = false;
                false
            }
            UiEvent::ThinkingChanged(_) => {
                s.effort_picker = false;
                false
            }
            UiEvent::EnvironmentChanged { .. } => {
                s.settings.environment_error = None;
                false
            }
            UiEvent::EnvironmentFailed { error, .. } => {
                s.settings.environment_error = Some(error.clone());
                false
            }
            UiEvent::BackendReady(_) => {
                s.picker.open
                    || (s.settings_open && s.settings.section == state::SettingsSection::Models)
            }
            _ => false,
        };
    if active_target
        && matches!(inner, UiEvent::SessionLoaded { .. })
        && s.settings_open
        && s.settings.section == state::SettingsSection::Mcp
    {
        refresh_mcp = true;
    }
    // Image previews belong to the window, so hidden-session rows need
    // them too before a switch shows that transcript.
    if matches!(
        inner,
        UiEvent::PromptSubmitted { .. }
            | UiEvent::BackendSnapshot(_)
            | UiEvent::SessionLoaded { .. }
    ) {
        hydrate = true;
    }
    rhema_acp_client::reduce::apply_event_with_options(
        &mut s.backend_state,
        event,
        preserve_catalog,
    );
    let after_session = s.active_session.clone();
    if before_session != after_session {
        if after_session.is_some() {
            s.active_draft = None;
        } else if s.active_draft.is_none() {
            s.active_draft = Some(state::new_draft_key());
        }
    }
    let after_view = s.view_key();
    if before_view != after_view {
        stash_draft(s, before_view.as_deref(), &before_workspace);
        restore_draft(s, after_view.as_deref());
        persist_drafts(s);
    } else if before_session != after_session {
        persist_drafts(s);
    }
    if connection_restored {
        s.cancel_reconnect();
    }
    if environment_connecting {
        s.reconnect_due = None;
    }
    if (backend_failed || failed_target.is_some())
        && s.backend.is_none()
        && s.active_environment().is_some()
    {
        let retry = match &failed_target {
            Some(target) => target.as_deref() == s.prefs.active_environment.as_deref(),
            None => true,
        };
        if retry {
            s.schedule_reconnect();
        }
    }
    // Attach restores the remembered default only onto a backend that has
    // none. A default the snapshot or boot names was already saved by this
    // click, another window, or the remote itself; re-sending a stale
    // memory here would revert that choice on the next reconnect.
    if restore_scoped_model
        && s.default_model.is_none()
        && let Some(model) = s.saved_default_switch()
    {
        let _ = s.cmds.send(Cmd::SetDefaultModel(model));
    }
    if hydrate {
        crate::view::hydrate_previews(s);
    }
    if refresh_mcp {
        crate::settings::send_mcp(s, crate::mcp::Command::List);
    }
}
