//! Rune-owned window state. Backend data and events come from the
//! headless backend crate and are re-exported for the existing views.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use rune::TextEdit;
use rune_kit::NumberFieldState;

use rhema_acp_client::config::Appearance;

use crate::palette::Palette;
use rhema_acp_client::login::{LoginInstruction, LoginSession};
pub use rhema_acp_client::state::*;

/// One image attached to the next submit, picked in the composer.
#[derive(Debug, Clone)]
pub struct PendingImage {
    pub name: String,
    pub media: rhema_core::message::ImageMediaType,
    pub b64: String,
    pub preview: rune::Pixels,
}

impl PendingImage {
    /// The attachment's decoded bytes; empty when the base64 is invalid.
    pub fn bytes(&self) -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(self.b64.as_bytes())
            .unwrap_or_default()
    }
}

/// One non-image file waiting in the composer. Only the reference is
/// held: the path is read when the prompt sends, so a linked video or
/// spreadsheet never sits in memory.
#[derive(Debug, Clone)]
pub struct PendingFile {
    pub name: String,
    /// Absolute path on this machine.
    pub path: std::path::PathBuf,
    pub mime: String,
    pub size: u64,
}

/// The composer's per-session draft, saved while a session is hidden.
#[derive(Debug, Clone, Default)]
pub struct ComposerDraft {
    pub composer: TextEdit,
    pub pending: Vec<PendingImage>,
    /// Non-image files, referenced by path.
    pub files: Vec<PendingFile>,
    /// The project a temporary draft belongs to; session drafts use their
    /// session's workspace and leave this empty.
    pub workspace: Option<std::path::PathBuf>,
}

/// The settings sheet's UI state.
#[derive(Debug, Clone)]
pub struct SettingsUi {
    pub section: SettingsSection,
    /// The rail's search field. It filters the settings sections by
    /// name, group, and keyword.
    pub search: rune::TextEdit,
    /// Whether the header is asking to restore the desktop defaults.
    pub reset_confirm: bool,
    /// The add-provider form, when open.
    pub add: Option<AddProvider>,
    /// The MCP server form, when open.
    pub mcp_add: Option<AddMcpServer>,
    /// The sandbox instance form, when open.
    pub sandbox_add: Option<AddSandboxInstance>,
    /// The sandbox instance awaiting removal confirmation.
    pub sandbox_remove: Option<String>,
    /// The web search provider form, when open.
    pub websearch_add: Option<AddWebSearch>,
    /// The web search provider awaiting removal confirmation.
    pub websearch_remove: Option<String>,
    /// The decision model form, when open.
    pub decision_add: Option<AddDecision>,
    /// The decision model awaiting removal confirmation.
    pub decision_remove: Option<String>,
    /// The subagent cap number field.
    pub subagent_jobs_field: NumberFieldState,
    /// The default subagent model picker, when open.
    pub subagent_model_picker: bool,
    /// The picker's filter field.
    pub subagent_model_filter: rune::TextEdit,
    /// The SSH environment form, when open.
    pub environment_add: Option<AddEnvironment>,
    /// The last environment connection error shown on the page.
    pub environment_error: Option<String>,
    /// The add-profile dialog, when open.
    pub profile_add: Option<AddProfile>,
    /// The last profile action error shown on the page.
    pub profile_error: Option<String>,
    /// The message-font picker, when open. Its filter text lives in
    /// `font_filter`, read fresh each frame so typing narrows the list.
    pub font_picker: bool,
    /// The color-theme picker inside Appearance, when open.
    pub colors_picker: bool,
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
            section: SettingsSection::Environments,
            search: rune::TextEdit::default(),
            reset_confirm: false,
            add: None,
            mcp_add: None,
            sandbox_add: None,
            sandbox_remove: None,
            websearch_add: None,
            websearch_remove: None,
            decision_add: None,
            decision_remove: None,
            subagent_jobs_field: NumberFieldState::new(Some(4.0)),
            subagent_model_picker: false,
            subagent_model_filter: rune::TextEdit::default(),
            environment_add: None,
            environment_error: None,
            profile_add: None,
            profile_error: None,
            font_picker: false,
            colors_picker: false,
            font_filter: rune::TextEdit::default(),
            size_field: NumberFieldState::default(),
            add_filter: rune::TextEdit::default(),
            pos: [0.0, 0.0],
            size: [1100.0, 700.0],
        }
    }
}

/// The sidebar group a settings section sits under, matching the
/// rhema-code settings categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsGroup {
    Environment,
    Session,
    Capabilities,
    Interface,
    System,
}

