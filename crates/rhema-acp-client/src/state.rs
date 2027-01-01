//! Backend-owned conversation state and the desktop broker wire types.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use rhema_core::output::Usage;
use rhema_core::request::ThinkingEffort;
use rhema_provider::ModelCard;

use crate::config::Cfg;

/// One displayed transcript row. The worker streams events; the poll
/// folds them in here. History rows come from a resumed session.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Row {
    /// A prompt the user sent, with any images and linked files the turn
    /// carries.
    User {
        text: String,
        images: Vec<SentImage>,
        /// Non-image files the prompt links or embeds. Older peers omit
        /// them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<SentFile>,
    },
    /// The model's markdown.
    Assistant { text: String, streaming: bool },
    /// A tool call: the command or arguments, its output, its state.
    Tool(ToolRow),
    /// A dim notice: resumed history, compaction, retries.
    Meta(String),
    /// A live background job or subagent card from the agent.
    Automatic(String),
    /// A turn failed.
    TurnError(String),
}

/// A prompt accepted behind the foreground turn. Its bubble renders
/// below the live answer until the agent starts this prompt, then moves
/// into the permanent transcript rows.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct QueuedPrompt {
    pub prompt: String,
    pub sent: Vec<SentImage>,
    /// Non-image files the prompt links or embeds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SentFile>,
    /// The desktop submission this queued bubble belongs to. Older peers
    /// omit it; matching then falls back to the prompt text.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub id: u64,
}

/// One tool call's display row.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolRow {
    /// The model's correlation id.
    pub id: String,
    /// The tool's name (`bash`, `skills`, `zoom`).
    pub name: String,
    /// The agent's human-readable description. Older brokers omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The raw JSON arguments as they streamed in.
    pub args: String,
    /// The tool's human-facing output (tail kept, head dropped).
    pub output: String,
    /// The process exit code, when the tool carries one.
    pub exit: Option<i32>,
    /// Whether the call failed.
    pub error: bool,
    /// Still running.
    pub running: bool,
}

impl ToolRow {
    /// The agent's specific human-readable title, when it supplied one.
    pub fn display_title(&self) -> Option<&str> {
        self.title
            .as_deref()
            .filter(|title| !title.trim().is_empty() && *title != "tool")
    }

    /// The display form of the arguments: `bash` reads as its command,
    /// everything else as pretty JSON.
    pub fn pretty_args(&self) -> String {
        if self.name == "bash"
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&self.args)
            && let Some(cmd) = v.get("command").and_then(|c| c.as_str())
        {
            return cmd.to_owned();
        }
        serde_json::from_str::<serde_json::Value>(&self.args)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| self.args.clone())
    }

    /// The call's one-line label: the command for `bash`, then the
    /// agent's title, then the tool name.
    pub fn label(&self) -> String {
        let command = (self.name == "bash")
            .then(|| self.pretty_args())
            .filter(|command| !command.trim().is_empty());
        if let Some(command) = command {
            let first = command.lines().next().unwrap_or("").trim();
            if command.lines().count() > 1 {
                format!("{first} …")
            } else {
                first.to_owned()
            }
        } else if let Some(title) = self.display_title() {
            title.to_owned()
        } else {
            self.name.clone()
        }
    }
}

/// The turn in flight: the streaming text and thinking buffers, the
/// spinner's phase, the retry wait.
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct LiveTurn {
    /// Assistant text streamed this step, not yet folded into a row.
    pub text: String,
    /// The reasoning trace as it streamed; the tail renders.
    pub thinking_raw: String,
    /// The reasoning trace's tail, one line kept.
    pub thinking_tail: String,
    /// When the turn started (epoch ms), for the elapsed read.
    pub started_ms: u64,
    /// Which phase the spinner announces.
    pub phase: LivePhase,
}

/// The spinner's phase line.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LivePhase {
    #[default]
    Thinking,
    Running,
    Retrying {
        error: String,
        attempt: u32,
        total: u32,
        deadline_ms: u64,
    },
}

/// The live background work pinned between the transcript and composer.
/// Ages use the desktop's clock; each status snapshot re-bases them.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LiveActivity {
    /// Delegated turns, in registry order.
    pub subagents: Vec<LiveSubagent>,
    /// Background shell commands, in registry order.
    pub jobs: Vec<LiveJob>,
}

impl LiveActivity {
    /// Whether there is no live work to pin.
    pub fn is_empty(&self) -> bool {
        self.subagents.is_empty() && self.jobs.is_empty()
    }
}

/// One running background shell.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LiveJob {
    pub id: String,
    /// Distinguishes a restarted shell that reused its display id.
    pub run_key: Option<String>,
    pub command: String,
    pub status: String,
    /// The local epoch millisecond the age reads from.
    pub started_ms: u64,
}

/// One queued or running delegated turn.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LiveSubagent {
    pub id: String,
    pub name: String,
    pub phase: String,
    /// The local epoch millisecond the age reads from.
    pub started_ms: u64,
    /// The current model call's prompt plus reply tokens.
    pub context_tokens: Option<u64>,
    /// The current model's context window, when the catalog knows it.
    pub context_window: Option<u64>,
    /// The cumulative spend, when reported or priced by the catalog.
    pub cost_usd: Option<f64>,
}

