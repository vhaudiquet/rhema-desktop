//! The config layer: the rhema config document, the profile a
//! workspace runs under, provider instance CRUD, the saved-session
//! cache, and the desktop's own tiny preference file.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
pub use rhema_config::Home;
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

    /// The profile's default model as the picker spells it,
    /// `instance/model-id`, when one is configured. The instance is the
    /// normalized namespace ACP model selects use.
    pub fn default_model(&self) -> Option<String> {
        let profile = self.profile();
        let model = profile
            .model
            .as_deref()
            .filter(|model| !model.trim().is_empty())?;
        if let Some(instance) = profile
            .instance
            .as_deref()
            .filter(|instance| !instance.trim().is_empty())
        {
            return Some(format!("{}/{model}", normalize_instance_name(instance)));
        }
        let kind = profile
            .provider_name()
            .filter(|kind| !kind.trim().is_empty())?;
        Some(format!("{kind}/{model}"))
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
        // The added instance becomes the active provider. A model saved
        // for the previous kind cannot resolve on the new one ("ChatGPT/
        // glm-5.3-flash"), so drop it and let the picker offer the new
        // instance's catalog. The same kind keeps its model.
        let previous_kind = self.profile().provider;
        self.doc
            .settings
            .set_for_profile(Some(&self.profile_name), |profile| {
                if previous_kind.as_deref() != Some(kind) {
                    profile.model = None;
                }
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
        let was_active = profile.instance.as_deref() == Some(name);
        let removed_secret = profile
            .remove_instance(name)
            .and_then(|instance| instance.secret_ref);
        // Losing the active instance loses the active provider: its kind
        // and saved model must not outlive it.
        if was_active {
            profile.provider = None;
            profile.model = None;
        }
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

    /// Points the profile at an instance's model: the instance and its
    /// kind become active, the model id is stored bare.
    pub fn set_active_model(&mut self, instance: &str, kind: &str, model: &str) -> Result<()> {
        self.set_default_model(Some(instance), kind, model)
    }

    /// Saves the default model for new sessions. `instance` is the
    /// profile's provider instance name, or `None` for an environment-only
    /// provider configured by kind.
    pub fn set_default_model(
        &mut self,
        instance: Option<&str>,
        kind: &str,
        model: &str,
    ) -> Result<()> {
        let _guard = self.lock_and_reload()?;
        self.doc
            .settings
            .set_for_profile(Some(&self.profile_name), |profile| {
                profile.instance = instance.map(str::to_owned);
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
        "llama-cpp" | "strata" | "qengine" => Some(kind),
        _ => {
            profile.api_key(&kind, secrets)?;
            Some(kind)
        }
    }
}

/// The desktop's own preferences, beside the shared config: things the
/// terminal has no use for.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, Default)]
pub struct Prefs {
    #[serde(default)]
    pub appearance: Option<Appearance>,
    /// The color palette, stored as its config spelling (`rhema`,
    /// `dracula`, ...). `None` follows the shared config's `colors` key
    /// or the default palette.
    #[serde(default)]
    pub colors: Option<String>,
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
    /// Qualified default models by environment scope. The local machine has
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
    /// Session paths the sidebar files behind their workspace's older
    /// sessions, whatever their save date.
    #[serde(default)]
    pub archived_sessions: Vec<String>,
}

const LOCAL_MODEL_SCOPE: &str = "local";

/// The spelling ACP model namespaces use for a profile instance name:
/// trimmed, lowercased, and whitespace runs replaced by one dash.
pub fn normalize_instance_name(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SavedDraftFile>,
    /// The project a temporary new-conversation draft belongs to. Saved
    /// session drafts leave it empty and use their session's workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
}

/// One pending composer attachment as saved on disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedDraftImage {
    pub name: String,
    pub media: rhema_core::message::ImageMediaType,
    pub b64: String,
}

/// One pending composer file as saved on disk: its path only, so a
/// linked video never doubles on disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedDraftFile {
    pub name: String,
    pub path: PathBuf,
    pub mime: String,
    pub size: u64,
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
    if before.colors != after.colors {
        disk.colors = after.colors.clone();
    }
    if before.sidebar_open != after.sidebar_open {
        disk.sidebar_open = after.sidebar_open;
    }
    merge_string_list(
        &before.collapsed_workspaces,
        &after.collapsed_workspaces,
        &mut disk.collapsed_workspaces,
    );
    merge_string_list(
        &before.show_older_workspaces,
        &after.show_older_workspaces,
        &mut disk.show_older_workspaces,
    );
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
    merge_string_list(
        &before.favorite_models,
        &after.favorite_models,
        &mut disk.favorite_models,
    );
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
    merge_string_list(
        &before.archived_sessions,
        &after.archived_sessions,
        &mut disk.archived_sessions,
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
        if previous.get(name) == Some(environment) {
            continue;
        }
        if let Some(slot) = disk
            .environments
            .iter_mut()
            .find(|stored| stored.name == *name)
        {
            if let Some(before) = previous.get(name).copied() {
                merge_environment_fields(slot, before, environment);
            } else {
                *slot = (*environment).clone();
            }
        } else {
            disk.environments.push((*environment).clone());
        }
    }
    for name in previous.keys().filter(|name| !current.contains_key(*name)) {
        let before = previous[name];
        // Deleting a record also removes any metadata the worker learned
        // meanwhile, but never another window's newer UI-field edit.
        let edited_elsewhere = disk
            .environments
            .iter()
            .find(|stored| stored.name == *name)
            .is_some_and(|stored| !environment_ui_equal(stored, before));
        if !edited_elsewhere {
            disk.environments.retain(|stored| stored.name != *name);
        }
    }
}

/// Whether the fields a settings form owns match; learned session/socket
/// metadata is ignored so worker metadata updates do not block deletion.
fn environment_ui_equal(
    stored: &crate::remote::RemoteEnvironment,
    before: &crate::remote::RemoteEnvironment,
) -> bool {
    stored.name == before.name
        && stored.icon == before.icon
        && stored.host == before.host
        && stored.port == before.port
        && stored.identity_file == before.identity_file
}

/// Applies only the fields this window changed. Learned session/socket
/// metadata therefore survives a settings edit made from a stale window.
fn merge_environment_fields(
    disk: &mut crate::remote::RemoteEnvironment,
    before: &crate::remote::RemoteEnvironment,
    after: &crate::remote::RemoteEnvironment,
) {
    if before.name != after.name {
        disk.name = after.name.clone();
    }
    if before.icon != after.icon {
        disk.icon = after.icon.clone();
    }
    if before.host != after.host {
        disk.host = after.host.clone();
    }
    if before.port != after.port {
        disk.port = after.port;
    }
    if before.identity_file != after.identity_file {
        disk.identity_file = after.identity_file.clone();
    }
    if before.session_id != after.session_id {
        disk.session_id = after.session_id.clone();
    }
    if before.socket_path != after.socket_path {
        disk.socket_path = after.socket_path.clone();
    }
}

/// Applies only membership changes this window made to an unordered list.
fn merge_string_list(before: &[String], after: &[String], disk: &mut Vec<String>) {
    for added in after {
        if !before.contains(added) && !disk.contains(added) {
            disk.push(added.clone());
        }
    }
    for removed in before {
        if !after.contains(removed) {
            disk.retain(|entry| entry != removed);
        }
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
        if !after.contains_key(key) && disk.get(key) == before.get(key) {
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
    let result = (|| -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| "the path has no parent directory".to_owned())?;
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(parent).map_err(|err| err.to_string())?;
        serde_json::to_writer_pretty(&mut temporary, value).map_err(|err| err.to_string())?;
        temporary
            .persist(path)
            .map_err(|err| err.error.to_string())?;
        Ok(())
    })();
    if let Err(err) = result {
        eprintln!("rhema-desktop: could not write {}: {err}", path.display());
    }
}

fn prefs_file(home: &Home) -> PathBuf {
    home.config.join("desktop.json")
}

fn drafts_file(home: &Home) -> PathBuf {
    home.config.join("desktop-drafts.json")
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
    fn strata_can_serve_without_a_key() {
        let profile = Profile {
            provider: Some("strata".to_owned()),
            ..Profile::default()
        };
        assert_eq!(profile_can_serve(&profile, None).as_deref(), Some("strata"));
    }

    #[test]
    fn qengine_can_serve_without_a_key() {
        let profile = Profile {
            provider: Some("qengine".to_owned()),
            ..Profile::default()
        };
        assert_eq!(
            profile_can_serve(&profile, None).as_deref(),
            Some("qengine")
        );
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
    fn archived_sessions_survive_a_prefs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::under_home(dir.path());
        let prefs = Prefs {
            archived_sessions: vec!["/cache/sessions/ws/one.json".to_owned()],
            ..Prefs::default()
        };
        save_prefs(&home, &prefs);
        assert_eq!(
            load_prefs(&home).archived_sessions,
            vec!["/cache/sessions/ws/one.json".to_owned()]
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
        second.colors = Some("nord".into());
        let after_first = merge_prefs(&home, &base, &first);
        assert_eq!(after_first.favorite_models, vec!["openai/gpt".to_owned()]);
        let merged = merge_prefs(&home, &base, &second);
        assert_eq!(merged.favorite_models, vec!["openai/gpt".to_owned()]);
        assert_eq!(merged.content_font.as_deref(), Some("Inter"));
        assert_eq!(merged.colors.as_deref(), Some("nord"));

        let empty = BTreeMap::new();
        let mut one = empty.clone();
        one.insert(
            "a".to_owned(),
            SavedDraft {
                text: "one".into(),
                images: Vec::new(),
                files: Vec::new(),
                workspace: None,
            },
        );
        let mut two = empty.clone();
        two.insert(
            "b".to_owned(),
            SavedDraft {
                text: "two".into(),
                images: Vec::new(),
                files: Vec::new(),
                workspace: None,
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
                files: Vec::new(),
                workspace: None,
            },
        )]);

        save_drafts(&home, &drafts);

        assert_eq!(load_drafts(&home), drafts);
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
    fn the_default_model_uses_the_acp_instance_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        let mut profile = Profile::default();
        profile.instances.insert(
            "OpenCode Go".to_owned(),
            ProviderInstance {
                provider: "opencode".to_owned(),
                api_key: Some("test-key".to_owned()),
                secret_ref: None,
                base_url: None,
                api: None,
                upstream: None,
            },
        );
        profile.instance = Some("OpenCode Go".to_owned());
        profile.provider = Some("opencode".to_owned());
        profile.model = Some("kimi-k3".to_owned());
        cfg.doc
            .settings
            .profiles
            .insert(rhema_config::DEFAULT_PROFILE.to_owned(), profile);
        assert_eq!(cfg.default_model().as_deref(), Some("opencode-go/kimi-k3"));
        let env_only = Profile {
            provider: Some("anthropic".to_owned()),
            model: Some("claude-sonnet".to_owned()),
            ..Profile::default()
        };
        cfg.doc
            .settings
            .profiles
            .insert(rhema_config::DEFAULT_PROFILE.to_owned(), env_only);
        assert_eq!(
            cfg.default_model().as_deref(),
            Some("anthropic/claude-sonnet")
        );
    }

    fn instance(kind: &str) -> ProviderInstance {
        ProviderInstance {
            provider: kind.to_owned(),
            api_key: None,
            secret_ref: None,
            base_url: None,
            api: None,
            upstream: None,
        }
    }

    #[test]
    fn adding_an_instance_of_another_kind_drops_the_saved_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        cfg.doc.settings.set_for_profile(None, |profile| {
            profile.instances.insert("GLM".to_owned(), instance("zai"));
            profile.provider = Some("zai".to_owned());
            profile.instance = Some("GLM".to_owned());
            profile.model = Some("glm-5.3-flash".to_owned());
        });
        cfg.save_locked().unwrap();
        cfg.add_instance("ChatGPT", "chatgpt", "", "").unwrap();

        let profile = cfg.profile();
        assert_eq!(profile.instance.as_deref(), Some("ChatGPT"));
        assert_eq!(profile.provider.as_deref(), Some("chatgpt"));
        assert_eq!(
            profile.model, None,
            "the zai model cannot resolve on chatgpt"
        );
        assert!(
            profile.instances.contains_key("GLM"),
            "the old instance stays"
        );
        assert_eq!(cfg.default_model(), None);
    }

    #[test]
    fn adding_an_instance_of_the_same_kind_keeps_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        cfg.doc.settings.set_for_profile(None, |profile| {
            profile.instances.insert("GLM".to_owned(), instance("zai"));
            profile.provider = Some("zai".to_owned());
            profile.instance = Some("GLM".to_owned());
            profile.model = Some("glm-5.3-flash".to_owned());
        });
        cfg.save_locked().unwrap();
        cfg.add_instance("GLM Backup", "zai", "", "").unwrap();

        let profile = cfg.profile();
        assert_eq!(profile.instance.as_deref(), Some("GLM Backup"));
        assert_eq!(profile.model.as_deref(), Some("glm-5.3-flash"));
    }

    #[test]
    fn removing_the_active_instance_drops_its_kind_and_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        cfg.doc.settings.set_for_profile(None, |profile| {
            profile
                .instances
                .insert("ChatGPT".to_owned(), instance("chatgpt"));
            profile.instances.insert("GLM".to_owned(), instance("zai"));
            profile.provider = Some("chatgpt".to_owned());
            profile.instance = Some("ChatGPT".to_owned());
            profile.model = Some("gpt-5.1-codex".to_owned());
        });
        cfg.save_locked().unwrap();
        cfg.remove_instance("ChatGPT").unwrap();

        let profile = cfg.profile();
        assert_eq!(profile.instance, None);
        assert_eq!(profile.provider, None, "the active provider is gone");
        assert_eq!(profile.model, None);
        assert!(profile.instances.contains_key("GLM"));
    }

    #[test]
    fn removing_an_inactive_instance_keeps_the_active_provider() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        cfg.doc.settings.set_for_profile(None, |profile| {
            profile
                .instances
                .insert("ChatGPT".to_owned(), instance("chatgpt"));
            profile.instances.insert("GLM".to_owned(), instance("zai"));
            profile.provider = Some("zai".to_owned());
            profile.instance = Some("GLM".to_owned());
            profile.model = Some("glm-5.3-flash".to_owned());
        });
        cfg.save_locked().unwrap();
        cfg.remove_instance("ChatGPT").unwrap();

        let profile = cfg.profile();
        assert_eq!(profile.instance.as_deref(), Some("GLM"));
        assert_eq!(profile.provider.as_deref(), Some("zai"));
        assert_eq!(profile.model.as_deref(), Some("glm-5.3-flash"));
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