impl SettingsGroup {
    pub fn label(self) -> &'static str {
        match self {
            SettingsGroup::Environment => "Environment",
            SettingsGroup::Session => "Session",
            SettingsGroup::Capabilities => "Capabilities",
            SettingsGroup::Interface => "Interface",
            SettingsGroup::System => "System",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    #[default]
    Environments,
    Providers,
    Models,
    Profiles,
    Sandbox,
    Skills,
    Subagents,
    Mcp,
    WebSearch,
    Decision,
    Appearance,
    About,
}

impl SettingsSection {
    pub const ALL: &'static [SettingsSection] = &[
        SettingsSection::Environments,
        SettingsSection::Providers,
        SettingsSection::Models,
        SettingsSection::Profiles,
        SettingsSection::Sandbox,
        SettingsSection::Skills,
        SettingsSection::Subagents,
        SettingsSection::Mcp,
        SettingsSection::WebSearch,
        SettingsSection::Decision,
        SettingsSection::Appearance,
        SettingsSection::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsSection::Providers => "Providers",
            SettingsSection::Models => "Models",
            SettingsSection::Profiles => "Profiles",
            SettingsSection::Environments => "Environments",
            SettingsSection::Sandbox => "Sandbox",
            SettingsSection::Skills => "Skills",
            SettingsSection::Subagents => "Subagents",
            SettingsSection::Mcp => "MCP",
            SettingsSection::WebSearch => "Web search",
            SettingsSection::Decision => "Decision models",
            SettingsSection::Appearance => "Appearance",
            SettingsSection::About => "About",
        }
    }

    pub fn group(self) -> SettingsGroup {
        match self {
            SettingsSection::Environments => SettingsGroup::Environment,
            SettingsSection::Providers | SettingsSection::Models | SettingsSection::Profiles => {
                SettingsGroup::Session
            }
            SettingsSection::Sandbox
            | SettingsSection::Skills
            | SettingsSection::Subagents
            | SettingsSection::Mcp
            | SettingsSection::WebSearch
            | SettingsSection::Decision => SettingsGroup::Capabilities,
            SettingsSection::Appearance => SettingsGroup::Interface,
            SettingsSection::About => SettingsGroup::System,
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

/// The add-profile dialog's state: one name field and its error line.
#[derive(Debug, Clone)]
pub struct AddProfile {
    pub name: TextEdit,
    pub error: Option<String>,
}

impl AddProfile {
    pub fn open() -> Self {
        Self {
            name: TextEdit::default(),
            error: None,
        }
    }
}

/// A provider sign-in flow running in the background. Its updates are
/// drained once per frame so the UI never blocks on the browser.
pub struct ProviderLogin {
    pub kind: String,
    pub name: String,
    pub instruction: Option<LoginInstruction>,
    pub waiting: Option<String>,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub session: LoginSession,
    pub opened: bool,
}

impl ProviderLogin {
    /// Stops a running flow.
    pub fn cancel(&mut self) {
        self.session.cancel();
    }
}

/// The environment dialog's editable fields. `original_name` is set when
/// the form edits a saved record instead of adding a new one.
#[derive(Debug, Clone)]
pub struct AddEnvironment {
    pub original_name: Option<String>,
    pub name: TextEdit,
    pub icon: String,
    pub host: TextEdit,
    pub port: TextEdit,
    pub identity_file: TextEdit,
    pub error: Option<String>,
}

impl Default for AddEnvironment {
    fn default() -> Self {
        Self {
            original_name: None,
            name: TextEdit::default(),
            icon: rhema_acp_client::remote::DEFAULT_ENVIRONMENT_ICON.to_owned(),
            host: TextEdit::default(),
            port: TextEdit::default(),
            identity_file: TextEdit::default(),
            error: None,
        }
    }
}

impl AddEnvironment {
    /// Opens the same form with every saved field populated for editing.
    pub fn from_environment(environment: &crate::remote::RemoteEnvironment) -> Self {
        fn field(value: impl Into<String>) -> TextEdit {
            let mut edit = TextEdit::default();
            edit.text = value.into();
            edit
        }

        let icon =
            if rhema_acp_client::remote::ENVIRONMENT_ICONS.contains(&environment.icon.as_str()) {
                environment.icon.clone()
            } else {
                rhema_acp_client::remote::DEFAULT_ENVIRONMENT_ICON.to_owned()
            };
        Self {
            original_name: Some(environment.name.clone()),
            name: field(environment.name.clone()),
            icon,
            host: field(environment.host.clone()),
            port: field(
                environment
                    .port
                    .map(|port| port.to_string())
                    .unwrap_or_default(),
            ),
            identity_file: field(
                environment
                    .identity_file
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            error: None,
        }
    }
}

#[cfg(test)]
mod environment_form_tests {
    use super::*;

    #[test]
    fn editing_populates_every_saved_environment_field() {
        let environment = crate::remote::RemoteEnvironment {
            name: "box-1".to_owned(),
            icon: "server".to_owned(),
            host: "dev@example.com".to_owned(),
            port: Some(2222),
            identity_file: Some("~/.ssh/id_ed25519".into()),
            session_id: Some("worker-owned".to_owned()),
            socket_path: Some("/tmp/worker-owned.sock".to_owned()),
        };

        let form = AddEnvironment::from_environment(&environment);

        assert_eq!(form.original_name.as_deref(), Some("box-1"));
        assert_eq!(form.name.text, "box-1");
        assert_eq!(form.icon, "server");
        assert_eq!(form.host.text, "dev@example.com");
        assert_eq!(form.port.text, "2222");
        assert_eq!(form.identity_file.text, "~/.ssh/id_ed25519");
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
/// The add-sandbox form. `kind` indexes
/// `capabilities::SANDBOX_INSTANCE_KINDS`.
#[derive(Debug, Clone)]
pub struct AddSandboxInstance {
    pub name: TextEdit,
    pub kind: usize,
    pub target: TextEdit,
    /// Whether an LXD instance is a virtual machine.
    pub vm: bool,
    /// The bubblewrap host access: 0 read-only, 1 none, 2 read-write.
    pub host: usize,
    pub network: bool,
    pub error: Option<String>,
}

impl AddSandboxInstance {
    pub fn open() -> Self {
        Self {
            name: TextEdit::default(),
            kind: 1,
            target: TextEdit::default(),
            vm: false,
            host: 0,
            network: true,
            error: None,
        }
    }
}

/// The add-web-search form. `kind` indexes
/// `capabilities::WEBSEARCH_KINDS`.
#[derive(Debug, Clone)]
pub struct AddWebSearch {
    pub name: TextEdit,
    pub kind: usize,
    pub key: TextEdit,
    pub base_url: TextEdit,
    pub error: Option<String>,
}

impl AddWebSearch {
    pub fn open() -> Self {
        Self {
            name: TextEdit::default(),
            kind: 0,
            key: TextEdit::default(),
            base_url: TextEdit::default(),
            error: None,
        }
    }
}

/// The add-decision-model form. `kind` indexes
/// `capabilities::DECISION_KINDS`.
#[derive(Debug, Clone)]
pub struct AddDecision {
    pub name: TextEdit,
    pub kind: usize,
    pub key: TextEdit,
    pub model: TextEdit,
    pub account_id: TextEdit,
    pub base_url: TextEdit,
    pub error: Option<String>,
}

impl AddDecision {
    pub fn open() -> Self {
        Self {
            name: TextEdit::default(),
            kind: 0,
            key: TextEdit::default(),
            model: TextEdit::default(),
            account_id: TextEdit::default(),
            base_url: TextEdit::default(),
            error: None,
        }
    }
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

/// Kinds whose sign-in runs in the user's browser instead of asking
/// for a pasted API key.
pub fn provider_uses_login(kind: &str) -> bool {
    matches!(kind, "chatgpt" | "copilot")
}

/// Kinds whose instance can point at a custom base route.
pub const KIND_TAKES_BASE_URL: &[&str] = &["openai", "anthropic"];

/// Local server kinds: their server URL is optional and their bearer
/// key, when the server asks for one, is optional too.
pub fn provider_is_local_server(kind: &str) -> bool {
    matches!(kind, "llama-cpp" | "strata" | "qengine")
}

/// The placeholder for a local server kind's optional URL field.
pub fn local_server_placeholder(kind: &str) -> Option<&'static str> {
    match kind {
        "llama-cpp" => Some("http://localhost:8080"),
        "strata" => Some("http://127.0.0.1:8080"),
        "qengine" => Some("http://127.0.0.1:8080"),
        _ => None,
    }
}

/// The add dialog's catalog, one entry per kind and access route the
/// registry serves, in the order the dialog lists them: subscriptions,
/// api keys, local servers. SubQ appears under both access kinds
/// because its API key serves the pay-as-you-go credits and the
/// subscription plans through the same endpoint.
pub const PROVIDER_CATALOG: &[ProviderEntry] = &[
    ProviderEntry {
        kind: "chatgpt",
        label: "ChatGPT",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::OPENAI,
    },
    ProviderEntry {
        kind: "zai",
        label: "Z.ai (GLM)",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::ZAI,
    },
    ProviderEntry {
        kind: "subq",
        label: "SubQ Subscription",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::SUBQ,
    },
    ProviderEntry {
        kind: "mistral-vibe",
        label: "Mistral Vibe",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::MISTRAL,
    },
    ProviderEntry {
        kind: "opencode",
        label: "OpenCode Go",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::OPENCODE_GO,
    },
    ProviderEntry {
        kind: "copilot",
        label: "GitHub Copilot",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::GITHUB_COPILOT,
    },
    ProviderEntry {
        kind: "token-pass",
        label: "Vercel Token Pass",
        access: ProviderAccess::Subscription,
        icon: &crate::icons::VERCEL,
    },
    ProviderEntry {
        kind: "anthropic",
        label: "Anthropic",
        access: ProviderAccess::Api,
        icon: &crate::icons::ANTHROPIC,
    },
    ProviderEntry {
        kind: "openai",
        label: "OpenAI",
        access: ProviderAccess::Api,
        icon: &crate::icons::OPENAI,
    },
    ProviderEntry {
        kind: "openrouter",
        label: "OpenRouter",
        access: ProviderAccess::Api,
        icon: &crate::icons::OPENROUTER,
    },
    ProviderEntry {
        kind: "vercel",
        label: "Vercel AI Gateway",
        access: ProviderAccess::Api,
        icon: &crate::icons::VERCEL,
    },
    ProviderEntry {
        kind: "google",
        label: "Google",
        access: ProviderAccess::Api,
        icon: &crate::icons::GOOGLE,
    },
    ProviderEntry {
        kind: "deepseek",
        label: "DeepSeek",
        access: ProviderAccess::Api,
        icon: &crate::icons::DEEPSEEK,
    },
    ProviderEntry {
        kind: "mistral",
        label: "Mistral",
        access: ProviderAccess::Api,
        icon: &crate::icons::MISTRAL,
    },
    ProviderEntry {
        kind: "fireworks",
        label: "Fireworks",
        access: ProviderAccess::Api,
        icon: &crate::icons::FIREWORKS,
    },
    ProviderEntry {
        kind: "subq",
        label: "SubQ API",
        access: ProviderAccess::Api,
        icon: &crate::icons::SUBQ,
    },
    ProviderEntry {
        kind: "llama-cpp",
        label: "llama.cpp",
        access: ProviderAccess::Local,
        icon: &crate::icons::LLAMA,
    },
    ProviderEntry {
        kind: "strata",
        label: "Strata",
        access: ProviderAccess::Local,
        icon: &crate::icons::STRATA,
    },
    ProviderEntry {
        kind: "qengine",
        label: "QEngine",
        access: ProviderAccess::Local,
        icon: &crate::icons::QENGINE,
    },
];

/// The provider mark for a saved instance kind, or a generic bot
/// glyph for a kind the catalog does not know.
pub fn provider_icon(kind: &str) -> &'static rune::Icon {
    lookup_provider_icon(kind).unwrap_or(&crate::icons::BOT)
}

/// The catalog mark for a provider kind, when the kind is known.
pub fn lookup_provider_icon(kind: &str) -> Option<&'static rune::Icon> {
    lookup_provider_entry(kind).map(|entry| entry.icon)
}

/// The catalog entry for a provider kind, when the kind is known.
pub fn lookup_provider_entry(kind: &str) -> Option<&'static ProviderEntry> {
    PROVIDER_CATALOG.iter().find(|entry| entry.kind == kind)
}

/// The spelling ACP model namespaces use for an instance name: lowercased,
/// with each run of whitespace turned into one dash.
pub fn normalize_instance_name(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

/// The catalog mark for an ACP instance namespace. Exact kinds win; else
/// the longest catalog kind that prefixes the normalized namespace (so
/// `opencode-go` resolves to OpenCode Go rather than falling back to bot).
pub fn instance_provider_icon(namespace: &str) -> Option<&'static rune::Icon> {
    instance_provider_entry(namespace).map(|entry| entry.icon)
}

/// The catalog entry for an ACP instance namespace: exact kinds win, else
/// the longest catalog kind that prefixes the normalized name.
pub fn instance_provider_entry(namespace: &str) -> Option<&'static ProviderEntry> {
    if let Some(entry) = lookup_provider_entry(namespace) {
        return Some(entry);
    }
    let normalized = normalize_instance_name(namespace);
    PROVIDER_CATALOG
        .iter()
        .filter(|entry| {
            normalized
                .strip_prefix(entry.kind)
                .is_some_and(|rest| rest.starts_with('-'))
        })
        .max_by_key(|entry| entry.kind.len())
}

/// The access chips: all, then one per access kind.
pub const ACCESS_CHIPS: &[(&str, usize)] =
    &[("All", 0), ("Subscription", 1), ("API", 2), ("Local", 3)];

/// The model picker popover's state.
#[derive(Debug, Clone)]
pub struct ModelPicker {
    pub open: bool,
    /// The filter field, read fresh each frame so typing narrows the
    /// list.
    pub filter: rune::TextEdit,
    /// The provider namespace the left rail narrows to, or every provider
    /// when unset.
    pub provider: Option<String>,
    /// Whether the rail's star shows only favorited models, across every
    /// provider. The picker opens on favorites.
    pub favorites_only: bool,
}

impl Default for ModelPicker {
    fn default() -> Self {
        Self {
            open: false,
            filter: rune::TextEdit::default(),
            provider: None,
            favorites_only: true,
        }
    }
}

impl ModelPicker {
    /// Opens the picker on favorites, with no provider or search narrowing it.
    pub fn open_favorites(&mut self) {
        self.open = true;
        self.provider = None;
        self.favorites_only = true;
        self.filter.replace_text("");
    }

    /// Switches the rail between favorites (across every provider) and every
    /// model. Turning favorites on clears any provider narrowing.
    pub fn toggle_favorites(&mut self) {
        self.favorites_only = !self.favorites_only;
        if self.favorites_only {
            self.provider = None;
        }
    }

    /// Switches the rail to one provider, leaving favorites mode.
    pub fn toggle_provider(&mut self, instance: &str) {
        self.favorites_only = false;
        let same = self.provider.as_deref() == Some(instance);
        self.provider = if same {
            None
        } else {
            Some(instance.to_owned())
        };
    }
}

/// The project switcher popover's state.
#[derive(Debug, Clone, Default)]
pub struct WorkspacePicker {
    pub open: bool,
}

/// The composer's slash-command completion state: the highlighted row
/// and whether Escape dismissed the list for the current input. The
/// rows themselves derive from the composer text every frame.
#[derive(Debug, Clone, Default)]
pub struct SlashMenu {
    /// The highlighted row.
    pub active: usize,
    /// Set by Escape; typing or a new input clears it.
    pub dismissed: bool,
}

/// The command palette's state: whether it is open, its filter field, and
/// the highlighted row.
#[derive(Debug, Clone, Default)]
pub struct CommandPalette {
    pub open: bool,
    pub filter: TextEdit,
    pub active: usize,
}

impl CommandPalette {
    /// Opens the palette with an empty filter and the first row highlighted.
    pub fn show(&mut self) {
        self.open = true;
        self.filter.replace_text("");
        self.active = 0;
    }

    /// Closes the palette.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Opens a closed palette, closes an open one.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.show();
        }
    }
}