/// One provider instance row in the settings' Providers page.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InstanceRow {
    pub name: String,
    pub kind: String,
    pub has_key: bool,
}

/// One profile row in the settings' Profiles page.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProfileRow {
    pub name: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub usable: bool,
}

/// What a provider instance reports left on its plan or balance, shaped
/// by the adapter for a status line. Instances whose kind has no
/// allowance endpoint report nothing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderAllowance {
    /// What the account may still spend, unit included: `"$4.12"`,
    /// `"238/300"`.
    pub amount: String,
    /// The unit, one word (`"premium"` for metered requests). Empty when
    /// the amount speaks for itself.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
}

/// A saved session row in the sidebar.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionRow {
    pub path: PathBuf,
    pub title: String,
    pub saved_ms: u64,
    pub active: bool,
    /// The session's own working directory. ACP sessions from every
    /// workspace share one sidebar, so the row needs this to resume and
    /// to tell same-named projects apart. Older brokers omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
}

/// One image a sent prompt carries as inline provider data.
/// Decoded previews live in the desktop window, not in this wire type.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SentImage {
    pub b64: String,
}

impl SentImage {
    pub fn pending(b64: String) -> Self {
        Self { b64 }
    }

    /// The preview for one message image. A stored image is read from its
    /// store and encoded here; an unreadable image is an error, not a
    /// blank tile.
    pub fn from_image(image: &rhema_core::message::Image) -> Result<Self, String> {
        image_base64(image).map(Self::pending)
    }

    /// The bytes the provider gets.
    pub fn bytes(&self) -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(&self.b64)
            .unwrap_or_default()
    }
}

/// One non-image file a sent prompt carries, for the transcript chip.
/// Files display by name, type, and size; no bytes ride back.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SentFile {
    pub name: String,
    pub mime: String,
    pub size: u64,
}

/// The inline base64 for one message image, reading a stored image from
/// its store. Missing bytes are an error instead of an empty image.
pub fn image_base64(image: &rhema_core::message::Image) -> Result<String, String> {
    image
        .base64()
        .map(|data| data.to_string())
        .map_err(|err| format!("the image attachment is unavailable: {err}"))
}

/// One non-image file a prompt carries. Small files embed their base64
/// bytes as an ACP `resource` blob; large local files only reference the
/// path as a `resource_link`, and the agent reads the file itself.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PromptFile {
    pub name: String,
    /// Absolute path on the machine that attached the file.
    pub path: String,
    pub mime: String,
    pub size: u64,
    /// Base64-encoded bytes, present when the file embeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b64: Option<String>,
}

/// Pending previews for a prompt's images.
pub fn sent_images(images: &[rhema_core::message::Image]) -> Result<Vec<SentImage>, String> {
    images.iter().map(SentImage::from_image).collect()
}

/// One model in the picker's catalog.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModelRow {
    pub card: ModelCard,
    /// The provider instance that serves this model: the qualified
    /// picker id is `instance/model-id`.
    pub instance: String,
    pub selected: bool,
}

impl ModelRow {
    /// The value sent back to the agent when this row is picked. Baseline
    /// ACP agents may advertise bare model ids, which stay bare.
    pub fn qualified(&self) -> String {
        if self.instance.is_empty() {
            self.card.id.clone()
        } else {
            format!("{}/{}", self.instance, self.card.id)
        }
    }
}

/// The catalog fetch's state.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum CatalogState {
    Idle,
    Fetching,
    Ready(Vec<ModelRow>),
    Failed(String),
}

/// A toast notice: a worker-side failure worth showing.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub struct Notice {
    pub text: String,
    pub kind: NoticeKind,
}

/// How long the worker's command wait idles before it drains the
/// wiring's finish feed, so a background job's notice lands even with
/// no command moving.
pub const IDLE_TICK: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NoticeKind {
    Error,
    Info,
}

#[derive(Debug, Clone, Default)]
pub struct McpUi {
    pub snapshot: Option<crate::mcp::Snapshot>,
    /// None until the ACP handshake reports the vendor method.
    pub supported: Option<bool>,
    pub loading: bool,
    pub error: Option<String>,
    pub remove: Option<String>,
}

/// How a session's turn ended while the window was showing another
/// session. The sidebar shows it until the session is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Done,
    Failed,
    Interrupted,
}

/// One slash command the live agent advertises for a session, in the
/// shape ACP's `available_commands` carries: a name without the slash,
/// a description, and the free-text hint an argument takes. The desktop
/// lists these beside its own commands and sends the text as the prompt;
/// the agent routes it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentCommand {
    /// The name as the agent routes it, without the slash (`model`).
    pub name: String,
    /// What the command does, shown beside the name.
    pub description: String,
    /// The free-text input hint ("instance/model"), when the command
    /// takes an argument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
}

