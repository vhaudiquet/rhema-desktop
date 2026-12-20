//! The application state: the display model the view reads, the UI
//! events the worker sends, and the commands the UI sends back.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use rhema_core::output::Usage;
use rhema_core::request::ThinkingEffort;
use rhema_provider::ModelCard;
use rune::TextEdit;
use rune_kit::NumberFieldState;

use crate::config::Cfg;
use crate::palette::Appearance;

/// One displayed transcript row. The worker streams events; the poll
/// folds them in here. History rows come from a resumed session.
#[derive(Debug, Clone)]
pub enum Row {
    /// A prompt the user sent, with any images the turn carries.
    User {
        text: String,
        images: Vec<SentImage>,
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
#[derive(Debug, Clone)]
pub struct QueuedPrompt {
    pub prompt: String,
    pub sent: Vec<SentImage>,
}

/// One tool call's display row.
#[derive(Debug, Clone)]
pub struct ToolRow {
    /// The model's correlation id.
    pub id: String,
    /// The tool's name (`bash`, `skills`, `zoom`).
    pub name: String,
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

    /// The call's one-line label: the command for `bash`, the tool name
    /// otherwise.
    pub fn label(&self) -> String {
        if self.name == "bash" {
            let cmd = self.pretty_args();
            let first = cmd.lines().next().unwrap_or("").trim();
            if cmd.lines().count() > 1 {
                format!("{first} …")
            } else {
                first.to_owned()
            }
        } else {
            self.name.clone()
        }
    }
}

/// The turn in flight: the streaming text and thinking buffers, the
/// spinner's phase, the retry wait.
#[derive(Debug, Default, Clone)]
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
#[derive(Debug, Default, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, Default, PartialEq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone)]
pub struct InstanceRow {
    pub name: String,
    pub kind: String,
    pub has_key: bool,
}

/// A saved session row in the sidebar.
#[derive(Debug, Clone)]
pub struct SessionRow {
    pub path: PathBuf,
    pub title: String,
    pub saved_ms: u64,
    pub active: bool,
}

/// One image a sent prompt carries: the provider's base64 block plus
/// the decoded preview the transcript shows. `preview` starts empty
/// and is filled on the UI thread, where the image cache lives.
#[derive(Debug, Clone)]
pub struct SentImage {
    pub b64: String,
    pub preview: rune::Pixels,
}

impl SentImage {
    /// An image from its provider block, preview pending.
    pub fn pending(b64: String) -> Self {
        Self {
            b64,
            preview: rune::Pixels::new(),
        }
    }

    /// The bytes the provider gets.
    pub fn bytes(&self) -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(&self.b64)
            .unwrap_or_default()
    }
}

/// One image attached to the next submit, picked in the composer.
#[derive(Debug, Clone)]
pub struct PendingImage {
    pub name: String,
    pub media: rhema_core::message::ImageMediaType,
    pub b64: String,
    pub preview: rune::Pixels,
}

/// One model in the picker's catalog.
#[derive(Debug, Clone)]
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
#[derive(Debug, Clone)]
pub enum CatalogState {
    Idle,
    Fetching,
    Ready(Vec<ModelRow>),
    Failed(String),
}

/// A toast notice: a worker-side failure worth showing.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Notice {
    pub text: String,
    pub kind: NoticeKind,
}

/// How long the worker's command wait idles before it drains the
/// wiring's finish feed, so a background job's notice lands even with
/// no command moving.
pub const IDLE_TICK: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoticeKind {
    Error,
    Info,
}

/// The settings sheet's UI state.
#[derive(Debug, Clone)]
pub struct SettingsUi {
    pub section: SettingsSection,
    /// The add-provider form, when open.
    pub add: Option<AddProvider>,
    /// The MCP server form, when open.
    pub mcp_add: Option<AddMcpServer>,
    /// The message-font picker, when open. Its filter text lives in
    /// `font_filter`, read fresh each frame so typing narrows the list.
    pub font_picker: bool,
    /// The picker's filter field.
    pub font_filter: rune::TextEdit,
    /// The message-size spinner on the appearance pane.
    pub size_field: NumberFieldState,
    /// The add-provider catalog's filter field.
    pub add_filter: rune::TextEdit,
    /// The sheet's dragged position and its size.
    pub pos: [f32; 2],
    pub size: [f32; 2],
}

