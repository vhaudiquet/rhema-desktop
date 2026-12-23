//! The config layer: the rhema config document, the profile a
//! workspace runs under, provider instance CRUD, the saved-session
//! cache, and the desktop's own tiny preference file.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rhema_config::Home;
use rhema_config::Profile;
use rhema_config::ProviderInstance;
use rhema_config::SettingsDocument;

/// Which appearance the desktop window paints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Appearance {
    #[default]
    Dark,
    Light,
}

/// The config the app runs under: the discovered home, the loaded
/// document, the profile name this workspace resolves to.
#[derive(Clone)]
pub struct Cfg {
    pub home: Home,
    pub doc: SettingsDocument,
    pub profile_name: String,
    pub workspace: PathBuf,
}

/// Advisory lock held over one desktop-owned JSON/YAML update. The lock
/// file is separate from the data file because the data write uses an
/// atomic rename. The OS drops the lock when the guard closes.
pub struct FileGuard {
    _file: File,
}

fn acquire_file_lock(path: &Path) -> Result<FileGuard> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("cannot create the config directory")?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("cannot open the lock {}", path.display()))?;
    file.lock()
        .with_context(|| format!("cannot lock {}", path.display()))?;
    Ok(FileGuard { _file: file })
}

fn config_lock_path(home: &Home) -> PathBuf {
    home.config.join("config.lock")
}

fn prefs_lock_path(home: &Home) -> PathBuf {
    home.config.join("desktop.json.lock")
}

fn drafts_lock_path(home: &Home) -> PathBuf {
    home.config.join("desktop-drafts.json.lock")
}

impl Cfg {
    /// Boots the config: discovers the home, loads the document, and
    /// picks the profile this workspace last used (the default profile
    /// when none can serve, the TUI's own startup order).
    /// The config without touching the secret store: file reads only,
    /// so the window opens before the keychain can block startup. The
    /// worker reboots with [`Cfg::boot`] and reports the full config.
    pub fn boot_light(workspace: &Path) -> Result<Self> {
        let home = Home::discover().context("cannot discover the rhema config home")?;
        let doc = SettingsDocument::load().context("cannot read the rhema config")?;
        Ok(Cfg {
            home,
            doc,
            profile_name: String::new(),
            workspace: workspace.to_path_buf(),
        })
    }

    pub fn boot(workspace: &Path) -> Result<Self> {
        let home = Home::discover().context("cannot discover the rhema config home")?;
        let doc = SettingsDocument::load().context("cannot read the rhema config")?;
        let secrets = home.secret_store();
        let profile_name = startup_profile(&doc, workspace, Some(secrets.as_ref()));
        Ok(Cfg {
            home,
            doc,
            profile_name,
            workspace: workspace.to_path_buf(),
        })
    }

    /// The profile this session runs under.
    pub fn profile(&self) -> Profile {
        self.doc.settings.effective(Some(&self.profile_name))
    }

    /// Persists the document (the whole file, other consumers' keys
    /// carried through `rest`).
    pub fn save(&self) -> Result<()> {
        let _guard = acquire_file_lock(&config_lock_path(&self.home))?;
        self.save_locked()
    }

    pub(crate) fn save_locked(&self) -> Result<()> {
        SettingsDocument::save_to(&self.home.config_file(), &self.doc)
            .context("cannot save the rhema config")
    }

    /// Acquires the config lock and reloads the latest document so a
    /// command mutates the file other windows already updated instead of
    /// overwriting their changes with this worker's older copy.
    pub fn lock_and_reload(&mut self) -> Result<FileGuard> {
        let guard = acquire_file_lock(&config_lock_path(&self.home))?;
        self.doc = SettingsDocument::load_from(&self.home.config_file())
            .context("cannot read the rhema config")?;
        Ok(guard)
    }

