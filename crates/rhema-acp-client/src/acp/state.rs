//! Connection state shared across handlers: the open sessions, draft and
//! turn bookkeeping, and the event feed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use agent_client_protocol::v2::schema::{SessionConfigOption, SessionInfo};
use anyhow::Result;
use rhema_core::request::ThinkingEffort;

use crate::state::wake;
use crate::state::{Row, UiEvent};

use super::connection::Cmd;
use super::parsing::{
    bare_model, effort_from_options, id_string, model_card, select_of, select_options,
};

/// The choices a rebuilt connection restores for an unsent draft: the
/// model and effort the user picked before its first prompt created a
/// session. A handshake exits in draft mode instead of replacing it
/// with a fresh empty session.
#[derive(Clone, Debug, Default)]
pub struct DraftSeed {
    /// A model explicitly picked for this draft only. A draft without
    /// one follows the default model for new sessions.
    pub draft_model: Option<String>,
    pub pending_effort: Option<ThinkingEffort>,
}

/// One open session's connection-side state. The window keeps the
/// displayed transcript; the connection keeps the protocol facts an
/// event needs to reduce into that session's view.
#[derive(Default)]
pub(super) struct SessionCore {
    /// The session's directory, the workspace new sessions reuse.
    pub(super) workspace: Option<PathBuf>,
    /// The model select's current value, `instance/model`.
    pub(super) model: Option<String>,
    /// The session's config selects; the picker reads the model one.
    pub(super) options: Vec<SessionConfigOption>,
    /// The last cost the agent reported, cumulative for the session.
    pub(super) cost: f64,
    /// Whether Running opened a turn that Idle still needs to close.
    pub(super) turn_open: bool,
    /// Whether that open turn came from a job or subagent notification.
    pub(super) turn_automatic: bool,
    /// Accepted prompts that joined this Running/Idle pair by steering.
    pub(super) turn_steered: usize,
    /// Accepted prompts not yet closed, including parked prompts.
    pub(super) accepted: usize,
    /// Whether the last published live snapshot had rows to clear.
    pub(super) live_visible: bool,
    /// The last user or agent message write, in milliseconds since the
    /// epoch. List refreshes keep a session's older date until one lands.
    pub(super) write_ms: u64,
}

impl SessionCore {
    pub(super) fn busy(&self) -> bool {
        self.turn_open || self.accepted > 0
    }
}

/// The mutable half of the connection's state, behind the shared
/// mutex: the open sessions, the selected one, and the replay buffer a
/// resume fills.
#[derive(Default)]
pub(super) struct Core {
    /// Every open session, keyed by the agent's session id.
    pub(super) sessions: std::collections::HashMap<String, SessionCore>,
    /// The session-wide commands target when they carry no id of their
    /// own. Switching sessions in the window updates this.
    pub(super) selected: Option<String>,
    /// The selected session's directory. New sessions use this after a
    /// resume, before falling back to the connection's original default.
    pub(super) current_workspace: Option<PathBuf>,
    /// Every listed session's own directory, keyed by its opaque id.
    pub(super) session_workspaces: std::collections::HashMap<String, PathBuf>,
    /// The saved timestamp last emitted per session id. Resuming a
    /// session can rewrite its file, so the list alone must not move
    /// its sidebar date.
    pub(super) session_saved_ms: std::collections::HashMap<String, u64>,
    /// Rows a `session/resume` replay accumulates, sent once the
    /// response lands (it carries the selects).
    pub(super) replay: Option<Vec<Row>>,
    /// The session those buffered notifications belong to. Updates from
    /// other sessions keep flowing to their own views during the resume.
    pub(super) replay_session: Option<String>,
    /// Protocol message id to replay row. Chunks with one id concatenate;
    /// different ids stay distinct even when their roles match.
    pub(super) replay_messages: std::collections::HashMap<String, usize>,
    /// Tool call id to its replay row, so a result finds its call without
    /// scanning the whole transcript.
    pub(super) replay_tools: std::collections::HashMap<String, usize>,
    /// User prompts accepted in the replayed journal and not yet closed.
    pub(super) replay_accepted: usize,
    /// The agent advertised session/status during initialize.
    pub(super) status_supported: bool,
    /// The agent advertised image content in session/prompt.
    pub(super) images_supported: bool,
    /// Negotiated Rhema extensions. Missing metadata leaves both false.
    pub(super) steering_supported: bool,
    pub(super) mcp_supported: bool,
    /// Negotiated JetBrains AIR extensions. Missing metadata leaves all false.
    pub(super) air: super::air::AirCapabilities,
    /// MCP requests are concurrent; only the newest response may render.
    pub(super) mcp_next_id: u64,
    pub(super) mcp_applied_id: u64,
    /// Catalog refreshes are concurrent; only the newest response may render.
    pub(super) catalog_next_id: u64,
    pub(super) catalog_applied_id: u64,
    /// A session-list refresh is queued or running. Further requests
    /// coalesce into it until the command loop starts the fetch.
    pub(super) list_pending: bool,
    /// Prompts submitted from a draft that still has no agent session.
    pub(super) draft_accepted: usize,
    /// The session created for the current draft; empty-id follow-up
    /// prompts may target it, but not a session the user switched to.
    pub(super) draft_session: Option<String>,
    /// The default model for new sessions, set from Settings → Models.
    /// Existing sessions keep their own models.
    pub(super) default_model: Option<String>,
    /// A model explicitly picked in the status bar while the window
    /// shows a draft with no session yet. Applies to that draft only.
    pub(super) draft_model: Option<String>,
    /// A thinking effort chosen while the window shows a draft, applied
    /// when the draft's first prompt creates its session.
    pub(super) pending_effort: Option<ThinkingEffort>,
    /// Bumped whenever the user selects another session or starts a draft.
    /// A first prompt that finishes session/new after that must not pull
    /// the view back to the session it created.
    pub(super) selection_epoch: u64,
}