impl Default for SettingsUi {
    fn default() -> Self {
        Self {
            section: SettingsSection::Providers,
            add: None,
            mcp_add: None,
            font_picker: false,
            font_filter: rune::TextEdit::default(),
            size_field: NumberFieldState::default(),
            add_filter: rune::TextEdit::default(),
            pos: [180.0, 90.0],
            size: [880.0, 600.0],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    Providers,
    Models,
    Mcp,
    Appearance,
    About,
}

impl SettingsSection {
    pub const ALL: &'static [SettingsSection] = &[
        SettingsSection::Providers,
        SettingsSection::Models,
        SettingsSection::Mcp,
        SettingsSection::Appearance,
        SettingsSection::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsSection::Providers => "Providers",
            SettingsSection::Models => "Models",
            SettingsSection::Mcp => "MCP",
            SettingsSection::Appearance => "Appearance",
            SettingsSection::About => "About",
        }
    }
}

/// The add-provider dialog's state: a catalog step first (filter and
/// pick a provider), then the form for the picked kind.
#[derive(Debug, Clone)]
pub struct AddProvider {
    /// True in the catalog step, false once a kind is picked.
    pub picking: bool,
    /// The access-kind chip: 0 all, 1 subscription, 2 api, 3 local.
    pub access: usize,
    pub name: TextEdit,
    pub kind: usize,
    pub key: TextEdit,
    pub base_url: TextEdit,
    pub error: Option<String>,
}

impl AddProvider {
    /// Opens the dialog at its catalog step.
    pub fn open() -> Self {
        Self {
            picking: true,
            access: 0,
            name: TextEdit::default(),
            kind: 0,
            key: TextEdit::default(),
            base_url: TextEdit::default(),
            error: None,
        }
    }
}

/// The add-MCP-server form. Transport 0 is stdio, 1 is HTTP.
#[derive(Debug, Clone, Default)]
pub struct AddMcpServer {
    pub name: TextEdit,
    pub description: TextEdit,
    pub transport: usize,
    pub command: TextEdit,
    pub url: TextEdit,
    pub env: TextEdit,
    pub headers: TextEdit,
    pub error: Option<String>,
}

/// The MCP page's agent-owned snapshot and its pending form.
#[derive(Debug, Clone, Default)]
pub struct McpUi {
    pub snapshot: Option<crate::mcp::Snapshot>,
    /// None until the ACP handshake reports the vendor method.
    pub supported: Option<bool>,
    pub loading: bool,
    pub error: Option<String>,
    pub remove: Option<String>,
}

/// How a provider kind is reached, the add dialog's filter chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderAccess {
    /// A logged-in plan (ChatGPT, GLM Coding Plan, Mistral Vibe,
    /// OpenCode Go, Copilot).
    Subscription,
    /// An API key per use.
    Api,
    /// A server on this machine or the network.
    Local,
}

impl ProviderAccess {
    pub fn label(self) -> &'static str {
        match self {
            Self::Subscription => "subscription",
            Self::Api => "api",
            Self::Local => "local",
        }
    }
}

/// One kind in the add dialog's catalog: the registry kind, its label,
/// its access kind, its icon.
pub struct ProviderEntry {
    pub kind: &'static str,
    pub label: &'static str,
    pub access: ProviderAccess,
    pub icon: &'static rune::Icon,
}

/// Kinds whose instance can point at a custom route.
pub const KIND_TAKES_BASE_URL: &[&str] = &["openai", "zai", "mistral", "mistral-vibe", "llama-cpp"];

