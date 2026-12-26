//! Remote turn and busy bookkeeping that mirrors the ACP reducer for broker events.

use super::*;

#[derive(Default)]
pub(crate) struct RemoteGate {
    pub(crate) active: bool,
    pub(crate) pending: Vec<crate::state::UiEvent>,
}

#[derive(Default)]
pub(crate) struct RemoteSessionState {
    pub(crate) accepted: usize,
    pub(crate) turn_open: bool,
    pub(crate) automatic: bool,
    pub(crate) steered: usize,
}

impl RemoteSessionState {
    pub(crate) fn busy(&self) -> bool {
        self.turn_open || self.accepted > 0
    }
}

#[derive(Default)]
pub(crate) struct RemoteCore {
    pub(crate) sessions: std::collections::HashMap<String, RemoteSessionState>,
    pub(crate) selected: Option<String>,
    /// Draft prompts still waiting for the broker to create their session.
    pub(crate) pending_new: usize,
}

impl RemoteCore {
    pub(crate) fn session(&mut self, id: &str) -> &mut RemoteSessionState {
        self.sessions.entry(id.to_owned()).or_default()
    }

    pub(crate) fn busy(&self) -> bool {
        self.pending_new > 0 || self.sessions.values().any(RemoteSessionState::busy)
    }
}

pub(crate) struct RemoteShared {
    pub(crate) generation: u64,
    pub(crate) gate: Mutex<RemoteGate>,
    pub(crate) core: Mutex<RemoteCore>,
    pub(crate) events: std::sync::mpsc::Sender<crate::state::UiEvent>,
    pub(crate) waker: crate::state::Waker,
    pub(crate) busy: Arc<AtomicBool>,
    pub(crate) failed: AtomicBool,
}

impl RemoteShared {
    pub(crate) fn emit(&self, event: crate::state::UiEvent) {
        if matches!(event, crate::state::UiEvent::BackendFailed(_))
            && self.failed.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        if !gate.active {
            gate.pending.push(event);
            return;
        }
        drop(gate);
        self.send(event);
    }

    pub(crate) fn send(&self, event: crate::state::UiEvent) {
        let event = if self.generation == 0 {
            event
        } else {
            crate::state::UiEvent::ScopedBackendEvent(self.generation, Box::new(event))
        };
        let _ = self.events.send(event);
        crate::state::wake(&self.waker);
    }

    pub(crate) fn activate(&self) {
        self.activate_inner(|| {});
    }