/// One open session's view. The active session's view is stored on
/// [`BackendState::active`]; other open sessions stay in
/// [`BackendState::open_sessions`] and keep reducing their events while
/// the window shows another session.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionView {
    #[serde(default)]
    pub workspace: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A finished hidden turn's outcome, cleared when the session is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TurnOutcome>,
    pub rows: Vec<Row>,
    pub live: Option<LiveTurn>,
    #[serde(default)]
    pub activity: LiveActivity,
    pub running: bool,
    pub awaiting_turn: bool,
    /// The submission id the awaited first bubble belongs to.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub awaiting_prompt_id: u64,
    pub queued: Vec<QueuedPrompt>,
    /// The desktop's local cancel flag. Not part of broker snapshots.
    #[serde(skip)]
    pub cancel: Option<Arc<AtomicBool>>,
    /// The displayed last-write time, in milliseconds since the epoch.
    /// Opening or switching to the session does not move it; a sent
    /// prompt or a finished turn does.
    #[serde(default)]
    pub saved_ms: u64,
    /// The last user or agent message write observed by this window.
    /// Zero until one lands; listing keeps the earlier date while zero.
    #[serde(default)]
    pub write_ms: u64,
    pub thinking: ThinkingEffort,
    pub cost: f64,
    pub last_usage: Option<Usage>,
    pub context_window: Option<u64>,
    pub checkpoint: Option<PathBuf>,
    /// The session's backend facts, restored when the viewer switches to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<BackendInfo>,
    /// The slash commands the agent advertises for this session. Older
    /// brokers and baseline ACP agents leave it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<AgentCommand>,
}

impl Default for SessionView {
    fn default() -> Self {
        Self {
            workspace: PathBuf::new(),
            title: None,
            outcome: None,
            rows: Vec::new(),
            live: None,
            activity: LiveActivity::default(),
            running: false,
            awaiting_turn: false,
            awaiting_prompt_id: 0,
            queued: Vec::new(),
            cancel: None,
            saved_ms: 0,
            write_ms: 0,
            thinking: ThinkingEffort::Default,
            cost: 0.0,
            last_usage: None,
            context_window: None,
            checkpoint: None,
            backend: None,
            commands: Vec::new(),
        }
    }
}

impl SessionView {
    /// Whether the foreground turn or an accepted prompt still owns the
    /// composer. Queued prompts count even between two Running updates.
    pub fn turn_pending(&self) -> bool {
        self.running || self.awaiting_turn || !self.queued.is_empty()
    }
}

/// State owned by the agent worker or headless broker. Desktop chrome,
/// drafts, settings, and decoded image previews stay in each window.
/// Session-scoped fields live on [`SessionView`], reached through `Deref`.
pub struct BackendState {
    pub cfg: Cfg,
    /// The home that shortens the displayed workspace. A remote attachment
    /// supplies its own home without replacing the window's local config.
    pub workspace_home: Option<PathBuf>,
    pub backend: Option<BackendInfo>,
    pub backend_generation: u64,
    /// The default model new conversations use in the active environment.
    pub default_model: Option<String>,
    pub catalog: CatalogState,
    pub mcp: McpUi,
    pub notices: Vec<Notice>,
    /// The session the window is showing.
    pub active: SessionView,
    /// The active session's key, when the backend is session-multiplexed.
    pub active_session: Option<String>,
    /// Other open sessions, keyed like `SessionRow::path`, with their
    /// live views. Hidden turns keep streaming here.
    pub open_sessions: BTreeMap<String, SessionView>,
    /// True once a scoped session event arrived from a multiplexed backend.
    pub multi_session: bool,
    pub sessions: Vec<SessionRow>,
    pub loading_session: bool,
    /// Provider rows from the attached remote broker. None means the local
    /// config should be read, or an older broker did not supply these rows.
    pub provider_rows: Option<Vec<InstanceRow>>,
    /// Profile rows for the active environment. None means an older broker
    /// did not supply them.
    pub profiles: Option<Vec<ProfileRow>>,
    /// Capabilities settings from the attached remote broker. None means
    /// the local config should be read, or an older broker did not supply
    /// them.
    pub capabilities: Option<crate::capabilities::Snapshot>,
    /// The active environment's profile name when it came from a snapshot.
    /// None reads the local config's profile.
    pub profile_name: Option<String>,
    /// Per-instance remaining allowance, keyed by instance name. The
    /// worker fetches it for the active environment; an instance absent
    /// here either has no allowance endpoint or has not reported yet.
    pub provider_allowances: BTreeMap<String, ProviderAllowance>,
    pub prefs: crate::config::Prefs,
    /// The preferences this window last merged/sent, the base for a
    /// field-level delta into the shared prefs file.
    pub prefs_base: crate::config::Prefs,
    pub environment_connecting: bool,
    /// The environment a connecting window switched to. A second click on
    /// the same target is a duplicate, not a supersede.
    pub environment_connecting_target: Option<String>,
    /// The saved session a window is waiting to resume. A first-prompt
    /// SessionLoaded for another session must not activate over it.
    pub loading_session_target: Option<String>,
}

impl std::ops::Deref for BackendState {
    type Target = SessionView;

    fn deref(&self) -> &Self::Target {
        &self.active
    }
}

impl std::ops::DerefMut for BackendState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.active
    }
}

