//! Rune-owned window state. Backend data and events come from the
//! headless backend crate and are re-exported for the existing views.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::mpsc::{Receiver, Sender};

use rune::TextEdit;
use rune_kit::NumberFieldState;

use rhema_desktop_backend::config::Appearance;
pub use rhema_desktop_backend::state::*;

/// One image attached to the next submit, picked in the composer.
#[derive(Debug, Clone)]
pub struct PendingImage {
    pub name: String,
    pub media: rhema_core::message::ImageMediaType,
    pub b64: String,
    pub preview: rune::Pixels,
}

/// The settings sheet's UI state.
#[derive(Debug, Clone)]
pub struct SettingsUi {
    pub section: SettingsSection,
    /// The add-provider form, when open.
    pub add: Option<AddProvider>,
    /// The MCP server form, when open.
    pub mcp_add: Option<AddMcpServer>,
    /// The SSH environment form, when open.
    pub environment_add: Option<AddEnvironment>,
    /// The last environment connection error shown on the page.
    pub environment_error: Option<String>,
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
            environment_add: None,
            environment_error: None,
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
    Environments,
    Mcp,
    Appearance,
    About,
}

impl SettingsSection {
    pub const ALL: &'static [SettingsSection] = &[
        SettingsSection::Providers,
        SettingsSection::Models,
        SettingsSection::Environments,
        SettingsSection::Mcp,
        SettingsSection::Appearance,
        SettingsSection::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SettingsSection::Providers => "Providers",
            SettingsSection::Models => "Models",
            SettingsSection::Environments => "Environments",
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

/// The add-environment dialog's editable fields.
#[derive(Debug, Clone)]
pub struct AddEnvironment {
    pub name: TextEdit,
    pub host: TextEdit,
    pub port: TextEdit,
    pub identity_file: TextEdit,
    pub workspace: TextEdit,
    pub broker_path: TextEdit,
    pub rhema_path: TextEdit,
    pub error: Option<String>,
}

impl Default for AddEnvironment {
    fn default() -> Self {
        let mut broker_path = TextEdit::default();
        broker_path.text = "rhema-broker".to_owned();
        let mut rhema_path = TextEdit::default();
        rhema_path.text = "rhema".to_owned();
        Self {
            name: TextEdit::default(),
            host: TextEdit::default(),
            port: TextEdit::default(),
            identity_file: TextEdit::default(),
            workspace: TextEdit::default(),
            broker_path,
            rhema_path,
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

/// The whole window state. Shared fields are reached through `Deref`;
/// chrome and edit controls remain local to this window.
pub struct App {
    pub backend_state: BackendState,
    pub events: Receiver<UiEvent>,
    pub cmds: Sender<Cmd>,
    pub waker: Waker,
    pub sidebar_open: bool,
    pub appearance: Appearance,
    pub composer: TextEdit,
    pub settings_open: bool,
    pub settings: SettingsUi,
    pub picker: ModelPicker,
    pub window_title: Option<String>,
    pub focused_once: bool,
    pub test_prompt: Option<String>,
    pub pending: Vec<PendingImage>,
    pub images: Option<rune::ImageCache>,
    /// Decoded sent-image previews, keyed by their inline base64 data.
    pub previews: HashMap<String, rune::Pixels>,
}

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