impl Core {
    /// The model a draft's first session will use: an explicit draft
    /// pick, otherwise the default for new sessions.
    pub(super) fn draft_model_choice(&self) -> Option<&str> {
        self.draft_model
            .as_deref()
            .or(self.default_model.as_deref())
    }

    pub(super) fn replaying(&self, session: &str) -> bool {
        self.replay.is_some() && self.replay_session.as_deref() == Some(session)
    }

    pub(super) fn session_mut(&mut self, session: &str) -> &mut SessionCore {
        self.sessions.entry(session.to_owned()).or_default()
    }

    pub(super) fn any_busy(&self) -> bool {
        self.draft_accepted > 0 || self.sessions.values().any(SessionCore::busy)
    }

    /// An open session any catalog request can use while the window shows
    /// a draft with no session of its own.
    pub(super) fn catalog_session(&self) -> Option<String> {
        self.selected
            .clone()
            .filter(|id| self.sessions.contains_key(id))
            .or_else(|| self.sessions.keys().next().cloned())
    }
}

/// Candidate connections buffer their events until the worker accepts
/// them. Retiring a connection closes this gate before its shutdown.
pub(super) struct Gate {
    pub(super) active: bool,
    pub(super) pending: Vec<UiEvent>,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            active: true,
            pending: Vec::new(),
        }
    }
}

/// Everything the handlers share: the UI feed and the mutable core.
pub(super) struct Shared {
    /// Whether any session has a live turn or accepted prompt. The
    /// worker reads it to gate the actions that refuse mid-turn.
    pub(super) busy: Arc<AtomicBool>,
    /// Zero means an unscoped test connection.
    pub(super) generation: u64,
    pub(super) gate: Mutex<Gate>,
    pub(super) events: Sender<UiEvent>,
    pub(super) waker: crate::state::Waker,
    pub(super) cmds: tokio::sync::mpsc::UnboundedSender<Cmd>,
    pub(super) workspace: PathBuf,
    pub(super) core: Mutex<Core>,
}

impl Shared {
    pub(super) fn core(&self) -> std::sync::MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The selected session's directory, or the connection's default
    /// before any session has loaded. New conversations stay in the
    /// project the window is looking at.
    pub(super) fn workspace(&self) -> PathBuf {
        let core = self.core();
        core.selected
            .as_ref()
            .and_then(|id| core.sessions.get(id))
            .and_then(|session| session.workspace.clone())
            .or_else(|| core.current_workspace.clone())
            .unwrap_or_else(|| self.workspace.clone())
    }

    pub(super) fn set_workspace(&self, workspace: PathBuf) {
        self.core().current_workspace = Some(workspace);
    }

    pub(super) fn session_workspace(&self, id: &str) -> Option<PathBuf> {
        self.core().session_workspaces.get(id).cloned()
    }

    pub(super) fn remember_session_workspaces(&self, infos: &[SessionInfo]) {
        let mut core = self.core();
        for info in infos {
            core.session_workspaces
                .insert(id_string(&info.session_id), info.cwd.0.clone());
        }
    }

    pub(super) fn refresh_busy(&self) {
        let busy = self.core().any_busy();
        self.busy.store(busy, Ordering::Relaxed);
    }