impl BackendState {
    pub fn new(cfg: Cfg, prefs: crate::config::Prefs) -> Self {
        let thinking = cfg.profile().thinking_effort();
        let default_model = cfg.default_model();
        let workspace_home = Some(cfg.home.home.clone());
        let active = SessionView {
            workspace: cfg.workspace.clone(),
            thinking,
            ..SessionView::default()
        };
        let capabilities = Some(crate::capabilities::Snapshot::from_cfg(&cfg));
        let prefs_base = prefs.clone();
        Self {
            cfg,
            workspace_home,
            backend: None,
            backend_generation: 0,
            default_model,
            catalog: CatalogState::Idle,
            mcp: McpUi::default(),
            notices: Vec::new(),
            active,
            active_session: None,
            open_sessions: BTreeMap::new(),
            multi_session: false,
            sessions: Vec::new(),
            loading_session: false,
            provider_rows: None,
            profiles: None,
            capabilities,
            profile_name: None,
            provider_allowances: BTreeMap::new(),
            prefs,
            prefs_base,
            environment_connecting: false,
            environment_connecting_target: None,
            loading_session_target: None,
        }
    }

    /// Whether a session key is currently open (shown or hidden).
    pub fn is_session_open(&self, id: &str) -> bool {
        self.active_session.as_deref() == Some(id) || self.open_sessions.contains_key(id)
    }

    /// Whether an open session has a turn or queued prompt in flight.
    pub fn session_busy(&self, id: &str) -> bool {
        if self.active_session.as_deref() == Some(id) {
            return self.active.turn_pending();
        }
        self.open_sessions
            .get(id)
            .is_some_and(SessionView::turn_pending)
    }

    /// The finished turn outcome a hidden session still has to show.
    pub fn session_outcome(&self, id: &str) -> Option<TurnOutcome> {
        if self.active_session.as_deref() == Some(id) {
            return self.active.outcome;
        }
        self.open_sessions.get(id).and_then(|view| view.outcome)
    }

    /// Switches the shown session to another already-open one, keeping
    /// the current session's view for later. Returns false when `id` is
    /// not open or the backend is single-session.
    pub fn switch_session(&mut self, id: &str) -> bool {
        if !self.multi_session {
            return false;
        }
        if self.active_session.as_deref() == Some(id) {
            return true;
        }
        let Some(mut target) = self.open_sessions.remove(id) else {
            return false;
        };
        if let Some(old_id) = self.active_session.take() {
            let mut old = std::mem::take(&mut self.active);
            if old.workspace.as_os_str().is_empty() {
                old.workspace = self.cfg.workspace.clone();
            }
            self.open_sessions.insert(old_id, old);
        } else {
            self.active = SessionView::default();
        }
        self.active_session = Some(id.to_owned());
        if target.workspace.as_os_str().is_empty() {
            target.workspace = self.cfg.workspace.clone();
        }
        self.cfg.workspace = target.workspace.clone();
        self.backend = target.backend.clone();
        target.outcome = None;
        self.active = target;
        self.mcp.snapshot = None;
        self.mcp.loading = false;
        self.mcp.error = None;
        self.mcp.remove = None;
        self.loading_session = false;
        self.sync_catalog_selection();
        self.sync_session_rows();
        true
    }

    /// Updates `SessionRow::active` and open-session titles from the saved
    /// list. Single-session backends keep the rows as the server sent them.
    pub fn sync_session_rows(&mut self) {
        if !self.multi_session {
            return;
        }
        let active = self.active_session.clone();
        for row in &mut self.sessions {
            let key = row.path.to_string_lossy().into_owned();
            if active.as_deref() == Some(key.as_str()) {
                row.active = true;
                self.active.title = Some(row.title.clone());
            } else {
                row.active = false;
                if let Some(view) = self.open_sessions.get_mut(&key) {
                    view.title = Some(row.title.clone());
                }
            }
        }
    }

    /// Points the catalog's selected row at the active session's model.
    pub fn sync_catalog_selection(&mut self) {
        let Some(qualified) = self.model_qualified() else {
            return;
        };
        if let CatalogState::Ready(rows) = &mut self.catalog {
            for row in rows {
                row.selected = row.qualified() == qualified;
            }
        }
    }