    /// Whether any instance in the document still references `secret_ref`.
    pub fn secret_ref_in_use(&self, secret_ref: &str) -> bool {
        fn walk(value: &serde_json::Value, id: &str) -> bool {
            match value {
                serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
                    (key == "secret_ref" && value.as_str() == Some(id)) || walk(value, id)
                }),
                serde_json::Value::Array(values) => values.iter().any(|value| walk(value, id)),
                _ => false,
            }
        }
        serde_json::to_value(&self.doc).is_ok_and(|doc| walk(&doc, secret_ref))
    }

    /// Every configured profile, sorted by name, with the facts the
    /// Profiles settings page shows.
    pub fn profile_rows(&self) -> Vec<crate::state::ProfileRow> {
        let secrets = self.home.secret_store();
        self.doc
            .settings
            .profiles
            .iter()
            .map(|(name, profile)| crate::state::ProfileRow {
                name: name.clone(),
                provider: profile
                    .provider
                    .clone()
                    .filter(|provider| !provider.trim().is_empty()),
                model: profile
                    .model
                    .clone()
                    .filter(|model| !model.trim().is_empty()),
                usable: profile_can_serve(profile, Some(secrets.as_ref())).is_some(),
            })
            .collect()
    }

    /// Creates an empty profile. Creation never switches the active profile.
    pub fn add_profile(&mut self, name: &str) -> Result<()> {
        let name = name.trim().to_lowercase();
        if name.is_empty() {
            anyhow::bail!("a profile needs a name");
        }
        let _guard = self.lock_and_reload()?;
        if self.doc.settings.profiles.contains_key(&name) {
            anyhow::bail!("a profile named {name} already exists");
        }
        self.doc.settings.profiles.insert(name, Profile::default());
        self.save_locked()
    }

    /// Switches the active profile and remembers it for this workspace,
    /// the same `last_profile_by_workspace` map the terminal writes.
    pub fn select_profile(&mut self, name: &str) -> Result<()> {
        let name = name.trim();
        let _guard = self.lock_and_reload()?;
        if !self.doc.settings.profiles.contains_key(name) {
            anyhow::bail!("no profile named {name}");
        }
        self.profile_name = name.to_owned();
        self.remember_profile(name);
        self.save_locked()
    }

    /// Records the profile this workspace last used. Ancestor lookup
    /// reads the same map at startup.
    fn remember_profile(&mut self, name: &str) {
        let workspace = self.workspace.to_string_lossy().into_owned();
        let entry = self
            .doc
            .rest
            .entry("last_profile_by_workspace".to_owned())
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        if !entry.is_object() {
            *entry = serde_json::Value::Object(serde_json::Map::new());
        }
        if let Some(map) = entry.as_object_mut() {
            map.insert(workspace, serde_json::Value::String(name.to_owned()));
        }
    }

    /// The logged-in provider instances of the running profile, with
    /// which one is active.
    pub fn instance_rows(&self) -> Vec<crate::state::InstanceRow> {
        self.profile()
            .instances
            .iter()
            .map(|(name, instance)| crate::state::InstanceRow {
                name: name.clone(),
                kind: instance.provider.clone(),
                has_key: instance.secret_ref.is_some() || instance.api_key.is_some(),
            })
            .collect()
    }

    /// Adds a provider instance: names it, stores the key in the
    /// secret store, makes it the profile's active provider.
    pub fn add_instance(
        &mut self,
        name: &str,
        kind: &str,
        key: &str,
        base_url: &str,
    ) -> Result<()> {
        let _guard = self.lock_and_reload()?;
        let secrets = self.home.secret_store();
        let mut instance = ProviderInstance {
            provider: kind.to_owned(),
            api_key: None,
            secret_ref: None,
            base_url: (!base_url.trim().is_empty()).then(|| base_url.trim().to_owned()),
            api: None,
            upstream: None,
        };
        // The key goes into the encrypted store when one is given; local
        // servers need none.
        if !key.trim().is_empty() {
            let id = rhema_config::secrets::fresh_id();
            secrets
                .set(&id, key.trim())
                .context("cannot store the API key in the secret store")?;
            instance.secret_ref = Some(id);
        }
        self.doc
            .settings
            .set_for_profile(Some(&self.profile_name), |profile| {
                profile.instances.insert(name.to_owned(), instance);
                profile.provider = Some(kind.to_owned());
                profile.instance = Some(name.to_owned());
            });
        self.save_locked()
    }

    /// Removes an instance from the running profile; clears its secret
    /// after the config save succeeds and only when no instance still uses it.
    pub fn remove_instance(&mut self, name: &str) -> Result<()> {
        let _guard = self.lock_and_reload()?;
        let secrets = self.home.secret_store();
        let mut profile = self.profile();
        let removed_secret = profile
            .remove_instance(name)
            .and_then(|instance| instance.secret_ref);
        self.doc
            .settings
            .set_for_profile(Some(&self.profile_name), |stored| {
                *stored = profile.clone();
            });
        self.save_locked()?;
        if let Some(secret_ref) = removed_secret
            && !self.secret_ref_in_use(&secret_ref)
        {
            let _ = secrets.delete(&secret_ref);
        }
        Ok(())
    }

    #[cfg_attr(not(feature = "embedded"), allow(dead_code))]
    /// Points the profile at an instance's model: the instance and its
    /// kind become active, the model id is stored bare.
    pub fn set_active_model(&mut self, instance: &str, kind: &str, model: &str) -> Result<()> {
        let _guard = self.lock_and_reload()?;
        self.doc
            .settings
            .set_for_profile(Some(&self.profile_name), |profile| {
                profile.instance = Some(instance.to_owned());
                profile.provider = Some(kind.to_owned());
                profile.model = Some(model.to_owned());
            });
        self.save_locked()
    }
}

