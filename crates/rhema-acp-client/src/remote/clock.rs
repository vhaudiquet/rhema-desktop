//! Rebasing remote broker timestamps onto the desktop clock.

use super::*;

pub(crate) fn local_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or(0)
}

/// Positive when the broker clock is ahead of this desktop's clock.
/// A zero hello timestamp comes from an older broker and disables rebasing.
pub(crate) fn clock_offset(broker_ms: u64) -> i128 {
    if broker_ms == 0 {
        0
    } else {
        broker_ms as i128 - local_epoch_ms() as i128
    }
}

pub(crate) fn local_timestamp(broker_ms: u64, offset: i128) -> u64 {
    if broker_ms == 0 {
        return 0;
    }
    (broker_ms as i128 - offset).clamp(0, u64::MAX as i128) as u64
}

pub(crate) fn rebase_activity(activity: &mut LiveActivity, offset: i128) {
    for subagent in &mut activity.subagents {
        subagent.started_ms = local_timestamp(subagent.started_ms, offset);
    }
    for job in &mut activity.jobs {
        job.started_ms = local_timestamp(job.started_ms, offset);
    }
}

pub(crate) fn rebase_sessions(sessions: &mut [SessionRow], offset: i128) {
    for session in sessions {
        session.saved_ms = local_timestamp(session.saved_ms, offset);
    }
}

pub(crate) fn rebase_live(live: &mut crate::state::LiveTurn, offset: i128) {
    live.started_ms = local_timestamp(live.started_ms, offset);
    if let LivePhase::Retrying { deadline_ms, .. } = &mut live.phase {
        *deadline_ms = local_timestamp(*deadline_ms, offset);
    }
}

pub(crate) fn rebase_snapshot(snapshot: &mut BackendSnapshot, offset: i128) {
    if let Some(live) = snapshot.live.as_mut() {
        rebase_live(live, offset);
    }
    rebase_activity(&mut snapshot.activity, offset);
    for view in snapshot.open_sessions.values_mut() {
        if let Some(live) = view.live.as_mut() {
            rebase_live(live, offset);
        }
        rebase_activity(&mut view.activity, offset);
    }
    rebase_sessions(&mut snapshot.sessions, offset);
}

pub(crate) fn rebase_event(event: &mut UiEvent, offset: i128) {
    match event {
        UiEvent::LiveActivity(activity) => rebase_activity(activity, offset),
        UiEvent::Sessions(sessions) => rebase_sessions(sessions, offset),
        UiEvent::ScopedBackendEvent(_, event) | UiEvent::SessionEvent { event, .. } => {
            rebase_event(event, offset)
        }
        _ => {}
    }
}