    /// The sidebar's session rows: the saved list plus any unsaved open
    /// session that has already received a prompt. A fresh conversation
    /// stays hidden until its first prompt gives it content.
    pub fn sidebar_sessions(&self) -> Vec<SessionRow> {
        let mut rows = self.sessions.clone();
        if !self.multi_session {
            return rows;
        }
        for row in &mut rows {
            let key = row.path.to_string_lossy().into_owned();
            let view = if self.active_session.as_deref() == Some(key.as_str()) {
                Some(&self.active)
            } else {
                self.open_sessions.get(&key)
            };
            if let Some(view) = view
                && view.write_ms > 0
            {
                row.saved_ms = row.saved_ms.max(view.write_ms);
            }
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_millis() as u64)
            .unwrap_or(0);
        let has_row = |rows: &[SessionRow], key: &str| {
            rows.iter().any(|row| row.path.to_string_lossy() == key)
        };
        // A fresh conversation has no transcript yet. Hide it from the
        // sidebar until the first prompt gives it content and a title.
        let has_content = |view: &SessionView| {
            view.write_ms > 0 || view.rows.iter().any(|row| matches!(row, Row::User { .. }))
        };
        let mut extra = Vec::new();
        let synthetic = |key: &str, view: &SessionView, fallback_ms: u64| SessionRow {
            saved_ms: if view.saved_ms > 0 {
                view.saved_ms
            } else {
                fallback_ms
            },
            path: PathBuf::from(key),
            title: view
                .title
                .clone()
                .or_else(|| {
                    view.rows.iter().find_map(|row| match row {
                        Row::User { text, .. } if !text.trim().is_empty() => {
                            Some(text.lines().next().unwrap_or("").trim().to_owned())
                        }
                        _ => None,
                    })
                })
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| "Untitled".to_owned()),
            active: self.active_session.as_deref() == Some(key),
            workspace: (!view.workspace.as_os_str().is_empty()).then(|| view.workspace.clone()),
        };
        if let Some(key) = self.active_session.as_deref()
            && !has_row(&rows, key)
            && has_content(&self.active)
        {
            extra.push(synthetic(key, &self.active, now));
        }
        for (key, view) in self.open_sessions.iter().rev() {
            if !has_row(&rows, key.as_str()) && has_content(view) {
                extra.push(synthetic(key.as_str(), view, now));
            }
        }
        extra.append(&mut rows);
        extra
    }
}

impl BackendSnapshot {
    pub fn from_state(state: &BackendState) -> Self {
        Self {
            workspace: state.cfg.workspace.clone(),
            backend: state.backend.clone(),
            default_model: state.default_model.clone(),
            catalog: state.catalog.clone(),
            mcp_snapshot: state.mcp.snapshot.clone(),
            mcp_supported: state.mcp.supported,
            mcp_error: state.mcp.error.clone(),
            notices: state.notices.clone(),
            rows: state.rows.clone(),
            live: state.live.clone(),
            activity: state.activity.clone(),
            running: state.running,
            awaiting_turn: state.awaiting_turn,
            awaiting_prompt_id: state.awaiting_prompt_id,
            queued: state.queued.clone(),
            active_saved_ms: state.saved_ms,
            active_write_ms: state.write_ms,
            thinking: state.thinking,
            cost: state.cost,
            last_usage: state.last_usage,
            context_window: state.context_window,
            checkpoint: state.checkpoint.clone(),
            sessions: state.sessions.clone(),
            providers: Some(state.cfg.instance_rows()),
            profiles: Some(state.cfg.profile_rows()),
            capabilities: Some(crate::capabilities::Snapshot::from_cfg(&state.cfg)),
            profile_name: Some(state.cfg.profile_name.clone()),
            provider_allowances: state.provider_allowances.clone(),
            restore_model: true,
            commands: state.commands.clone(),
            active_session: state.active_session.clone(),
            open_sessions: state.open_sessions.clone(),
        }
    }
}

/// The backend's UI-facing facts, resolved at boot and on provider changes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub struct BackendInfo {
    /// The provider kind (`anthropic`, `openai`, …).
    pub kind: String,
    /// The instance name, when the profile picked one.
    pub instance: Option<String>,
    /// The profile's stored model, if any.
    pub model: Option<String>,
    /// Whether the model accepts image blocks.
    pub vision: Option<bool>,
    /// The named thinking levels the active model offers, quietest first.
    /// Empty means unknown; older brokers omit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<ThinkingEffort>,
}

impl BackendInfo {
    /// The model as the footer and picker spell it. An empty instance is
    /// treated as absent so baseline ACP values never gain a leading slash.
    pub fn qualified_model(&self) -> Option<String> {
        let model = self.model.as_deref().filter(|model| !model.is_empty())?;
        match self
            .instance
            .as_deref()
            .filter(|instance| !instance.is_empty())
        {
            Some(instance) => Some(format!("{instance}/{model}")),
            None => Some(model.to_owned()),
        }
    }
}

/// The complete backend-owned state a newly attached window needs.
/// Chrome, drafts, settings, and appearance stay local to each window.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BackendSnapshot {
    pub workspace: PathBuf,
    pub backend: Option<BackendInfo>,
    /// The default model new sessions use. Older brokers omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    pub catalog: CatalogState,
    pub mcp_snapshot: Option<crate::mcp::Snapshot>,
    pub mcp_supported: Option<bool>,
    pub mcp_error: Option<String>,
    pub notices: Vec<Notice>,
    pub rows: Vec<Row>,
    pub live: Option<LiveTurn>,
    pub activity: LiveActivity,
    pub running: bool,
    pub awaiting_turn: bool,
    /// The submission id the awaited first bubble belongs to.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub awaiting_prompt_id: u64,
    pub queued: Vec<QueuedPrompt>,
    /// The active view's advertised slash commands. Older brokers omit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<AgentCommand>,
    /// The active view's displayed last-write time. Older brokers omit it.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub active_saved_ms: u64,
    /// The active view's message write time. Older brokers omit it.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub active_write_ms: u64,
    pub thinking: ThinkingEffort,
    pub cost: f64,
    pub last_usage: Option<Usage>,
    pub context_window: Option<u64>,
    pub checkpoint: Option<PathBuf>,
    pub sessions: Vec<SessionRow>,
    /// The environment's own provider instances. Older brokers omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<Vec<InstanceRow>>,
    /// The environment's profiles. Older brokers omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiles: Option<Vec<ProfileRow>>,
    /// Capabilities settings for the active environment. Older brokers
    /// omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<crate::capabilities::Snapshot>,
    /// The profile the environment runs under. Older brokers omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_name: Option<String>,
    /// Per-instance remaining allowance from the environment's broker.
    /// Older brokers omit this.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_allowances: BTreeMap<String, ProviderAllowance>,
    /// Whether the window should apply its saved default model after this
    /// snapshot. Provider-only refreshes set this to false; old brokers
    /// default to true.
    #[serde(default = "default_restore_model")]
    pub restore_model: bool,
    /// The session the snapshot's flat fields describe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session: Option<String>,
    /// Other open sessions carried for switching without a round trip.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub open_sessions: BTreeMap<String, SessionView>,
}