/// A markdown image open in the full-window preview.
#[derive(Clone)]
pub struct ViewingImage {
    /// Its alt text.
    pub alt: String,
    /// The decoded picture.
    pub pixels: rune::Pixels,
    /// Its size in pixels.
    pub natural: [f32; 2],
}

/// The inline rename field over one sidebar session.
#[derive(Debug, Clone)]
pub struct RenamingSession {
    /// The session's path key.
    pub key: String,
    /// The session's generated title, used to clear a custom name.
    pub default_title: String,
    pub edit: TextEdit,
}

/// The open sidebar context menu and the session it targets.
#[derive(Debug, Clone)]
pub struct SessionMenu {
    pub key: String,
    /// The session's current sidebar name.
    pub title: String,
    /// The session's generated title.
    pub default_title: String,
    pub point: rune::PointerPress,
}

/// Whether a draft key is a local temporary new-conversation draft.
pub fn is_temp_draft_key(key: &str) -> bool {
    key.starts_with("draft:")
}

/// Allocates a fresh temporary draft key.
pub fn new_draft_key() -> String {
    format!("draft:{:x}", rhema_acp_client::state::next_prompt_id())
}

/// The whole window state. Shared fields are reached through `Deref`;
/// chrome and edit controls remain local to this window.
pub struct App {
    pub backend_state: BackendState,
    pub events: Receiver<UiEvent>,
    pub cmds: Sender<Cmd>,
    pub waker: Waker,
    pub sidebar_open: bool,
    /// Whether the sidebar lists only open sessions as one flat list.
    pub sidebar_active_only: bool,
    pub appearance: Appearance,
    /// The color palette the window paints with.
    pub colors: Palette,
    pub composer: TextEdit,
    pub settings_open: bool,
    pub settings: SettingsUi,
    /// The background provider sign-in, when one is running or failed.
    pub login: Option<ProviderLogin>,
    pub picker: ModelPicker,
    /// Whether the status bar's thinking-effort dropdown is open.
    pub effort_picker: bool,
    pub workspace_picker: WorkspacePicker,
    /// Whether the title bar's environment dropdown is open.
    pub environment_picker: bool,
    pub palette: CommandPalette,
    /// The composer's slash-command completion.
    pub slash: SlashMenu,
    pub window_title: Option<String>,
    pub focused_once: bool,
    pub test_prompt: Option<String>,
    pub pending: Vec<PendingImage>,
    /// Non-image files waiting beside `pending`, referenced by path.
    pub pending_files: Vec<PendingFile>,
    /// Unsent composer text and attachments, keyed by session id. Temporary
    /// new-conversation drafts use `draft:` keys and vanish when emptied.
    pub drafts: HashMap<String, ComposerDraft>,
    /// The local `draft:` key backing a new-conversation view while no
    /// backend session is selected.
    pub active_draft: Option<String>,
    /// The draft map this window last wrote to disk, so a save merges
    /// only this window's changes into another window's drafts.
    pub saved_drafts_on_disk:
        std::collections::BTreeMap<String, rhema_acp_client::config::SavedDraft>,
    pub images: Option<Arc<rune::ImageCache>>,
    /// Decoded sent-image previews, keyed by their inline base64 data.
    pub previews: HashMap<String, rune::Pixels>,
    /// Markdown images resolved from the session's workspace.
    pub markdown_images: crate::images::MarkdownImages,
    /// The page shown by each markdown image gallery, keyed by its
    /// transcript row and segment.
    pub gallery_pages: HashMap<String, usize>,
    /// The zoom and pan of the open image preview.
    pub image_zoom: rune_kit::ImageZoom,
    /// The markdown image open in the preview, if any.
    pub viewing: Option<ViewingImage>,
    /// The open sidebar session context menu, if any.
    pub session_menu: Option<SessionMenu>,
    /// The sidebar session being renamed inline, if any.
    pub renaming_session: Option<RenamingSession>,
    /// How many automatic reconnect attempts have run since the last
    /// successful attachment or manual refresh.
    pub reconnect_attempt: usize,
    /// When the next automatic reconnect attempt is due.
    pub reconnect_due: Option<std::time::Instant>,
    /// The last host network reachability reported by the window.
    pub network_online: Option<bool>,
    /// A message from opening a new project, shown as a toast.
    pub project_error: Option<String>,
    /// The project-path dialog for opening a project over SSH.
    pub remote_project: Option<RemoteProject>,
    /// Folder listings fetched from the active environment, keyed by
    /// environment name and remote directory.
    pub remote_folders: HashMap<String, Vec<String>>,
    /// The newest remote folder listing request.
    pub remote_folder_listing: rune::Latest<RemoteFolderListing>,
}

