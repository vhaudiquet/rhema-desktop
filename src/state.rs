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

use crate::config::Cfg;
use crate::palette::Appearance;

/// One displayed transcript row. The worker streams events; the poll
/// folds them in here. History rows come from a resumed session.
#[derive(Debug, Clone)]
#[allow(dead_code)] // ApprovalDone stays for a future decision log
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
    /// A turn failed.
    TurnError(String),
    /// A gated call the user answered (the decision's record).
    ApprovalDone { command: String, approved: bool },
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
    /// True output lines (kept for the expanded view's count).
    pub output_lines: usize,
    /// The process exit code, when the tool carries one.
    pub exit: Option<i32>,
    /// Whether the call failed.
    pub error: bool,
    /// Still running.
    pub running: bool,
    /// The expanded view shows the whole output.
    pub expanded: bool,
}

impl ToolRow {
    /// The display form of the arguments: `bash` reads as its command,
    /// everything else as pretty JSON.
    pub fn pretty_args(&self) -> String {
        if self.name == "bash" {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&self.args) {
                if let Some(cmd) = v.get("command").and_then(|c| c.as_str()) {
                    return cmd.to_owned();
                }
            }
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

/// One provider instance row in the settings' Providers page.
#[derive(Debug, Clone)]
pub struct InstanceRow {
    pub name: String,
    pub kind: String,
    pub has_key: bool,
    pub active: bool,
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

/// The catalog fetch's state.
#[derive(Debug, Clone)]
pub enum CatalogState {
    Idle,
    Fetching,
    Ready(Vec<ModelRow>),
    Failed(String),
}

/// A pending command approval: the worker is blocked on the answer.
#[derive(Clone)]
pub struct PendingApproval {
    pub command: String,
    pub answer: Sender<bool>,
}

/// A toast notice: a worker-side failure worth showing.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Notice {
    pub text: String,
    pub kind: NoticeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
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
    /// The message-font picker, when open. Its filter text lives in
    /// `font_filter`, read fresh each frame so typing narrows the list.
    pub font_picker: bool,
    /// The picker's filter field.
    pub font_filter: rune::TextEdit,
    /// The sheet's dragged position and its size.
    pub pos: [f32; 2],
    pub size: [f32; 2],
}

impl Default for SettingsUi {
    fn default() -> Self {
        Self {
            section: SettingsSection::Providers,
            add: None,
            font_picker: false,
            font_filter: rune::TextEdit::default(),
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
    Agent,
    Appearance,
    About,
}

impl SettingsSection {
    pub const ALL: &'static [SettingsSection] = &[
        SettingsSection::Providers,
        SettingsSection::Models,
        SettingsSection::Agent,
        SettingsSection::Appearance,
        SettingsSection::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsSection::Providers => "Providers",
            SettingsSection::Models => "Models",
            SettingsSection::Agent => "Agent",
            SettingsSection::Appearance => "Appearance",
            SettingsSection::About => "About",
        }
    }
}

/// The add-provider form's draft: the fields are editors, the kind a
/// chip selection.
#[derive(Debug, Clone)]
pub struct AddProvider {
    pub name: TextEdit,
    pub kind: usize,
    pub key: TextEdit,
    pub base_url: TextEdit,
    pub error: Option<String>,
}

/// The provider kinds the add form offers, display label first.
pub const PROVIDER_KINDS: &[(&str, &str)] = &[
    ("anthropic", "Anthropic"),
    ("openai", "OpenAI"),
    ("openrouter", "OpenRouter"),
    ("google", "Google"),
    ("deepseek", "DeepSeek"),
    ("zai", "Z.ai"),
    ("mistral", "Mistral"),
    ("mistral-vibe", "Mistral Vibe"),
    ("opencode", "OpenCode"),
    ("copilot", "Copilot"),
    ("chatgpt", "ChatGPT"),
    ("llama-cpp", "llama.cpp"),
];

/// Kinds whose instance can point at a custom route.
pub const KIND_TAKES_BASE_URL: &[&str] = &["openai", "zai", "mistral", "mistral-vibe", "llama-cpp"];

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
    pub catalog: CatalogState,
    /// The provider build failed or the worker noticed something.
    pub notices: Vec<Notice>,

    // Session display.
    pub rows: Vec<Row>,
    pub live: Option<LiveTurn>,
    pub running: bool,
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
    pub pending_approval: Option<PendingApproval>,
    /// The desktop's saved preferences.
    pub prefs: crate::config::Prefs,
    /// The approval gate, shared with the worker.
    pub gate: Arc<crate::agent::ApprovalGate>,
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

impl App {

    /// The model as the picker spells it: `instance/model-id`, the
    /// instance the backend serves over the model id.
    pub fn model_qualified(&self) -> Option<String> {
        let backend = self.backend.as_ref()?;
        let model = backend.model.as_deref().filter(|m| !m.is_empty())?;
        match &backend.instance {
            Some(instance) => Some(format!("{instance}/{model}")),
            None => Some(model.to_owned()),
        }
    }

    /// Whether the model takes image blocks. Unknown counts as yes;
    /// the provider errors on the turn if it really cannot.
    pub fn vision_enabled(&self) -> bool {
        self.backend
            .as_ref()
            .and_then(|b| b.vision)
            .unwrap_or(true)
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
    /// Switch the thinking effort.
    SetThinking(ThinkingEffort),
    /// The catalog fetch.
    FetchCatalog,
    /// An instance was added/removed/activated: rebuild the backend.
    RebuildBackend,
    /// A command approved for the rest of the session.
    AllowAlways(String),
}

/// An event from the worker thread.
#[derive(Clone)]
#[allow(dead_code)]
pub enum UiEvent {
    /// A turn began.
    TurnStart,
    StepStart {
        iteration: u32,
    },
    ThinkingDelta(String),
    TextDelta(String),
    ToolCallStart {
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
    /// The turn finished: the full reply, the session's cost so far.
    TurnDone {
        ok: bool,
        error: Option<String>,
        cost: f64,
    },
    /// The full config resolved in the worker (secret store included)
    /// after the window opened on the light one.
    Booted(Cfg),
    /// The catalog arrived.
    Catalog(Vec<ModelRow>),
    /// The session's model changed (settings or picker).
    ModelChanged(String),
    /// The catalog fetch failed.
    CatalogFailed(String),
    /// A worker-side notice.
    Notice(String, NoticeKind),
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
    /// An approval gate hit.
    Approval {
        command: String,
        answer: Sender<bool>,
    },
}

/// The waker helper: wakes the UI thread when events land.
pub fn wake(waker: &Arc<Mutex<Option<rune::runtime::Waker>>>) {
    if let Ok(guard) = waker.lock() {
        if let Some(wake) = guard.as_ref() {
            wake();
        }
    }
}

/// The per-id tool-row lookup helper the poll uses.
pub fn tool_row_mut<'a>(rows: &'a mut Vec<Row>, id: &str) -> Option<&'a mut ToolRow> {
    rows.iter_mut().rev().find_map(|row| match row {
        Row::Tool(tool) if tool.id == id => Some(tool),
        _ => None,
    })
}