/// The profile `workspace` last served a turn under: the
/// `last_profile_by_workspace` key the reference terminal writes, its
/// nearest recorded ancestor inheriting, a subfolder's own record
/// winning over the ancestor's.
fn last_profile_in(doc: &SettingsDocument, workspace: &Path) -> Option<String> {
    let map: serde_json::Map<String, serde_json::Value> = doc
        .rest
        .get("last_profile_by_workspace")
        .and_then(|v| v.as_object().cloned())?;
    workspace
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty())
        .find_map(|path| {
            map.get(path.to_string_lossy().as_ref())
                .and_then(|v| v.as_str().map(str::to_owned))
        })
}

/// The profile this workspace runs under: the workspace's last-used
/// profile when it can serve turns, else the default profile when it
/// can, else the first profile that can, else the default name (whose
/// missing credentials open the onboarding). The TUI's own rule.
fn startup_profile(
    doc: &SettingsDocument,
    workspace: &Path,
    secrets: Option<&dyn rhema_config::secrets::SecretStore>,
) -> String {
    let ready = |name: &str| {
        doc.settings
            .profiles
            .get(name)
            .map(|profile| profile_can_serve(profile, secrets).is_some())
            .unwrap_or(false)
    };
    if let Some(last) = last_profile_in(doc, workspace).filter(|n| ready(n)) {
        return last;
    }
    if ready(rhema_config::DEFAULT_PROFILE) {
        return rhema_config::DEFAULT_PROFILE.to_owned();
    }
    doc.settings
        .profiles
        .keys()
        .find(|name| ready(name))
        .cloned()
        .unwrap_or_else(|| rhema_config::DEFAULT_PROFILE.to_owned())
}

/// Whether a profile can serve a turn, and with which kind: the
/// provider kind with a resolvable credential. Mirrors the TUI's
/// `Backend::from_profile`.
pub fn profile_can_serve(
    profile: &Profile,
    secrets: Option<&dyn rhema_config::secrets::SecretStore>,
) -> Option<String> {
    let kind = profile.provider_name()?;
    match kind.as_str() {
        // Local servers need no key; their URL is the instance's, the
        // environment's, or the default.
        "llama-cpp" | "strata" => Some(kind),
        _ => {
            profile.api_key(&kind, secrets)?;
            Some(kind)
        }
    }
}

/// The saved-sessions base: the TUI's own cache
/// (`$XDG_CACHE_HOME/rhema/sessions`), so a session saved here resumes
/// there and the other way around.
#[cfg(any(feature = "embedded", test))]
pub fn sessions_base(home: &Home) -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_CACHE_HOME")
        && !dir.trim().is_empty()
    {
        return Path::new(&dir).join("rhema").join("sessions");
    }
    rhema_config::user_home()
        .map(|user| user.join(".cache").join("rhema").join("sessions"))
        .unwrap_or_else(|_| home.config.join("sessions"))
}

/// A saved session's on-disk facts.
#[cfg(any(feature = "embedded", test))]
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SavedSessionFile {
    pub path: PathBuf,
    pub saved_ms: u64,
    pub title: Option<String>,
    pub workspace: Option<PathBuf>,
}

/// Decodes the workspace directory that owns a saved session file.
#[cfg(feature = "embedded")]
pub(crate) fn session_workspace(path: &Path) -> Option<PathBuf> {
    path.parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .and_then(rhema_session_store_file::decode_workspace)
        .filter(|workspace| workspace.is_absolute())
}

/// Lists the saved sessions, newest first. The store scopes files
/// under per-workspace directories (`FileStore::scoped`), so both
/// levels are read; the file format is the engine's `Session` JSON and
/// the title rides the first user message.
#[cfg(any(feature = "embedded", test))]
pub fn list_sessions(base: &Path) -> Vec<SavedSessionFile> {
    let mut out = Vec::new();
    let Ok(workspaces) = std::fs::read_dir(base) else {
        return out;
    };
    for workspace in workspaces.flatten() {
        let Ok(files) = std::fs::read_dir(workspace.path()) else {
            continue;
        };
        for entry in files.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            // Per-workspace session indexes are not conversations.
            if path.file_name().and_then(|n| n.to_str()) == Some(".index.json") {
                continue;
            }
            let saved_ms = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|age| age.as_millis() as u64)
                .unwrap_or(0);
            let title = read_title(&path);
            #[cfg(feature = "embedded")]
            let workspace = session_workspace(&path);
            #[cfg(not(feature = "embedded"))]
            let workspace = None;
            out.push(SavedSessionFile {
                path,
                saved_ms,
                title,
                workspace,
            });
        }
    }
    out.sort_by_key(|file| std::cmp::Reverse(file.saved_ms));
    out
}