fn default_restore_model() -> bool {
    true
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Allocates a process-wide submission id. The random per-process seed
/// keeps ids from two attached windows (or two brokers) from colliding.
pub fn next_prompt_id() -> u64 {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static SEED: OnceLock<u64> = OnceLock::new();
    let seed = *SEED.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        hasher.finish()
    });
    let tick = NEXT.fetch_add(1, Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or(0);
    let id = seed
        .rotate_left((tick & 63) as u32)
        .wrapping_add(now.wrapping_shl(20))
        .wrapping_add(tick)
        ^ 1;
    if id == 0 { 1 } else { id }
}

impl BackendState {
    /// The active environment's profile name. A remote snapshot supplies
    /// its own; the local machine reads the config.
    pub fn active_profile_name(&self) -> &str {
        self.profile_name
            .as_deref()
            .unwrap_or(&self.cfg.profile_name)
    }

    /// The model as the picker spells it: `instance/model-id`, the
    /// instance the backend serves over the model id.
    pub fn model_qualified(&self) -> Option<String> {
        self.backend.as_ref().and_then(BackendInfo::qualified_model)
    }

    /// The desktop's saved default for this environment when the attached
    /// backend has not adopted it yet. Attach restores the default for new
    /// sessions without touching the conversation that is already open.
    pub fn saved_default_switch(&self) -> Option<String> {
        let saved = crate::config::scoped_model(&self.prefs)?;
        (self.default_model.as_deref() != Some(saved)).then(|| saved.to_owned())
    }

    /// Whether the foreground turn or an accepted prompt still owns the
    /// composer. Queued prompts count even between two Running updates.
    pub fn turn_pending(&self) -> bool {
        self.active.turn_pending()
    }

    /// Whether the agent and model take image blocks. Unknown model
    /// support counts as yes when the agent advertises image prompts.
    pub fn vision_enabled(&self) -> bool {
        self.backend.as_ref().and_then(|b| b.vision).unwrap_or(true)
    }
    /// The selected remote environment, if the window is not local.
    pub fn active_environment(&self) -> Option<&crate::remote::RemoteEnvironment> {
        let active = self.prefs.active_environment.as_deref()?;
        self.prefs
            .environments
            .iter()
            .find(|env| env.name == active)
    }
}

/// Serde representation for prompt images. Rhema images can refer to a
/// local blob store, which does not exist on the other side of a broker
/// connection, so the wire form always carries the bytes inline.
mod image_vec {
    use rhema_core::message::{Image, ImageMediaType};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct WireImage {
        media_type: ImageMediaType,
        data: String,
    }

    pub fn serialize<S>(images: &[Image], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let images = images
            .iter()
            .map(|image| {
                Ok(WireImage {
                    media_type: image.media_type,
                    data: image
                        .base64()
                        .map_err(serde::ser::Error::custom)?
                        .to_string(),
                })
            })
            .collect::<Result<Vec<_>, S::Error>>()?;
        images.serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<Image>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Vec::<WireImage>::deserialize(deserializer)?
            .into_iter()
            .map(|image| Image::new(image.media_type, image.data))
            .collect())
    }
}

