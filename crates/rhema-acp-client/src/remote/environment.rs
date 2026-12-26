//! The saved remote environment record, its icons and validation.

use super::*;

/// The Lucide names offered by the desktop's environment editor.
pub const ENVIRONMENT_ICONS: &[&str] = &[
    "globe",
    "server",
    "cloud",
    "laptop",
    "hard-drive",
    "pc-case",
    "monitor",
];

/// Icons saved by earlier versions of the environment editor.
pub(crate) const LEGACY_ENVIRONMENT_ICONS: &[&str] = &[
    "square-terminal",
    "code",
    "git-branch",
    "folder-open",
    "cpu",
    "bot",
    "plane",
];
/// The icon used by environments saved before icons were configurable.
pub const DEFAULT_ENVIRONMENT_ICON: &str = "globe";

pub(crate) fn default_environment_icon() -> String {
    DEFAULT_ENVIRONMENT_ICON.to_owned()
}

pub(crate) fn is_default_environment_icon(icon: &str) -> bool {
    icon == DEFAULT_ENVIRONMENT_ICON
}

/// One saved SSH environment. Credentials stay in the user's SSH config,
/// agent, and key files; none are copied into this record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteEnvironment {
    /// The desktop's display name and remote socket's file stem.
    pub name: String,
    /// The Lucide icon shown beside this environment in the title bar.
    #[serde(
        default = "default_environment_icon",
        skip_serializing_if = "is_default_environment_icon"
    )]
    pub icon: String,
    /// An OpenSSH destination or config alias, optionally `user@host`.
    pub host: String,
    /// A port override. None uses the destination's SSH config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// An optional identity file passed to `ssh -i`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<PathBuf>,
    /// The live session to resume on the next attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The absolute remote socket learned from the launcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
}

impl RemoteEnvironment {
    /// A form-ready record with the default icon.
    pub fn empty() -> Self {
        Self {
            name: String::new(),
            icon: default_environment_icon(),
            host: String::new(),
            port: None,
            identity_file: None,
            session_id: None,
            socket_path: None,
        }
    }

    /// Rejects values OpenSSH or the remote shell could misparse.
    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty()
            || !self.name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            })
        {
            bail!(
                "Use lowercase letters, digits, hyphens, or underscores for the environment name."
            );
        }
        if !ENVIRONMENT_ICONS.contains(&self.icon.as_str())
            && !LEGACY_ENVIRONMENT_ICONS.contains(&self.icon.as_str())
        {
            bail!("Choose an icon from the environment editor.");
        }
        if self.host.trim().is_empty()
            || self.host.starts_with('-')
            || self.host.chars().any(char::is_whitespace)
        {
            bail!("Enter an SSH destination such as user@example.com or an SSH config alias.");
        }
        if self.port == Some(0) {
            bail!("The SSH port must be between 1 and 65535.");
        }
        for (label, value) in [
            ("host", self.host.as_str()),
            ("session id", self.session_id.as_deref().unwrap_or_default()),
        ] {
            if value
                .chars()
                .any(|ch| ch == '\0' || ch == '\n' || ch == '\r')
            {
                bail!("The {label} contains an unsupported control character.");
            }
        }
        if let Some(socket) = &self.socket_path
            && (!socket.starts_with('/') || socket.contains([':', '\n', '\r']))
        {
            bail!("The remote socket must be an absolute path without a colon.");
        }
        Ok(())
    }

    /// The remote log the launcher appends to.
    pub fn log_path(&self) -> String {
        format!("$HOME/.cache/rhema/desktop/{}.log", self.name)
    }
}