/// Reads a saved session's first user prompt for the picker row.
#[cfg(any(feature = "embedded", test))]
fn read_title(path: &Path) -> Option<String> {
    // Sessions run into the hundreds of megabytes; a full parse at
    // boot cost seconds. Scan the first kilobytes for the first user
    // message's text block instead - the title always sits at the head
    // of the pretty-printed document. A message whose shape does not
    // yield text (tool blocks only, no content array) skips to the
    // next user message rather than ending the scan.
    const PREFIX: usize = 32 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; PREFIX];
    let mut filled = 0;
    while filled < buf.len() {
        match std::io::Read::read(&mut file, &mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => break,
        }
    }
    buf.truncate(filled);
    let hay = String::from_utf8_lossy(&buf);

    let mut from = 0;
    while let Some(role_at) = hay[from..].find("\"role\"") {
        let role = &hay[from + role_at..];
        from += role_at + 6;
        let Some(colon) = role.find(':') else {
            continue;
        };
        if !role[colon + 1..].trim_start().starts_with("\"user\"") {
            continue;
        }
        let Some(content_at) = role.find("\"content\"") else {
            continue;
        };
        let body = &role[content_at..];
        let Some(bracket) = body.find('[') else {
            continue;
        };
        let after = body[bracket + 1..].trim_start();
        let quoted = if let Some(rest) = after.strip_prefix('"') {
            rest
        } else if after.starts_with('{') {
            let Some(text_at) = after.find("\"Text\"") else {
                continue;
            };
            let rest = &after[text_at..];
            let Some(colon) = rest.find(':') else {
                continue;
            };
            let Some(open) = rest[colon..].find('"') else {
                continue;
            };
            &rest[colon + open + 1..]
        } else {
            continue;
        };
        let title = json_string_head(quoted);
        if title.trim().is_empty() {
            continue;
        }
        return Some(title);
    }
    None
}

/// Reads a JSON-escaped string up to its closing quote, capped at a
/// title's worth of characters.
#[cfg(any(feature = "embedded", test))]
fn json_string_head(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\n' => break,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                }
                Some(other) => out.push(other),
                None => break,
            },
            other if other.is_control() => break,
            other => {
                if out.len() > 4096 {
                    break;
                }
                out.push(other);
            }
        }
    }
    // Titles are single-line: fold the prompt's hard breaks into
    // spaces so the sidebar's truncate sees one line of text.
    let flat = out.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(400).collect()
}

/// The desktop's own preferences, beside the shared config: things the
/// terminal has no use for.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, Default)]
pub struct Prefs {
    #[serde(default)]
    pub appearance: Option<Appearance>,
    #[serde(default)]
    pub sidebar_open: Option<bool>,
    /// Workspace keys whose session groups are collapsed in the sidebar.
    #[serde(default)]
    pub collapsed_workspaces: Vec<String>,
    /// Workspace keys whose older sessions the sidebar shows.
    #[serde(default)]
    pub show_older_workspaces: Vec<String>,
    #[serde(default)]
    pub window_size: Option<(f32, f32)>,
    /// Family for user and model message text (None = the UI face).
    #[serde(default)]
    pub content_font: Option<String>,
    /// Message text size in px (None = the UI body size).
    #[serde(default)]
    pub content_size: Option<f32>,
    /// Saved SSH environments. Secrets remain in SSH's own stores.
    #[serde(default)]
    pub environments: Vec<crate::remote::RemoteEnvironment>,
    /// None selects this machine. A name selects a saved environment.
    #[serde(default)]
    pub active_environment: Option<String>,
    /// Qualified model choices by environment scope. The local machine has
    /// its own key, which cannot collide with an environment name.
    #[serde(default)]
    pub environment_models: BTreeMap<String, String>,
    /// Stable `ext_agent_host_id` sent on every ChatGPT sign-in.
    #[serde(default)]
    pub chatgpt_host_id: Option<String>,
    /// Qualified model picks starred in the model picker.
    #[serde(default)]
    pub favorite_models: Vec<String>,
    /// Custom sidebar names for saved sessions, keyed by session path.
    #[serde(default)]
    pub session_titles: BTreeMap<String, String>,
}

const LOCAL_MODEL_SCOPE: &str = "local";

/// The preference-map key for an environment. Prefixes keep the local key
/// distinct from every valid environment name.
pub fn model_scope(active_environment: Option<&str>) -> String {
    match active_environment {
        Some(name) => format!("environment:{name}"),
        None => LOCAL_MODEL_SCOPE.to_owned(),
    }
}

/// The model saved for the currently selected environment.
pub fn scoped_model(prefs: &Prefs) -> Option<&str> {
    prefs
        .environment_models
        .get(&model_scope(prefs.active_environment.as_deref()))
        .map(String::as_str)
}