/// The remote project dialog: a path on the active environment.
#[derive(Debug, Clone, Default)]
pub struct RemoteProject {
    pub path: TextEdit,
    pub error: Option<String>,
    /// The folder suggestion selected with the keyboard or pointer.
    pub active: Option<usize>,
    /// Trimmed input last seen by the folder poller.
    pub completion_input: String,
    /// Cache key of the directory being listed, waiting, or failed.
    pub requested: Option<String>,
    /// Whether the requested directory listing is still in flight.
    pub loading: bool,
    /// Whether the requested directory listing failed.
    pub failed: bool,
    /// Folder listing error for the requested directory.
    pub completion_error: Option<String>,
}

/// A folder listing returned by the background request.
#[derive(Debug, Clone)]
pub struct RemoteFolderListing {
    pub cache_key: String,
    pub result: Result<Vec<String>, String>,
}

/// Delays before the three automatic reconnect attempts after the active
/// remote connection drops.
pub const RECONNECT_DELAYS: [std::time::Duration; 3] = [
    std::time::Duration::from_millis(10),
    std::time::Duration::from_secs(1),
    std::time::Duration::from_secs(3),
];

impl Deref for App {
    type Target = BackendState;

    fn deref(&self) -> &Self::Target {
        &self.backend_state
    }
}