/// The add dialog's catalog, one entry per kind the registry serves,
/// in the order the dialog lists them: subscriptions, api keys,
/// local servers.
pub const PROVIDER_CATALOG: &[ProviderEntry] = &[
    ProviderEntry {
        kind: "chatgpt",
        label: "ChatGPT",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::MESSAGE_SQUARE,
    },
    ProviderEntry {
        kind: "zai",
        label: "Z.ai (GLM)",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::ZAP,
    },
    ProviderEntry {
        kind: "mistral-vibe",
        label: "Mistral Vibe",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::ACTIVITY,
    },
    ProviderEntry {
        kind: "opencode",
        label: "OpenCode Go",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::CODE,
    },
    ProviderEntry {
        kind: "copilot",
        label: "GitHub Copilot",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::PLANE,
    },
    ProviderEntry {
        kind: "anthropic",
        label: "Anthropic",
        access: ProviderAccess::Api,
        icon: &crate::icons::GEM,
    },
    ProviderEntry {
        kind: "openai",
        label: "OpenAI",
        access: ProviderAccess::Api,
        icon: &crate::icons::BOT,
    },
    ProviderEntry {
        kind: "openrouter",
        label: "OpenRouter",
        access: ProviderAccess::Api,
        icon: &crate::icons::ROUTE,
    },
    ProviderEntry {
        kind: "google",
        label: "Google",
        access: ProviderAccess::Api,
        icon: &crate::icons::GLOBE,
    },
    ProviderEntry {
        kind: "deepseek",
        label: "DeepSeek",
        access: ProviderAccess::Api,
        icon: &crate::icons::WAVES,
    },
    ProviderEntry {
        kind: "mistral",
        label: "Mistral",
        access: ProviderAccess::Api,
        icon: &crate::icons::WIND,
    },
    ProviderEntry {
        kind: "llama-cpp",
        label: "llama.cpp",
        access: ProviderAccess::Local,
        icon: &crate::icons::CPU,
    },
];

/// The access chips: all, then one per access kind.
pub const ACCESS_CHIPS: &[(&str, usize)] =
    &[("All", 0), ("Subscription", 1), ("API", 2), ("Local", 3)];

/// The model picker popover's state.
#[derive(Debug, Clone, Default)]
pub struct ModelPicker {
    pub open: bool,
    /// The filter field, read fresh each frame so typing narrows the
    /// list.
    pub filter: rune::TextEdit,
}

/// The whole application state.
pub struct App {
    // Wiring.
    /// The worker's event feed.
    pub events: Receiver<UiEvent>,
    /// Commands into the worker.
    pub cmds: Sender<Cmd>,
    /// The frame waker the worker uses; `setup` fills it.
    pub waker: Arc<Mutex<Option<rune::runtime::Waker>>>,

    // Config and backend.
    pub cfg: Cfg,
    /// The resolved backend's UI facts.
    pub backend: Option<BackendInfo>,
    /// Events from older ACP connections are discarded after a restart.
    pub backend_generation: u64,
    pub catalog: CatalogState,
    /// The MCP settings the live agent reports.
    pub mcp: McpUi,
    /// The provider build failed or the worker noticed something.
    pub notices: Vec<Notice>,

    // Session display.
    pub rows: Vec<Row>,
    pub live: Option<LiveTurn>,
    /// Background jobs and subagents that outlive the foreground turn.
    pub activity: LiveActivity,
    pub running: bool,
    /// The first prompt was sent and its Running update is still due.
    pub awaiting_turn: bool,
    /// Accepted prompts rendered below the live answer until their own
    /// Running generation marker arrives.
    pub queued: Vec<QueuedPrompt>,
    /// Whether a turn may be cancelled (the worker owns the flag).
    pub cancel: Option<Arc<AtomicBool>>,
    pub thinking: ThinkingEffort,
    pub cost: f64,
    pub last_usage: Option<Usage>,
    pub context_window: Option<u64>,
    pub checkpoint: Option<PathBuf>,
    pub sessions: Vec<SessionRow>,
    /// A resume is loading.
    pub loading_session: bool,

    // Chrome.
    pub sidebar_open: bool,
    pub appearance: Appearance,
    pub composer: TextEdit,
    pub settings_open: bool,
    pub settings: SettingsUi,
    pub picker: ModelPicker,
    /// The desktop's saved preferences.
    pub prefs: crate::config::Prefs,
    /// The window title as last set, so the poll only writes on change.
    pub window_title: Option<String>,
    /// The composer took its startup focus once.
    pub focused_once: bool,
    /// The headless test hook's pending prompt, submitted through the
    /// same path the composer takes.
    pub test_prompt: Option<String>,

    // Attachments.
    /// Images the next submit carries.
    pub pending: Vec<PendingImage>,
    /// The image cache, built in `setup` where the waker lives.
    pub images: Option<rune::ImageCache>,
}

/// The backend's UI-facing facts, resolved at boot and on provider changes.
#[derive(Debug, Clone)]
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

impl App {
    /// The model as the picker spells it: `instance/model-id`, the
    /// instance the backend serves over the model id.
    pub fn model_qualified(&self) -> Option<String> {
        self.backend.as_ref().and_then(BackendInfo::qualified_model)
    }