    /// Queues a session-list refresh unless one is already queued or
    /// running. The command loop clears the flag when it starts the fetch,
    /// so an update that arrives during the fetch queues one more.
    pub(super) fn request_list(&self) {
        {
            let mut core = self.core();
            if core.list_pending {
                return;
            }
            core.list_pending = true;
        }
        if self.cmds.send(Cmd::List).is_err() {
            self.core().list_pending = false;
        }
    }

    pub(super) fn emit(&self, event: UiEvent) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        if !gate.active {
            gate.pending.push(event);
            return;
        }
        drop(gate);
        self.send(event);
    }

    pub(super) fn emit_session(&self, session: &str, event: UiEvent) {
        self.emit(UiEvent::SessionEvent {
            session: session.to_owned(),
            event: Box::new(event),
        });
    }

    pub(super) fn send(&self, event: UiEvent) {
        // Unbounded send: cannot block, cannot fail while the UI lives.
        let event = if self.generation == 0 {
            event
        } else {
            UiEvent::ScopedBackendEvent(self.generation, Box::new(event))
        };
        let _ = self.events.send(event);
        wake(&self.waker);
    }

    pub(super) fn activate(&self) {
        self.activate_inner(|| {});
    }

    /// Older pending events stay ahead of new emissions throughout the
    /// flush. In particular, activity cannot overtake SessionLoaded.
    pub(super) fn activate_inner(&self, before_flush: impl FnOnce()) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = true;
        let pending = std::mem::take(&mut gate.pending);
        before_flush();
        for event in pending {
            self.send(event);
        }
        drop(gate);
    }

    pub(super) fn retire(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = false;
        gate.pending.clear();
        drop(gate);
        let mut core = self.core();
        for session in core.sessions.values_mut() {
            session.accepted = 0;
            session.turn_open = false;
            session.turn_automatic = false;
            session.turn_steered = 0;
        }
        core.draft_accepted = 0;
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
    }

    pub(super) fn fail(&self, message: String) {
        let mut core = self.core();
        for session in core.sessions.values_mut() {
            session.accepted = 0;
            session.turn_open = false;
            session.turn_automatic = false;
            session.turn_steered = 0;
        }
        core.draft_accepted = 0;
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
        self.emit(UiEvent::BackendFailed(message));
    }
}

/// One prompt parked while its session's previous turn is open:
/// text, inline images, linked files, and the desktop submission id.
pub(super) type ParkedPrompt = (
    String,
    Vec<rhema_core::message::Image>,
    Vec<crate::state::PromptFile>,
    u64,
);

pub(super) type ParkedPrompts =
    std::collections::HashMap<String, std::collections::VecDeque<ParkedPrompt>>;

/// Whether the ACP agent and the session's selected model both accept
/// image blocks. Unknown model metadata stays permissive, matching the
/// UI's treatment of an unspecified capability.
pub(super) fn images_allowed_for_session(core: &Core, session: &str) -> Result<(), &'static str> {
    if !core.images_supported {
        return Err("the agent does not accept image prompts");
    }
    let Some(entry) = core.sessions.get(session) else {
        return Ok(());
    };
    if let Some(current) = entry.model.as_deref()
        && let Some(select) = select_of(&entry.options, "model")
        && let Some(option) = select_options(&select)
            .into_iter()
            .find(|option| option.value.0.as_ref() == current)
        && model_card(option).2.supports_vision == Some(false)
    {
        return Err("the selected model does not accept image prompts");
    }
    Ok(())
}

/// The selected session id, cloned out.
pub(super) fn session(shared: &Shared) -> Option<String> {
    shared.core().selected.clone()
}

/// The model select's current value, `instance/model`.
pub(super) fn model_value(options: &[SessionConfigOption]) -> Option<String> {
    let select = select_of(options, "model")?;
    Some(select.current_value.0.as_ref().to_owned())
}

/// The model as the UI's backend chip spells it: the bare id.
pub(super) fn model_bare(shared: &Shared) -> Option<String> {
    let core = shared.core();
    let id = core.selected.as_ref()?;
    core.sessions.get(id)?.model.as_deref().and_then(bare_model)
}

/// The thinking select's current level, for the UI's effort chip.
pub(super) fn effort_of(shared: &Shared) -> ThinkingEffort {
    let core = shared.core();
    let Some(entry) = core.selected.as_ref().and_then(|id| core.sessions.get(id)) else {
        return ThinkingEffort::Medium;
    };
    effort_from_options(&entry.options)
}