impl DerefMut for App {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.backend_state
    }
}

impl App {
    /// Whether the composer holds any attachment: images or files.
    pub fn has_attachments(&self) -> bool {
        !self.pending.is_empty() || !self.pending_files.is_empty()
    }

    /// The draft key or session id this window currently shows.
    pub fn view_key(&self) -> Option<String> {
        self.active_session
            .clone()
            .or_else(|| self.active_draft.clone())
    }

    /// The sidebar rows for this window: backend sessions plus this
    /// window's temporary new-conversation drafts. A draft has no agent
    /// session and disappears when its composer is empty.
    pub fn sidebar_sessions(&self) -> Vec<SessionRow> {
        let mut rows = self.backend_state.sidebar_sessions();
        let has_row = |rows: &[SessionRow], key: &str| {
            rows.iter().any(|row| row.path.to_string_lossy() == key)
        };
        let has_content = |composer: &TextEdit, pending: &[PendingImage], files: &[PendingFile]| {
            !composer.text.trim().is_empty() || !pending.is_empty() || !files.is_empty()
        };
        let title = |text: &str| {
            text.lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| "New conversation".to_owned())
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_millis() as u64)
            .unwrap_or(0);
        let mut extra = Vec::new();
        if self.active_session.is_none()
            && let Some(key) = self.active_draft.as_deref()
            && has_content(&self.composer, &self.pending, &self.pending_files)
            && !has_row(&rows, key)
        {
            extra.push(SessionRow {
                path: std::path::PathBuf::from(key),
                title: title(&self.composer.text),
                saved_ms: now,
                active: true,
                workspace: Some(self.cfg.workspace.clone()),
            });
        }
        let mut draft_keys: Vec<&String> = self
            .drafts
            .iter()
            .filter(|(key, draft)| {
                is_temp_draft_key(key) && has_content(&draft.composer, &draft.pending, &draft.files)
            })
            .map(|(key, _)| key)
            .collect();
        draft_keys.sort();
        for key in draft_keys {
            if has_row(&rows, key)
                || extra
                    .iter()
                    .any(|row: &SessionRow| row.path == std::path::Path::new(key))
            {
                continue;
            }
            let draft = &self.drafts[key];
            extra.push(SessionRow {
                path: std::path::PathBuf::from(key),
                title: title(&draft.composer.text),
                saved_ms: now,
                active: self.active_session.is_none()
                    && self.active_draft.as_deref() == Some(key.as_str()),
                workspace: Some(
                    draft
                        .workspace
                        .clone()
                        .unwrap_or_else(|| self.cfg.workspace.clone()),
                ),
            });
        }
        rows.extend(extra);
        rows
    }

    /// Whether `id` is open in this window. Temporary new-conversation
    /// drafts count while their local composer holds content.
    pub fn is_session_open(&self, id: &str) -> bool {
        if is_temp_draft_key(id) {
            return self.active_draft.as_deref() == Some(id) || self.drafts.contains_key(id);
        }
        self.backend_state.is_session_open(id)
    }

    /// Whether session `id` has an unsent composer prompt or attachment.
    /// This includes the active temporary draft, which has no backend id.
    pub fn session_has_draft(&self, id: &str) -> bool {
        let active = self.active_session.as_deref() == Some(id)
            || (self.active_session.is_none() && self.active_draft.as_deref() == Some(id));
        if active {
            return !self.composer.text.trim().is_empty() || self.has_attachments();
        }
        self.drafts.get(id).is_some_and(|draft| {
            !draft.composer.text.trim().is_empty()
                || !draft.pending.is_empty()
                || !draft.files.is_empty()
        })
    }

    /// Reconnects the active environment now, or rebuilds the local backend.
    /// Resets the automatic retry ladder so the user gets a fresh attempt.
    pub fn refresh_connection(&mut self) {
        if self.environment_connecting {
            return;
        }
        self.reconnect_attempt = 0;
        self.reconnect_due = None;
        if self.active_environment().is_some() {
            self.send_remote_connect();
            return;
        }
        self.settings.environment_error = None;
        if self.cmds.send(Cmd::RebuildBackend).is_err() {
            self.settings.environment_error = Some("The agent connection is closed.".to_owned());
        }
    }

    /// Reconnects the saved remote environment when the window opens, through
    /// the same command as the Refresh connection action. A scene capture has
    /// no worker behind its command channel, so a closed channel stays quiet.
    pub fn refresh_connection_on_startup(&mut self) {
        if self.environment_connecting || self.active_environment().is_none() {
            return;
        }
        self.reconnect_attempt = 0;
        self.reconnect_due = None;
        self.send_remote_connect();
    }

    /// Schedules the next automatic reconnect attempt after a remote failure.
    pub fn schedule_reconnect(&mut self) {
        if self.environment_connecting || self.active_environment().is_none() {
            return;
        }
        let Some(delay) = RECONNECT_DELAYS.get(self.reconnect_attempt).copied() else {
            // The ladder is spent. Say so once instead of going quiet with
            // a dead connection; Refresh connection still retries manually.
            let text = match self.active_environment() {
                Some(environment) => format!(
                    "Could not reconnect to {}. Use Refresh connection to try again.",
                    environment.name
                ),
                None => "Could not reconnect. Use Refresh connection to try again.".to_owned(),
            };
            if !self.notices.iter().any(|notice| notice.text == text) {
                self.notices.push(Notice {
                    text,
                    kind: NoticeKind::Error,
                });
            }
            return;
        };
        self.reconnect_attempt += 1;
        self.reconnect_due = Some(std::time::Instant::now() + delay);
    }

    /// Sends the reconnect command for the active environment. Returns
    /// whether the worker accepted the command.
    fn send_remote_connect(&mut self) -> bool {
        let Some(target) = self
            .active_environment()
            .map(|environment| environment.name.clone())
        else {
            return false;
        };
        self.settings.environment_error = None;
        self.environment_connecting = true;
        self.environment_connecting_target = Some(target.clone());
        if self
            .cmds
            .send(Cmd::SelectEnvironment(Some(target)))
            .is_err()
        {
            self.environment_connecting = false;
            self.environment_connecting_target = None;
            self.settings.environment_error = Some("The agent connection is closed.".to_owned());
            return false;
        }
        true
    }

    /// Sends a due automatic reconnect attempt. Returns the time to wait
    /// until the next attempt, if one is scheduled.
    pub fn poll_reconnect(&mut self, now: std::time::Instant) -> Option<std::time::Duration> {
        let due = self.reconnect_due?;
        if now < due {
            return Some(due - now);
        }
        self.reconnect_due = None;
        if self.environment_connecting || self.active_environment().is_none() {
            return None;
        }
        self.send_remote_connect();
        None
    }

    /// Clears the automatic retry ladder after the connection comes back.
    pub fn cancel_reconnect(&mut self) {
        self.reconnect_attempt = 0;
        self.reconnect_due = None;
    }

    /// The sidebar name for a session: its saved custom name, else the
    /// title the agent reports.
    pub fn session_title<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        self.prefs
            .session_titles
            .get(key)
            .map(String::as_str)
            .unwrap_or(fallback)
    }

    /// Opens the inline rename field over a sidebar session with the
    /// cursor in it and its current name selected.
    pub fn begin_session_rename(&mut self, key: &str, current: &str, default_title: &str) {
        self.session_menu = None;
        let mut edit = TextEdit::default();
        edit.replace_text(current.to_owned());
        edit.focused = true;
        self.renaming_session = Some(RenamingSession {
            key: key.to_owned(),
            default_title: default_title.to_owned(),
            edit,
        });
    }

    /// Saves the typed sidebar name. An empty name, or the session's own
    /// generated title, clears the custom name.
    pub fn commit_session_rename(&mut self) {
        let Some(rename) = self.renaming_session.take() else {
            return;
        };
        let title = rename
            .edit
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let next = (!title.is_empty() && title != rename.default_title).then_some(title);
        let previous = self.prefs.session_titles.get(&rename.key).cloned();
        if previous == next {
            return;
        }
        match next {
            Some(title) => {
                self.prefs.session_titles.insert(rename.key, title);
            }
            None => {
                self.prefs.session_titles.remove(&rename.key);
            }
        }
        crate::save_ui_prefs(self);
    }

    /// Closes the inline rename field without saving the edit.
    pub fn cancel_session_rename(&mut self) {
        self.renaming_session = None;
    }

    /// Opens `image` in the full-window preview, fitted.
    pub fn open_image(&mut self, image: ViewingImage) {
        self.image_zoom.reset();
        self.viewing = Some(image);
    }

    /// Closes the image preview.
    pub fn close_image(&mut self) {
        self.viewing = None;
    }

    /// True when the session group for `key` is folded in the sidebar.
    pub fn workspace_collapsed(&self, key: &str) -> bool {
        self.prefs
            .collapsed_workspaces
            .iter()
            .any(|entry| entry == key)
    }

    /// Folds or unfolds one workspace's session group and saves the
    /// choice with the other UI preferences.
    pub fn toggle_workspace_collapsed(&mut self, key: &str) {
        if let Some(index) = self
            .prefs
            .collapsed_workspaces
            .iter()
            .position(|entry| entry == key)
        {
            self.prefs.collapsed_workspaces.remove(index);
        } else {
            self.prefs.collapsed_workspaces.push(key.to_owned());
        }
        crate::save_ui_prefs(self);
    }

    /// Unfolds one workspace's group and records the choice.
    pub fn expand_workspace(&mut self, key: &str) {
        if let Some(index) = self
            .prefs
            .collapsed_workspaces
            .iter()
            .position(|entry| entry == key)
        {
            self.prefs.collapsed_workspaces.remove(index);
            crate::save_ui_prefs(self);
        }
    }

    /// Whether the sidebar shows the sessions older than a workspace's
    /// default window.
    pub fn older_sessions_shown(&self, key: &str) -> bool {
        self.prefs
            .show_older_workspaces
            .iter()
            .any(|entry| entry == key)
    }

    /// Reveals or hides one workspace's older sessions and records the choice.
    pub fn toggle_older_sessions(&mut self, key: &str) {
        if let Some(index) = self
            .prefs
            .show_older_workspaces
            .iter()
            .position(|entry| entry == key)
        {
            self.prefs.show_older_workspaces.remove(index);
        } else {
            self.prefs.show_older_workspaces.push(key.to_owned());
        }
        crate::save_ui_prefs(self);
    }

    /// Whether the sidebar files session `key` behind its workspace's
    /// older sessions, whatever its save date.
    pub fn session_archived(&self, key: &str) -> bool {
        self.prefs
            .archived_sessions
            .iter()
            .any(|entry| entry == key)
    }

    /// Files one session behind its workspace's older sessions and saves
    /// the choice with the other UI preferences.
    pub fn archive_session(&mut self, key: &str) {
        if self.session_archived(key) {
            return;
        }
        self.prefs.archived_sessions.push(key.to_owned());
        crate::save_ui_prefs(self);
    }

    /// Returns a filed session to the sidebar's default window and saves
    /// the choice with the other UI preferences.
    pub fn unarchive_session(&mut self, key: &str) {
        if let Some(index) = self
            .prefs
            .archived_sessions
            .iter()
            .position(|entry| entry == key)
        {
            self.prefs.archived_sessions.remove(index);
            crate::save_ui_prefs(self);
        }
    }

    /// Switches to another project: opens an already-open session there,
    /// resumes its newest saved session, or leaves the transcript alone
    /// when the project has no sessions yet. The target group unfolds so
    /// its sessions show in the sidebar.
    pub fn open_workspace(&mut self, workspace: &std::path::Path) {
        self.expand_workspace(&workspace.to_string_lossy());
        if self.cfg.workspace == workspace {
            return;
        }
        let rows = self.sidebar_sessions();
        let open = rows.iter().find(|row| {
            row.workspace.as_deref() == Some(workspace)
                && self.is_session_open(&row.path.to_string_lossy())
        });
        let Some(row) = open.or_else(|| {
            rows.iter()
                .find(|row| row.workspace.as_deref() == Some(workspace))
        }) else {
            return;
        };
        let path = row.path.clone();
        let key = path.to_string_lossy().into_owned();
        if self.multi_session && self.is_session_open(&key) {
            crate::switch_to_open_session(self, &key);
        } else if !self.loading_session {
            resume_session(self, key, path);
        }
    }
}