    /// Whether the foreground turn or an accepted prompt still owns the
    /// composer. Queued prompts count even between two Running updates.
    pub fn turn_pending(&self) -> bool {
        self.running || self.awaiting_turn || !self.queued.is_empty()
    }

    /// Whether the agent and model take image blocks. Unknown model
    /// support counts as yes when the agent advertises image prompts.
    pub fn vision_enabled(&self) -> bool {
        self.backend.as_ref().and_then(|b| b.vision).unwrap_or(true)
    }
}

/// A command into the worker thread.
#[derive(Clone)]
pub enum Cmd {
    /// Send a prompt with any images it carries (queued while a turn
    /// runs).
    Submit {
        prompt: String,
        images: Vec<rhema_core::message::Image>,
    },
    /// Cancel the running turn.
    Cancel,
    /// Load a saved session and run on it.
    Resume(PathBuf),
    /// Start a fresh conversation.
    NewSession,
    /// Switch the model (no restart, next turn).
    SetModel(String),
    /// The catalog fetch.
    FetchCatalog,
    /// Read or change the live session's MCP settings.
    Mcp(crate::mcp::Command),
    /// An instance was added/removed/activated: rebuild the backend.
    RebuildBackend,
}

/// An event from the worker thread.
#[derive(Clone)]
#[allow(dead_code)]
pub enum UiEvent {
    /// A user prompt's turn began. Repeated Running snapshots are idempotent.
    TurnStart,
    /// An accepted prompt interrupted the current generation. Fold the old
    /// answer before this prompt's bubble; the same Running/Idle pair stays open.
    Steered,
    /// A job or subagent notification started a turn without a user bubble.
    AutomaticTurnStart,
    /// The session's thinking effort changed.
    ThinkingChanged(ThinkingEffort),
    /// The agent refused one accepted prompt, not the foreground turn.
    PromptFailed {
        prompt: String,
        error: String,
    },
    StepStart {
        iteration: u32,
    },
    ThinkingDelta(String),
    TextDelta(String),
    ToolCallStart {
        id: String,
        name: String,
    },
    /// A call's display line arrived after the call did (the ACP wire
    /// names a call in its completed update, not its announce).
    ToolCallName {
        id: String,
        name: String,
    },
    ToolCallArgsDelta {
        id: String,
        delta: String,
    },
    ToolOutputDelta {
        id: String,
        chunk: String,
    },
    ToolStatusNote {
        id: String,
        note: String,
    },
    ToolResult {
        id: String,
        content: String,
        is_error: bool,
        code: Option<i32>,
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
    Booted(Box<Cfg>),
    /// The catalog arrived.
    Catalog(Vec<ModelRow>),
    /// The session's model changed (settings or picker).
    ModelChanged(String),
    /// The catalog fetch failed.
    CatalogFailed(String),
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
    /// A live automatic job or subagent card.
    Automatic(String),
    /// A point-in-time snapshot of work still running.
    LiveActivity(LiveActivity),
    /// Select the connection generation whose events the UI accepts.
    BackendGeneration(u64),
    /// An event tagged with its ACP connection generation.
    ScopedBackendEvent(u64, Box<UiEvent>),
    /// The backend (re)built, or failed to.
    BackendReady(BackendInfo),
    BackendFailed(String),
    /// A session was loaded (resume or new): its rows and checkpoint.
    SessionLoaded {
        rows: Vec<Row>,
        checkpoint: Option<PathBuf>,
        cost: f64,
        usage: Option<Usage>,
        model: Option<String>,
        thinking: ThinkingEffort,
    },
    /// The saved-session list.
    Sessions(Vec<SessionRow>),
}

/// The waker helper: wakes the UI thread when events land.
pub fn wake(waker: &Arc<Mutex<Option<rune::runtime::Waker>>>) {
    if let Ok(guard) = waker.lock()
        && let Some(wake) = guard.as_ref()
    {
        wake();
    }
}

/// The per-id tool-row lookup helper the poll uses.
pub fn tool_row_mut<'a>(rows: &'a mut [Row], id: &str) -> Option<&'a mut ToolRow> {
    rows.iter_mut().rev().find_map(|row| match row {
        Row::Tool(tool) if tool.id == id => Some(tool),
        _ => None,
    })
}