/// One session's unsent composer content as saved on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedDraft {
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<SavedDraftImage>,
}

/// One pending composer attachment as saved on disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedDraftImage {
    pub name: String,
    pub media: rhema_core::message::ImageMediaType,
    pub b64: String,
}

/// Reads the prefs file; missing or unreadable is default.
pub fn load_prefs(home: &Home) -> Prefs {
    let path = prefs_file(home);
    std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .map(sanitize_prefs)
        .unwrap_or_default()
}

/// Reads the saved session drafts; missing or unreadable is empty.
pub fn load_drafts(home: &Home) -> BTreeMap<String, SavedDraft> {
    let path = drafts_file(home);
    std::fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

/// Moves a saved model when its environment is renamed.
pub fn rename_model_scope(prefs: &mut Prefs, original_name: &str, new_name: &str) {
    if original_name == new_name {
        return;
    }
    let old_scope = model_scope(Some(original_name));
    let new_scope = model_scope(Some(new_name));
    if let Some(model) = prefs.environment_models.remove(&old_scope) {
        prefs.environment_models.insert(new_scope, model);
    }
}

/// Drops saved models whose environments no longer exist.
pub fn retain_model_scopes(prefs: &mut Prefs) {
    prefs.environment_models.retain(|scope, _| {
        scope == LOCAL_MODEL_SCOPE
            || scope.strip_prefix("environment:").is_some_and(|name| {
                prefs
                    .environments
                    .iter()
                    .any(|environment| environment.name == name)
            })
    });
}

/// A removed or hand-edited environment must not leave the worker trying
/// to attach to a target the UI cannot display.
fn sanitize_prefs(mut prefs: Prefs) -> Prefs {
    retain_model_scopes(&mut prefs);
    prefs
        .session_titles
        .retain(|_, title| !title.trim().is_empty());
    if prefs.active_environment.as_ref().is_some_and(|active| {
        !prefs
            .environments
            .iter()
            .any(|environment| &environment.name == active)
    }) {
        prefs.active_environment = None;
    }
    prefs
}

/// Persists the prefs; best effort. The lock serializes windows and the
/// atomic rename keeps readers from seeing partial JSON.
pub fn save_prefs(home: &Home, prefs: &Prefs) {
    let Ok(_guard) = acquire_file_lock(&prefs_lock_path(home)) else {
        return;
    };
    write_json_file(&prefs_file(home), prefs);
}

/// Merges the fields this process changed between `before` and `after`
/// into the latest on-disk preferences, under the preferences lock. A
/// second window therefore keeps the fields it changed while this one
/// updated different fields or map entries.
pub fn merge_prefs(home: &Home, before: &Prefs, after: &Prefs) -> Prefs {
    let Ok(_guard) = acquire_file_lock(&prefs_lock_path(home)) else {
        return after.clone();
    };
    let mut disk = load_prefs(home);
    if before.appearance != after.appearance {
        disk.appearance = after.appearance;
    }
    if before.sidebar_open != after.sidebar_open {
        disk.sidebar_open = after.sidebar_open;
    }
    if before.collapsed_workspaces != after.collapsed_workspaces {
        disk.collapsed_workspaces = after.collapsed_workspaces.clone();
    }
    if before.show_older_workspaces != after.show_older_workspaces {
        disk.show_older_workspaces = after.show_older_workspaces.clone();
    }
    if before.window_size != after.window_size {
        disk.window_size = after.window_size;
    }
    if before.content_font != after.content_font {
        disk.content_font = after.content_font.clone();
    }
    if before.content_size != after.content_size {
        disk.content_size = after.content_size;
    }
    if before.active_environment != after.active_environment {
        disk.active_environment = after.active_environment.clone();
    }
    if before.chatgpt_host_id != after.chatgpt_host_id {
        disk.chatgpt_host_id = after.chatgpt_host_id.clone();
    }
    if before.favorite_models != after.favorite_models {
        disk.favorite_models = after.favorite_models.clone();
    }
    merge_environments(before, after, &mut disk);
    merge_string_map(
        &before.environment_models,
        &after.environment_models,
        &mut disk.environment_models,
    );
    merge_string_map(
        &before.session_titles,
        &after.session_titles,
        &mut disk.session_titles,
    );
    write_json_file(&prefs_file(home), &disk);
    disk
}

fn merge_environments(before: &Prefs, after: &Prefs, disk: &mut Prefs) {
    if before.environments == after.environments {
        return;
    }
    let previous: BTreeMap<&str, &crate::remote::RemoteEnvironment> = before
        .environments
        .iter()
        .map(|environment| (environment.name.as_str(), environment))
        .collect();
    let current: BTreeMap<&str, &crate::remote::RemoteEnvironment> = after
        .environments
        .iter()
        .map(|environment| (environment.name.as_str(), environment))
        .collect();
    for (name, environment) in &current {
        if previous.get(name) != Some(environment) {
            if let Some(slot) = disk
                .environments
                .iter_mut()
                .find(|stored| stored.name == *name)
            {
                *slot = (*environment).clone();
            } else {
                disk.environments.push((*environment).clone());
            }
        }
    }
    for name in previous.keys().filter(|name| !current.contains_key(*name)) {
        disk.environments.retain(|stored| stored.name != *name);
    }
}

fn merge_string_map(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    disk: &mut BTreeMap<String, String>,
) {
    for (key, value) in after {
        if before.get(key) != Some(value) {
            disk.insert(key.clone(), value.clone());
        }
    }
    for key in before.keys() {
        if !after.contains_key(key) {
            disk.remove(key);
        }
    }
}

/// Persists the session drafts; best effort and atomic like the prefs.
pub fn save_drafts(home: &Home, drafts: &BTreeMap<String, SavedDraft>) {
    let Ok(_guard) = acquire_file_lock(&drafts_lock_path(home)) else {
        return;
    };
    write_json_file(&drafts_file(home), drafts);
}

/// Merges this window's draft changes into the latest on-disk drafts
/// under the drafts lock. Cleared drafts are removed only when no other
/// window has since written a newer value for the same id.
pub fn merge_drafts(
    home: &Home,
    before: &BTreeMap<String, SavedDraft>,
    after: &BTreeMap<String, SavedDraft>,
) -> BTreeMap<String, SavedDraft> {
    let Ok(_guard) = acquire_file_lock(&drafts_lock_path(home)) else {
        return after.clone();
    };
    let mut disk = load_drafts(home);
    for (id, draft) in after {
        if before.get(id) != Some(draft) {
            disk.insert(id.clone(), draft.clone());
        }
    }
    for (id, draft) in before {
        if !after.contains_key(id) && disk.get(id) == Some(draft) {
            disk.remove(id);
        }
    }
    write_json_file(&drafts_file(home), &disk);
    disk
}

fn write_json_file(path: &Path, value: &impl serde::Serialize) {
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(mut temporary) = tempfile::NamedTempFile::new_in(parent) else {
        return;
    };
    if serde_json::to_writer_pretty(&mut temporary, value).is_err() {
        return;
    }
    let _ = temporary.persist(path);
}

fn prefs_file(home: &Home) -> PathBuf {
    home.config.join("desktop.json")
}

fn drafts_file(home: &Home) -> PathBuf {
    home.config.join("desktop-drafts.json")
}

/// The stored base URL an add-form instance carries, else the profile's
/// own route resolution. Anthropic and Fireworks accept a route override
/// (the add form only shows the field for Anthropic); the config crate's
/// `instance_url` resolves OpenAI, Z.ai, OpenCode, Mistral, SubQ, and
/// llama.cpp in newer releases. Strata's URL travels as the local server
/// URL.
pub fn instance_base_url(profile: &Profile, instance: &ProviderInstance) -> Option<String> {
    if matches!(instance.provider.as_str(), "anthropic" | "fireworks") {
        return instance
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned);
    }
    profile.instance_url(instance)
}