/// Resumes a saved session in the backend. A failed send clears the
/// loading flag so session clicks do not stay wedged forever.
pub(crate) fn resume_session(s: &mut App, key: String, path: std::path::PathBuf) {
    s.loading_session = true;
    s.loading_session_target = Some(key);
    if s.cmds.send(Cmd::Resume(path)).is_err() {
        s.loading_session = false;
        s.loading_session_target = None;
        s.notices.push(Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: NoticeKind::Error,
        });
    }
}

#[cfg(test)]
mod model_picker_tests {
    use super::*;

    #[test]
    fn the_picker_opens_on_favorites_across_all_providers() {
        let mut picker = ModelPicker::default();
        assert!(picker.favorites_only);
        picker.provider = Some("chatgpt".to_owned());
        picker.filter.replace_text("gpt");
        picker.open_favorites();
        assert!(picker.open);
        assert!(picker.favorites_only);
        assert_eq!(picker.provider, None);
        assert!(picker.filter.text.is_empty());
    }

    #[test]
    fn rail_choices_are_mutually_exclusive() {
        let mut picker = ModelPicker {
            provider: Some("chatgpt".to_owned()),
            ..Default::default()
        };
        picker.toggle_favorites();
        assert!(!picker.favorites_only);
        assert_eq!(picker.provider.as_deref(), Some("chatgpt"));

        picker.toggle_favorites();
        assert!(picker.favorites_only);
        assert_eq!(picker.provider, None);

        picker.toggle_provider("chatgpt");
        assert!(!picker.favorites_only);
        assert_eq!(picker.provider.as_deref(), Some("chatgpt"));

        picker.toggle_provider("chatgpt");
        assert_eq!(picker.provider, None);

        picker.toggle_provider("opencode-go");
        picker.toggle_favorites();
        assert!(picker.favorites_only);
        assert_eq!(picker.provider, None);
    }
}