/// A command into the worker thread.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Cmd {
    /// Send a prompt with any images it carries (queued while a turn
    /// runs).
    Submit {
        prompt: String,
        #[serde(with = "image_vec")]
        images: Vec<rhema_core::message::Image>,
        /// Non-image files the prompt links or embeds. Older peers omit
        /// them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<PromptFile>,
        /// The session the prompt targets. Older windows and brokers omit
        /// it, and the connection falls back to its selected session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// Desktop-generated submission id, echoed on PromptSubmitted and
        /// PromptFailed so identical prompts stay distinguishable.
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        prompt_id: u64,
        /// The published desktop generation. This fence never crosses the
        /// broker wire; remote brokers deserialize it as None.
        #[serde(skip)]
        generation: Option<u64>,
    },
    /// Cancel the running turn.
    Cancel,
    /// Load a saved session and run on it.
    Resume(PathBuf),
    /// Start a fresh conversation.
    NewSession,
    /// Start a fresh conversation in another workspace.
    NewSessionIn(PathBuf),
    /// Make a session the target of the session-wide commands that carry
    /// no id of their own (Cancel, SetModel, FetchCatalog, Mcp, NewSession).
    SelectSession(Option<String>),
    /// Switch the current conversation's model (no restart, next turn).
    /// Never changes the default for new conversations.
    SetModel(String),
    /// Set the default model for new conversations in the active
    /// environment. Existing conversations keep their own models.
    SetDefaultModel(String),
    /// Switch the thinking effort (no restart, next turn).
    SetEffort(ThinkingEffort),
    /// Add a provider to the active environment's own rhema profile.
    AddProvider {
        name: String,
        kind: String,
        key: String,
        base_url: String,
    },
    /// Remove a provider from the active environment's own rhema profile.
    RemoveProvider(String),
    /// Create an empty profile in the active environment's config.
    AddProfile(String),
    /// Switch the active environment to a stored profile.
    SelectProfile(String),
    /// The catalog fetch.
    FetchCatalog,
    /// Read or change the live session's MCP settings.
    Mcp(crate::mcp::Command),
    /// Change one capability setting: sandbox, skills, subagents,
    /// web search, or decision models.
    Capabilities(crate::capabilities::Command),
    /// Read a local markdown image source from the active environment.
    /// Remote brokers read their own filesystem; local workers answer
    /// directly. The request id is echoed in `UiEvent::ImageData`.
    ReadImage {
        request: u64,
        workspace: PathBuf,
        src: String,
    },
    /// An instance was added/removed/activated: rebuild the backend.
    RebuildBackend,
    /// Attach to a saved environment by name, or None for this machine.
    SelectEnvironment(Option<String>),
    /// Replace the saved environment list after an add or remove.
    EnvironmentsChanged(Vec<crate::remote::RemoteEnvironment>),
    /// Edit one saved record by its original name. This command stays on the
    /// desktop's local worker channel and is never sent to a remote broker.
    EditEnvironment {
        original_name: String,
        environment: crate::remote::RemoteEnvironment,
    },
    /// Clear a saved remote session and attach to a fresh one when selected.
    ResetEnvironmentSession(String),
    /// UI-owned appearance, font, and scoped model fields. The worker merges
    /// these into its newer environment metadata and remains the only prefs
    /// writer.
    PrefsChanged(Box<crate::config::Prefs>),
}