/// The server URL for a local provider kind. `STRATA_URL` or
/// `LLAMA_CPP_URL` wins, then the stored instance URL, then the kind's
/// default.
pub fn local_server_url(
    profile: &Profile,
    kind: &str,
    instance: Option<&ProviderInstance>,
) -> String {
    let (env, default) = if kind == "strata" {
        ("STRATA_URL", "http://127.0.0.1:8080")
    } else {
        ("LLAMA_CPP_URL", "http://localhost:8080")
    };
    let from_env = std::env::var(env)
        .ok()
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty());
    let stored = match instance {
        Some(instance) => instance.base_url.as_deref(),
        None => profile
            .instance_for_provider(kind)
            .and_then(|(_, instance)| instance.base_url.as_deref()),
    };
    let from_instance = stored
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    from_env
        .or(from_instance)
        .unwrap_or_else(|| default.to_owned())
}

/// Allocates the next session checkpoint path for a workspace, the
/// store's own id scheme. The embedded agent checkpoints locally; the
/// ACP agent names its own sessions.
#[cfg(feature = "embedded")]
pub fn next_session_path(base: &Path, workspace: &Path) -> Result<PathBuf> {
    let store = rhema_session_store_file::FileStore::scoped(base, workspace);
    let id = store
        .next_id()
        .map_err(|err| anyhow::anyhow!("cannot allocate a session id: {err}"))?;
    Ok(store.path_for(&id))
}

#[cfg(test)]
mod prefs_tests {
    use super::*;