#[cfg(test)]
mod settings_section_tests {
    use super::*;

    #[test]
    fn environments_are_the_first_and_default_settings_section() {
        assert_eq!(SettingsSection::default(), SettingsSection::Environments);
        assert_eq!(
            SettingsSection::ALL.first(),
            Some(&SettingsSection::Environments)
        );
        assert_eq!(SettingsUi::default().section, SettingsSection::Environments);
    }

    #[test]
    fn the_settings_sheet_opens_centered() {
        assert_eq!(SettingsUi::default().pos, [0.0, 0.0]);
    }

    #[test]
    fn the_rail_follows_the_rhema_code_groups() {
        let groups: Vec<_> = SettingsSection::ALL
            .iter()
            .map(|section| (section.group().label(), section.label()))
            .collect();
        assert_eq!(
            groups,
            vec![
                ("Environment", "Environments"),
                ("Session", "Providers"),
                ("Session", "Models"),
                ("Session", "Profiles"),
                ("Capabilities", "Sandbox"),
                ("Capabilities", "Skills"),
                ("Capabilities", "Subagents"),
                ("Capabilities", "MCP"),
                ("Capabilities", "Web search"),
                ("Capabilities", "Decision models"),
                ("Interface", "Appearance"),
                ("System", "About"),
            ]
        );
    }