/// An event from the worker thread.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
pub enum UiEvent {
    /// A broker accepted a window's prompt. The originating window already
    /// drew this bubble; the broker and other attached windows apply it here.
    PromptSubmitted {
        prompt: String,
        sent: Vec<SentImage>,
        /// Non-image files the prompt links or embeds. Older peers omit
        /// them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<SentFile>,
        defer: bool,
        /// The desktop submission id, when the sender generated one.
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        id: u64,
    },
    /// A broker accepted Cancel. The originating window already cleared its
    /// parked prompts; the broker and other attached windows do it here.
    PromptsCancelled,
    /// A user prompt's turn began. Repeated Running snapshots are idempotent.
    TurnStart,
    /// An accepted prompt interrupted the current generation. Fold the old
    /// answer before this prompt's bubble; the same Running/Idle pair stays open.
    Steered,
    /// A job or subagent notification started a turn without a user bubble.
    AutomaticTurnStart,
    /// A resume found a live turn. Its replayed partial answer continues in
    /// the new live row after SessionLoaded has cleared the old transcript.
    ResumedTurn {
        automatic: bool,
        text: Option<String>,
    },
    /// The session's thinking effort changed.
    ThinkingChanged(ThinkingEffort),
    /// The agent refused one accepted prompt, not the foreground turn.
    PromptFailed {
        prompt: String,
        error: String,
        /// The refused submission id, when known.
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        id: u64,
    },
    StepStart {
        iteration: u32,
    },
    ThinkingDelta(String),
    TextDelta(String),
    ToolCallStart {
        id: String,
        name: String,
        /// Old brokers omit this and ignore it when decoding new events.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// A call's name or title arrived after the call did.
    ToolCallName {
        id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    ToolCallArgsDelta {
        id: String,
        delta: String,
        /// True when `delta` is the complete raw input replacement.
        #[serde(default)]
        replace: bool,
    },
    ToolOutputDelta {
        id: String,
        chunk: String,
        /// True when `chunk` replaces the row's current output.
        #[serde(default)]
        replace: bool,
    },
    ToolStatusNote {
        id: String,
        note: String,
    },
    /// A raw output patch changed the exit code without closing the call.
    ToolExit {
        id: String,
        code: Option<i32>,
    },
    ToolResult {
        id: String,
        content: String,
        /// False when the completion omitted `content` and the streamed
        /// output should stay intact. Older brokers default to true.
        #[serde(default = "default_restore_model")]
        content_present: bool,
        is_error: bool,
        code: Option<i32>,
        /// False when the completion omitted `raw_output` and the current
        /// exit code should stay intact. Older brokers default to true.
        #[serde(default = "default_restore_model")]
        exit_present: bool,
    },
    Usage(Usage),
    RetryWait {
        error: String,
        delay_ms: u64,
        attempt: u32,
        total: u32,
    },
    StepEnd {
        usage: Usage,
    },
    /// An automatic turn finished; any user prompt remains queued.
    AutomaticTurnDone {
        ok: bool,
        error: Option<String>,
        cost: f64,
    },
    /// The turn finished: the full reply, the session's cost so far.
    TurnDone {
        ok: bool,
        error: Option<String>,
        cost: f64,
    },
    /// The full config resolved in the worker (secret store included)
    /// after the window opened on the light one. Boxed: the enum's
    /// small variants dominate every frame's move.
    #[serde(skip)]
    Booted(Box<Cfg>),
    /// The catalog arrived.
    Catalog(Vec<ModelRow>),
    /// The session's model changed (settings or picker).
    ModelChanged(String),
    /// The catalog fetch failed.
    CatalogFailed(String),
    /// Per-instance remaining allowance for the active environment.
    ProviderAllowances(BTreeMap<String, ProviderAllowance>),
    /// Whether the live agent exposes the Rhema MCP settings method.
    McpSupport(bool),
    /// The live session's MCP settings and the action that produced them.
    Mcp {
        snapshot: crate::mcp::Snapshot,
        action: crate::mcp::Action,
    },
    /// An MCP settings request failed.
    McpFailed {
        error: String,
        action: crate::mcp::Action,
    },
    /// A worker-side notice.
    Notice(String, NoticeKind),
    /// One local markdown image's bytes, base64 encoded, or the error
    /// that prevented reading it. Only the requesting window needs it.
    ImageData {
        request: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A live automatic job or subagent card.
    Automatic(String),
    /// A point-in-time snapshot of work still running.
    LiveActivity(LiveActivity),
    /// Select the connection generation whose events the UI accepts.
    BackendGeneration(u64),
    /// An event tagged with its ACP connection generation.
    ScopedBackendEvent(u64, Box<UiEvent>),
    /// A full state image sent when a remote window attaches.
    #[serde(skip)]
    BackendSnapshot(Box<BackendSnapshot>),
    /// The backend (re)built, or failed to.
    BackendReady(BackendInfo),
    BackendFailed(String),
    /// The worker saved environment metadata or session ids.
    EnvironmentsChanged(Vec<crate::remote::RemoteEnvironment>),
    /// An attachment attempt started or ended without changing environment.
    EnvironmentConnecting(bool),
    /// A new attachment completed. Its handshake events follow this event.
    EnvironmentChanged {
        active: Option<String>,
        workspace: PathBuf,
        /// The attachment's home for title formatting.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_home: Option<PathBuf>,
    },
    /// An attachment failed; the previous connection remains active.
    EnvironmentFailed {
        target: Option<String>,
        error: String,
    },
    /// An event belonging to one session. A multiplexed backend wraps
    /// every live update, load, and session-local fact this way, so a
    /// window can keep reducing hidden sessions while another is shown.
    SessionEvent {
        session: String,
        event: Box<UiEvent>,
    },
    /// The window shows an unsent new conversation in `workspace`. No agent
    /// session is created until the first prompt is sent.
    SessionDraft {
        workspace: PathBuf,
    },
    /// A session was loaded (resume or new): its rows and checkpoint.
    SessionLoaded {
        rows: Vec<Row>,
        checkpoint: Option<PathBuf>,
        cost: f64,
        usage: Option<Usage>,
        model: Option<String>,
        thinking: ThinkingEffort,
        /// The loaded session's working directory. Older brokers omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<PathBuf>,
    },
    /// A first-prompt session was created while the user had already
    /// selected another session or draft. Its transcript belongs in the
    /// open-session map, without pulling the shown view back to it.
    SessionLoadedBackground {
        rows: Vec<Row>,
        checkpoint: Option<PathBuf>,
        cost: f64,
        usage: Option<Usage>,
        model: Option<String>,
        thinking: ThinkingEffort,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<PathBuf>,
    },
    /// The saved-session list.
    Sessions(Vec<SessionRow>),
    /// One session's title changed (generated title arrived, rename).
    /// None clears an agent-supplied title back to the neutral fallback.
    SessionTitleChanged {
        session: String,
        #[serde(default)]
        title: Option<String>,
    },
    /// The session's advertised slash commands arrived or changed.
    AgentCommands(Vec<AgentCommand>),
}

type FrameCallback = Arc<dyn Fn() + Send + Sync>;
type SharedFrameCallback = Arc<Mutex<Option<FrameCallback>>>;

/// A type-erased frame callback. The headless broker leaves it empty;
/// the desktop installs Rune's waker without sharing Rune types here.
#[derive(Clone, Default)]
pub struct Waker {
    callback: SharedFrameCallback,
}

impl Waker {
    pub fn set<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        *self
            .callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(callback));
    }
}

/// Wakes the attached window when an event lands.
pub fn wake(waker: &Waker) {
    let callback = waker
        .callback
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(callback) = callback {
        callback();
    }
}

/// The per-id tool-row lookup helper the poll uses.
pub fn tool_row_mut<'a>(rows: &'a mut [Row], id: &str) -> Option<&'a mut ToolRow> {
    rows.iter_mut().rev().find_map(|row| match row {
        Row::Tool(tool) if tool.id == id => Some(tool),
        _ => None,
    })
}