    fn environment(name: &str) -> crate::remote::RemoteEnvironment {
        crate::remote::RemoteEnvironment {
            name: name.to_owned(),
            host: "dev@example.com".to_owned(),
            ..crate::remote::RemoteEnvironment::empty()
        }
    }

    #[test]
    fn strata_can_serve_without_a_key_and_resolves_its_server_url() {
        let mut profile = Profile {
            provider: Some("strata".to_owned()),
            ..Profile::default()
        };
        assert_eq!(profile_can_serve(&profile, None).as_deref(), Some("strata"));

        let instance = ProviderInstance {
            provider: "strata".to_owned(),
            base_url: Some("  http://127.0.0.1:9000  ".to_owned()),
            ..ProviderInstance::default()
        };
        assert_eq!(
            local_server_url(&profile, "strata", Some(&instance)),
            "http://127.0.0.1:9000"
        );
        profile.instances.insert("Strata".to_owned(), instance);
        assert_eq!(
            local_server_url(&profile, "strata", None),
            "http://127.0.0.1:9000"
        );
        let blank = ProviderInstance {
            provider: "strata".to_owned(),
            base_url: Some("   ".to_owned()),
            ..ProviderInstance::default()
        };
        assert_eq!(
            local_server_url(&profile, "strata", Some(&blank)),
            "http://127.0.0.1:8080"
        );
    }

    #[test]
    fn anthropic_and_fireworks_instances_keep_their_base_url() {
        let profile = Profile::default();
        for (provider, url) in [
            ("anthropic", "https://proxy.example/anthropic"),
            ("fireworks", "https://us.api.fireworks.ai/inference/v1"),
        ] {
            let mut instance = ProviderInstance {
                provider: provider.to_owned(),
                base_url: Some(format!("  {url}  ")),
                ..ProviderInstance::default()
            };
            assert_eq!(instance_base_url(&profile, &instance).as_deref(), Some(url));
            instance.base_url = Some("   ".to_owned());
            assert_eq!(instance_base_url(&profile, &instance), None);
        }
    }

    #[test]
    fn favorites_survive_a_prefs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::under_home(dir.path());
        let prefs = Prefs {
            favorite_models: vec!["zai/glm-5.3".to_owned(), "opencode/kimi-k3".to_owned()],
            ..Prefs::default()
        };
        save_prefs(&home, &prefs);
        assert_eq!(
            load_prefs(&home).favorite_models,
            vec!["zai/glm-5.3".to_owned(), "opencode/kimi-k3".to_owned()]
        );
    }

    #[test]
    fn session_titles_survive_a_prefs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::under_home(dir.path());
        let prefs = Prefs {
            session_titles: BTreeMap::from([(
                "/cache/sessions/ws/one.json".to_owned(),
                "Release checklist".to_owned(),
            )]),
            ..Prefs::default()
        };
        save_prefs(&home, &prefs);
        assert_eq!(
            load_prefs(&home)
                .session_titles
                .get("/cache/sessions/ws/one.json")
                .map(String::as_str),
            Some("Release checklist")
        );
    }

    #[test]
    fn concurrent_profile_creates_merge_instead_of_losing_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let handles: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|name| {
                let root = root.clone();
                std::thread::spawn(move || {
                    let mut cfg = Cfg {
                        home: Home::under_home(&root),
                        doc: SettingsDocument::default(),
                        profile_name: rhema_config::DEFAULT_PROFILE.to_owned(),
                        workspace: root.join("project"),
                    };
                    cfg.add_profile(name).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let cfg = Cfg {
            home: Home::under_home(&root),
            doc: SettingsDocument::default(),
            profile_name: rhema_config::DEFAULT_PROFILE.to_owned(),
            workspace: root.join("project"),
        };
        let saved = SettingsDocument::load_from(&cfg.home.config_file()).unwrap();
        assert!(saved.settings.profiles.contains_key("one"));
        assert!(saved.settings.profiles.contains_key("two"));
    }

    #[test]
    fn pref_and_draft_merges_keep_another_windows_fields() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::under_home(dir.path());
        let base = Prefs::default();
        let mut first = base.clone();
        first.favorite_models.push("openai/gpt".into());
        let mut second = base.clone();
        second.content_font = Some("Inter".into());
        let after_first = merge_prefs(&home, &base, &first);
        assert_eq!(after_first.favorite_models, vec!["openai/gpt".to_owned()]);
        let merged = merge_prefs(&home, &base, &second);
        assert_eq!(merged.favorite_models, vec!["openai/gpt".to_owned()]);
        assert_eq!(merged.content_font.as_deref(), Some("Inter"));

        let empty = BTreeMap::new();
        let mut one = empty.clone();
        one.insert(
            "a".to_owned(),
            SavedDraft {
                text: "one".into(),
                images: Vec::new(),
            },
        );
        let mut two = empty.clone();
        two.insert(
            "b".to_owned(),
            SavedDraft {
                text: "two".into(),
                images: Vec::new(),
            },
        );
        merge_drafts(&home, &empty, &one);
        let merged = merge_drafts(&home, &empty, &two);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged["a"].text, "one");
        assert_eq!(merged["b"].text, "two");
    }

    #[test]
    fn blank_session_titles_are_dropped_on_load() {
        let prefs = Prefs {
            session_titles: BTreeMap::from([("session.json".to_owned(), "   ".to_owned())]),
            ..Prefs::default()
        };
        assert!(sanitize_prefs(prefs).session_titles.is_empty());
    }

    #[test]
    fn a_missing_active_environment_falls_back_to_this_machine() {
        let prefs = Prefs {
            environments: vec![environment("box-1")],
            active_environment: Some("removed".to_owned()),
            ..Prefs::default()
        };
        assert_eq!(sanitize_prefs(prefs).active_environment, None);
    }

    #[test]
    fn model_choices_are_scoped_and_removed_with_their_environment() {
        let local = model_scope(None);
        let remote = model_scope(Some("box-1"));
        let removed = model_scope(Some("removed"));
        let prefs = Prefs {
            environments: vec![environment("box-1")],
            active_environment: Some("box-1".to_owned()),
            environment_models: BTreeMap::from([
                (local.clone(), "local/model".to_owned()),
                (remote.clone(), "remote/model".to_owned()),
                (removed, "removed/model".to_owned()),
            ]),
            ..Prefs::default()
        };

        let sanitized = sanitize_prefs(prefs);
        assert_eq!(scoped_model(&sanitized), Some("remote/model"));
        assert_eq!(
            sanitized.environment_models.get(&local).map(String::as_str),
            Some("local/model")
        );
        assert_eq!(sanitized.environment_models.len(), 2);
    }

    #[test]
    fn a_saved_active_environment_remains_selected() {
        let prefs = Prefs {
            environments: vec![environment("box-1")],
            active_environment: Some("box-1".to_owned()),
            ..Prefs::default()
        };
        assert_eq!(
            sanitize_prefs(prefs).active_environment.as_deref(),
            Some("box-1")
        );
    }

    #[test]
    fn drafts_round_trip_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::under_home(dir.path());
        let drafts = BTreeMap::from([(
            "session-a".to_owned(),
            SavedDraft {
                text: "unsent prompt".to_owned(),
                images: vec![SavedDraftImage {
                    name: "picked.png".to_owned(),
                    media: rhema_core::message::ImageMediaType::Png,
                    b64: "aGVsbG8=".to_owned(),
                }],
            },
        )]);

        save_drafts(&home, &drafts);

        assert_eq!(load_drafts(&home), drafts);
    }
}