    #[test]
    fn provider_icons_resolve_for_every_catalog_kind() {
        for entry in PROVIDER_CATALOG {
            assert!(
                std::ptr::eq(provider_icon(entry.kind), entry.icon),
                "{} should use its catalog icon",
                entry.kind
            );
        }
        assert!(std::ptr::eq(
            provider_icon("unknown-kind"),
            &crate::icons::BOT
        ));
    }

    #[test]
    fn instance_namespaces_resolve_to_their_provider_mark() {
        assert!(std::ptr::eq(
            instance_provider_icon("opencode-go").unwrap(),
            &crate::icons::OPENCODE_GO
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("OpenCode Go").unwrap(),
            &crate::icons::OPENCODE_GO
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("opencode-go-backup").unwrap(),
            &crate::icons::OPENCODE_GO
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("mistral-vibe-work").unwrap(),
            &crate::icons::MISTRAL
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("subq").unwrap(),
            &crate::icons::SUBQ
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("fireworks").unwrap(),
            &crate::icons::FIREWORKS
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("fireworks-eu").unwrap(),
            &crate::icons::FIREWORKS
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("qengine").unwrap(),
            &crate::icons::QENGINE
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("qengine-2").unwrap(),
            &crate::icons::QENGINE
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("vercel").unwrap(),
            &crate::icons::VERCEL
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("vercel-eu").unwrap(),
            &crate::icons::VERCEL
        ));
        assert!(std::ptr::eq(
            instance_provider_icon("token-pass").unwrap(),
            &crate::icons::VERCEL
        ));
        assert!(instance_provider_icon("personal").is_none());
    }

    #[test]
    fn subq_is_listed_for_both_api_and_subscription_access() {
        let rows: Vec<_> = PROVIDER_CATALOG
            .iter()
            .filter(|entry| entry.kind == "subq")
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|entry| std::ptr::eq(entry.icon, &crate::icons::SUBQ))
        );
        assert!(
            rows.iter()
                .any(|entry| entry.access == ProviderAccess::Subscription)
        );
        assert!(rows.iter().any(|entry| entry.access == ProviderAccess::Api));
    }

    #[test]
    fn only_openai_and_anthropic_ask_for_a_base_url() {
        assert_eq!(KIND_TAKES_BASE_URL, &["openai", "anthropic"]);
    }

    #[test]
    fn vercel_is_listed_as_an_api_provider() {
        let rows: Vec<_> = PROVIDER_CATALOG
            .iter()
            .filter(|entry| entry.kind == "vercel")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Vercel AI Gateway");
        assert_eq!(rows[0].access, ProviderAccess::Api);
        assert!(std::ptr::eq(rows[0].icon, &crate::icons::VERCEL));
    }

    #[test]
    fn token_pass_is_listed_as_a_subscription() {
        let rows: Vec<_> = PROVIDER_CATALOG
            .iter()
            .filter(|entry| entry.kind == "token-pass")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Vercel Token Pass");
        assert_eq!(rows[0].access, ProviderAccess::Subscription);
        assert!(std::ptr::eq(rows[0].icon, &crate::icons::VERCEL));
    }

    #[test]
    fn fireworks_is_listed_as_an_api_provider() {
        let rows: Vec<_> = PROVIDER_CATALOG
            .iter()
            .filter(|entry| entry.kind == "fireworks")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Fireworks");
        assert_eq!(rows[0].access, ProviderAccess::Api);
        assert!(std::ptr::eq(rows[0].icon, &crate::icons::FIREWORKS));
    }

    #[test]
    fn strata_is_listed_as_a_local_server() {
        let rows: Vec<_> = PROVIDER_CATALOG
            .iter()
            .filter(|entry| entry.kind == "strata")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Strata");
        assert_eq!(rows[0].access, ProviderAccess::Local);
        assert!(std::ptr::eq(rows[0].icon, &crate::icons::STRATA));
    }

    #[test]
    fn qengine_is_listed_as_a_local_server() {
        let rows: Vec<_> = PROVIDER_CATALOG
            .iter()
            .filter(|entry| entry.kind == "qengine")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "QEngine");
        assert_eq!(rows[0].access, ProviderAccess::Local);
        assert!(std::ptr::eq(rows[0].icon, &crate::icons::QENGINE));
    }

    #[test]
    fn local_servers_take_an_optional_key_and_server_url() {
        assert!(provider_is_local_server("llama-cpp"));
        assert!(provider_is_local_server("strata"));
        assert!(provider_is_local_server("qengine"));
        assert!(!provider_is_local_server("openai"));
        assert_eq!(
            local_server_placeholder("llama-cpp"),
            Some("http://localhost:8080")
        );
        assert_eq!(
            local_server_placeholder("strata"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            local_server_placeholder("qengine"),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(local_server_placeholder("openai"), None);
    }

    #[test]
    fn only_chatgpt_and_copilot_use_browser_login() {
        assert!(provider_uses_login("chatgpt"));
        assert!(provider_uses_login("copilot"));
        for kind in ["zai", "mistral-vibe", "opencode", "anthropic", "openai"] {
            assert!(!provider_uses_login(kind), "{kind} keeps its key form");
        }
    }
}