    /// Older pending events stay ahead of new emissions throughout the
    /// flush. A fresh turn cannot overtake the snapshot that preceded it.
    pub(crate) fn activate_inner(&self, before_flush: impl FnOnce()) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = true;
        let pending = std::mem::take(&mut gate.pending);
        before_flush();
        for event in pending {
            self.send(event);
        }
        drop(gate);
    }

    pub(crate) fn retire(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = false;
        gate.pending.clear();
        drop(gate);
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        core.sessions.clear();
        core.selected = None;
        core.pending_new = 0;
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
    }

    pub(crate) fn fail(&self, message: String) {
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        for session in core.sessions.values_mut() {
            session.accepted = 0;
            session.turn_open = false;
            session.automatic = false;
            session.steered = 0;
        }
        core.pending_new = 0;
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
        self.emit(crate::state::UiEvent::BackendFailed(message));
    }

    pub(crate) fn observe_snapshot(&self, snapshot: &crate::state::BackendSnapshot) {
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        core.sessions.clear();
        core.pending_new = 0;
        let selected = snapshot.active_session.clone().or_else(|| {
            snapshot
                .checkpoint
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
        });
        core.selected = selected.clone();
        let active_key = selected.unwrap_or_default();
        let active = core.session(&active_key);
        active.accepted =
            snapshot.queued.len() + usize::from(snapshot.running || snapshot.awaiting_turn);
        active.turn_open = snapshot.running;
        active.automatic = false;
        active.steered = 0;
        for (id, view) in &snapshot.open_sessions {
            let entry = core.session(id);
            entry.accepted = view.queued.len() + usize::from(view.running || view.awaiting_turn);
            entry.turn_open = view.running;
            entry.automatic = false;
            entry.steered = 0;
        }
        let busy = core.busy();
        drop(core);
        self.busy.store(busy, Ordering::Relaxed);
    }

    /// Applies one broker event to the remote busy state machine. The
    /// accepted and open-turn bookkeeping must stay in lockstep with the
    /// ACP connection's own accepted/turn counters.
    pub(crate) fn observe(&self, event: &crate::state::UiEvent) {
        use crate::state::UiEvent;
        let (key, inner) = match event {
            UiEvent::ScopedBackendEvent(_, event) => return self.observe(event),
            UiEvent::SessionEvent { session, event } => (Some(session.clone()), event.as_ref()),
            event => (None, event),
        };
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        let id = key
            .clone()
            .or_else(|| core.selected.clone())
            .unwrap_or_default();
        match inner {
            UiEvent::PromptSubmitted { .. } => {
                if id.is_empty() {
                    core.pending_new += 1;
                } else {
                    core.session(&id).accepted += 1;
                }
            }
            UiEvent::PromptsCancelled => {
                if id.is_empty() {
                    core.pending_new = 0;
                } else {
                    let entry = core.session(&id);
                    let old_chain = entry.turn_open && !entry.automatic;
                    entry.accepted = if old_chain { entry.steered + 1 } else { 0 };
                }
            }
            UiEvent::TurnStart => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.automatic = false;
                entry.steered = 0;
                entry.accepted = entry.accepted.max(1);
            }
            UiEvent::AutomaticTurnStart => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.automatic = true;
                entry.steered = 0;
            }
            UiEvent::Steered => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.steered += 1;
                if !entry.automatic {
                    entry.accepted = entry.accepted.max(1);
                }
            }
            UiEvent::ResumedTurn { automatic, .. } => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.automatic = *automatic;
                if !automatic {
                    entry.accepted = entry.accepted.max(1);
                }
            }
            UiEvent::TurnDone { .. } | UiEvent::AutomaticTurnDone { .. } => {
                let entry = core.session(&id);
                let consumed = entry.steered + usize::from(!entry.automatic);
                entry.accepted = entry.accepted.saturating_sub(consumed);
                entry.turn_open = false;
                entry.automatic = false;
                entry.steered = 0;
            }
            UiEvent::PromptFailed { .. } => {
                if id.is_empty() {
                    core.pending_new = core.pending_new.saturating_sub(1);
                } else {
                    let entry = core.session(&id);
                    entry.accepted = entry.accepted.saturating_sub(1);
                }
            }
            UiEvent::SessionLoaded { checkpoint, .. } => {
                let transferred = std::mem::take(&mut core.pending_new);
                let entry = core.session(&id);
                entry.accepted = transferred;
                entry.turn_open = false;
                entry.automatic = false;
                entry.steered = 0;
                if key.is_some() {
                    core.selected = Some(id.clone());
                } else if let Some(path) = checkpoint {
                    core.selected = Some(path.to_string_lossy().into_owned());
                }
            }
            UiEvent::SessionLoadedBackground { .. } => {
                // A background first-prompt session is still the draft's
                // session: transfer its pending accounting without pulling
                // the window's selected session over.
                let transferred = std::mem::take(&mut core.pending_new);
                let entry = core.session(&id);
                entry.accepted = transferred;
                entry.turn_open = false;
                entry.automatic = false;
                entry.steered = 0;
            }
            UiEvent::SessionDraft { .. } => {
                core.selected = None;
            }
            UiEvent::BackendFailed(_) => {
                core.pending_new = 0;
                for entry in core.sessions.values_mut() {
                    entry.accepted = 0;
                    entry.turn_open = false;
                    entry.automatic = false;
                    entry.steered = 0;
                }
            }
            _ => {}
        }
        let busy = core.busy();
        drop(core);
        self.busy.store(busy, Ordering::Relaxed);
    }
}