#[cfg(test)]
mod title_speed_tests {
    use super::*;

    #[test]
    fn titles_scan_fast_and_match() {
        let base = sessions_base(&Home::discover().unwrap());
        let files = list_sessions(&base);
        let t0 = std::time::Instant::now();
        let mut titled = 0;
        for file in files.iter().take(60) {
            if read_title(&file.path).is_some() {
                titled += 1;
            }
        }
        eprintln!(
            "60 titles scanned in {:?}, {titled} had first-user titles",
            t0.elapsed()
        );
        assert!(t0.elapsed().as_secs() < 2, "title scan must stay fast");
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    fn config_in(root: &Path) -> Cfg {
        Cfg {
            home: Home::under_home(root),
            doc: SettingsDocument::default(),
            profile_name: rhema_config::DEFAULT_PROFILE.to_owned(),
            workspace: root.join("project"),
        }
    }

    #[test]
    fn creating_a_profile_persists_without_switching() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        cfg.add_profile("side").unwrap();
        assert_eq!(cfg.profile_name, "personal");
        assert!(cfg.doc.settings.profiles.contains_key("side"));
        assert!(cfg.add_profile("side").is_err());

        let saved = SettingsDocument::load_from(&cfg.home.config_file()).unwrap();
        assert!(saved.settings.profiles.contains_key("side"));
        assert!(cfg.add_profile("  ").is_err());
        cfg.add_profile("  Extra  ").unwrap();
        assert!(cfg.doc.settings.profiles.contains_key("extra"));
        assert!(cfg.add_profile("EXTRA").is_err());
    }

    #[test]
    fn selecting_a_profile_persists_and_remembers_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        cfg.select_profile("work").unwrap();
        assert_eq!(cfg.profile_name, "work");

        let saved = SettingsDocument::load_from(&cfg.home.config_file()).unwrap();
        assert_eq!(
            last_profile_in(&saved, &cfg.workspace).as_deref(),
            Some("work")
        );
        assert!(cfg.select_profile("missing").is_err());
        assert_eq!(cfg.profile_name, "work");
    }
}
