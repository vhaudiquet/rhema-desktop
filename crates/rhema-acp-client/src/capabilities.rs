//! The capabilities settings: sandbox, skills, subagents, web search,
//! and decision models. The worker owns the shared config and the
//! secret store; this module reads the active profile into a
//! serializable snapshot for the window and applies one settings
//! change at a time.

use rhema_config::{
    BwrapSettings, DecisionInstance, SandboxInstance, SandboxSettings, WebSearchInstance,
};
use serde::{Deserialize, Serialize};

use crate::config::Cfg;

/// The framework's default subagent cap and the bounds the page's
/// number field clamps to.
pub const DEFAULT_SUBAGENT_JOBS: usize = 4;
pub const MIN_SUBAGENT_JOBS: usize = 1;
pub const MAX_SUBAGENT_JOBS: usize = 32;

/// The sandbox kinds a stored instance may name. `local` is the
/// built-in host choice, never a stored instance.
pub const SANDBOX_INSTANCE_KINDS: &[(&str, &str)] = &[
    ("bwrap", "Bubblewrap"),
    ("docker", "Docker"),
    ("lxd", "LXD"),
    ("ssh", "SSH"),
    ("ecrou", "Ecrou"),
];

/// The built-in sandbox choices, in page order.
pub const SANDBOX_KINDS: &[(&str, &str)] = &[
    ("local", "Local"),
    ("bwrap", "Bubblewrap"),
    ("docker", "Docker"),
    ("lxd", "LXD"),
    ("ssh", "SSH"),
    ("ecrou", "Ecrou"),
];

/// The web search vendors the add dialog offers.
pub const WEBSEARCH_KINDS: &[(&str, &str)] = &[
    ("brave", "Brave"),
    ("exa", "Exa"),
    ("tavily", "Tavily"),
    ("opencode", "OpenCode"),
    ("searxng", "SearXNG"),
];

/// The decision model vendors the add dialog offers.
pub const DECISION_KINDS: &[(&str, &str)] = &[
    ("jev", "Jev"),
    ("clef", "Clef"),
    ("openrouter", "OpenRouter"),
    ("opencode", "OpenCode"),
];

/// The model a decision instance asks when its own model is blank.
pub fn default_decision_model(kind: &str) -> Option<&'static str> {
    match kind {
        "jev" => Some("jev-latest"),
        "clef" => Some("clef"),
        "openrouter" => Some("typesafe/jev-1.14"),
        "opencode" => Some("jev-1.14"),
        _ => None,
    }
}

/// One settings change a window can ask for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Command {
    ToggleSkill {
        name: String,
    },
    SetSubagentJobs {
        jobs: usize,
    },
    SetSubagentModel {
        model: Option<String>,
    },
    SetWebsearchEnabled {
        enabled: bool,
    },
    AddWebsearch {
        name: String,
        kind: String,
        key: String,
        base_url: Option<String>,
    },
    RemoveWebsearch {
        name: String,
    },
    MoveWebsearch {
        name: String,
        up: bool,
    },
    SetDecisionEnabled {
        enabled: bool,
    },
    AddDecision {
        name: String,
        kind: String,
        key: String,
        model: Option<String>,
        account_id: Option<String>,
        base_url: Option<String>,
    },
    RemoveDecision {
        name: String,
    },
    SetDefaultDecision {
        name: String,
    },
    SelectSandboxKind {
        kind: String,
    },
    ActivateSandboxInstance {
        name: String,
    },
    AddSandbox {
        name: String,
        kind: String,
        target: Option<String>,
        vm: Option<bool>,
        host: Option<String>,
        network: Option<bool>,
    },
    RemoveSandbox {
        name: String,
    },
}

/// The active profile's capabilities settings, as the window shows
/// them. Every field has a serde default so older brokers decode.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub profile: String,
    pub sandbox: SandboxPage,
    pub skills: SkillsPage,
    pub subagents: SubagentsPage,
    pub websearch: WebsearchPage,
    pub decision: DecisionPage,
}

impl Snapshot {
    /// Reads the active profile and the shared settings section.
    pub fn from_cfg(cfg: &Cfg) -> Self {
        let profile = cfg.profile();
        let secrets = cfg.home.secret_store();
        let settings = &cfg.doc.settings;
        Self {
            profile: cfg.profile_name.clone(),
            sandbox: sandbox_page(&profile),
            skills: skills_page(cfg, &settings.skills_disabled),
            subagents: SubagentsPage {
                max_running: settings
                    .subagent_jobs
                    .unwrap_or(DEFAULT_SUBAGENT_JOBS)
                    .clamp(MIN_SUBAGENT_JOBS, MAX_SUBAGENT_JOBS),
                configured: settings.subagent_jobs,
                default_max: DEFAULT_SUBAGENT_JOBS,
                min: MIN_SUBAGENT_JOBS,
                max: MAX_SUBAGENT_JOBS,
                model: profile
                    .subagent_model
                    .clone()
                    .map(|model| model.trim().to_owned())
                    .filter(|model| !model.is_empty()),
            },
            websearch: websearch_page(&profile),
            decision: decision_page(&profile, Some(secrets.as_ref())),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxPage {
    /// The stored kind: `local` when unset or blank.
    pub kind: String,
    /// The active stored instance, when one is selected.
    pub active: Option<String>,
    /// The section's own bubblewrap posture.
    pub bwrap_host: Option<String>,
    pub bwrap_network: Option<bool>,
    pub instances: Vec<SandboxRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxRow {
    pub name: String,
    pub kind: String,
    pub target: Option<String>,
    pub vm: bool,
    pub bwrap_host: Option<String>,
    pub bwrap_network: Option<bool>,
    pub active: bool,
}

fn non_blank(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn sandbox_page(profile: &rhema_config::Profile) -> SandboxPage {
    let section = profile.sandbox.as_ref();
    let kind = match non_blank(&section.and_then(|s| s.kind.clone())) {
        Some(kind) if kind == "bubblewrap" => "bwrap".to_owned(),
        Some(kind) => kind,
        None => "local".to_owned(),
    };
    let active = non_blank(&section.and_then(|s| s.active.clone()));
    let bwrap_host = section
        .and_then(|s| s.bwrap.as_ref())
        .and_then(|bwrap| non_blank(&bwrap.host.clone()));
    let bwrap_network = section
        .and_then(|s| s.bwrap.as_ref())
        .and_then(|bwrap| bwrap.network);
    let instances = profile
        .sandbox_instances
        .iter()
        .map(|(name, instance)| SandboxRow {
            name: name.clone(),
            kind: instance.kind.clone(),
            target: non_blank(&instance.target.clone()),
            vm: instance.vm.unwrap_or(false) && instance.kind == "lxd",
            bwrap_host: instance
                .bwrap
                .as_ref()
                .and_then(|bwrap| non_blank(&bwrap.host.clone())),
            bwrap_network: instance.bwrap.as_ref().and_then(|bwrap| bwrap.network),
            active: active.as_deref() == Some(name.as_str()),
        })
        .collect();
    SandboxPage {
        kind,
        active,
        bwrap_host,
        bwrap_network,
        instances,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsPage {
    pub global_dir: Option<String>,
    pub workspace_dir: String,
    pub skills: Vec<SkillRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillRow {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub source: String,
    pub enabled: bool,
}

fn skills_page(cfg: &Cfg, disabled: &std::collections::BTreeSet<String>) -> SkillsPage {
    let global = cfg.home.skills();
    let agents = cfg.home.agents_skills();
    let workspace = cfg.workspace.clone();
    let skills = rhema_skills::discover(Some(&agents), Some(&global), &workspace)
        .into_iter()
        .map(|skill| {
            let source = match skill.tier {
                rhema_skills::SkillTier::Workspace => "workspace",
                rhema_skills::SkillTier::Global => "global",
                rhema_skills::SkillTier::WorkspaceAgents | rhema_skills::SkillTier::HomeAgents => {
                    "agents"
                }
            };
            SkillRow {
                enabled: !disabled.contains(&skill.name),
                name: skill.name,
                description: skill.description,
                license: skill.license,
                source: source.to_owned(),
            }
        })
        .collect();
    SkillsPage {
        global_dir: Some(global.to_string_lossy().into_owned()),
        workspace_dir: rhema_skills::skills_dir(&workspace)
            .to_string_lossy()
            .into_owned(),
        skills,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentsPage {
    pub max_running: usize,
    pub configured: Option<usize>,
    pub default_max: usize,
    pub min: usize,
    pub max: usize,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebsearchPage {
    pub enabled: bool,
    pub instances: Vec<WebsearchRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebsearchRow {
    pub name: String,
    pub kind: String,
    pub ordered: bool,
    pub position: Option<usize>,
}

fn websearch_page(profile: &rhema_config::Profile) -> WebsearchPage {
    let mut instances: Vec<WebsearchRow> = profile
        .websearch_order
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let instance = profile.websearch.get(name)?;
            Some(WebsearchRow {
                name: name.clone(),
                kind: instance.provider.clone(),
                ordered: true,
                position: Some(index + 1),
            })
        })
        .collect();
    for (name, instance) in &profile.websearch {
        if profile.websearch_order.contains(name) {
            continue;
        }
        instances.push(WebsearchRow {
            name: name.clone(),
            kind: instance.provider.clone(),
            ordered: false,
            position: None,
        });
    }
    WebsearchPage {
        enabled: profile.is_websearch_enabled(),
        instances,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecisionPage {
    pub enabled: bool,
    pub instances: Vec<DecisionRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecisionRow {
    pub name: String,
    pub kind: String,
    pub model: String,
    pub base_url: Option<String>,
    pub keyed: bool,
    pub default: bool,
}

fn decision_page(
    profile: &rhema_config::Profile,
    secrets: Option<&dyn rhema_config::secrets::SecretStore>,
) -> DecisionPage {
    let section = profile.decision.as_ref();
    let default = section
        .and_then(rhema_config::DecisionSettings::active_instance)
        .map(|(name, _)| name.to_owned());
    let instances = section
        .map(|section| {
            section
                .instances
                .iter()
                .map(|(name, instance)| DecisionRow {
                    name: name.clone(),
                    kind: instance.provider.clone(),
                    model: non_blank(&instance.model.clone())
                        .or_else(|| default_decision_model(&instance.provider).map(str::to_owned))
                        .unwrap_or_default(),
                    base_url: non_blank(&instance.base_url.clone()),
                    keyed: instance.api_key(secrets).is_some(),
                    default: default.as_deref() == Some(name.as_str()),
                })
                .collect()
        })
        .unwrap_or_default();
    DecisionPage {
        enabled: profile.is_decision_enabled(),
        instances,
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn postures(host: Option<&str>, network: Option<bool>) -> BwrapSettings {
    BwrapSettings {
        host: Some(host.unwrap_or("ro").to_owned()),
        network: Some(network.unwrap_or(true)),
    }
}

/// Applies one change to the active profile and saves the config.
/// Nothing is rebuilt here: the worker decides when the backend
/// restarts.
pub fn apply(cfg: &mut Cfg, command: Command) -> anyhow::Result<()> {
    let _guard = cfg.lock_and_reload()?;
    let secrets = cfg.home.secret_store();
    let profile_name = cfg.profile_name.clone();
    let mut removed_secrets: Vec<String> = Vec::new();
    match command {
        Command::ToggleSkill { name } => {
            let name = name.trim().to_owned();
            if name.is_empty() {
                anyhow::bail!("a skill needs a name");
            }
            if !cfg.doc.settings.skills_disabled.remove(&name) {
                cfg.doc.settings.skills_disabled.insert(name);
            }
        }
        Command::SetSubagentJobs { jobs } => {
            let jobs = jobs.clamp(MIN_SUBAGENT_JOBS, MAX_SUBAGENT_JOBS);
            cfg.doc.settings.subagent_jobs = Some(jobs);
        }
        Command::SetSubagentModel { model } => {
            let model = model
                .map(|model| model.trim().to_owned())
                .filter(|model| !model.is_empty());
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    profile.subagent_model = model;
                });
        }
        Command::SetWebsearchEnabled { enabled } => {
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    profile.websearch_enabled = Some(enabled);
                });
        }
        Command::AddWebsearch {
            name,
            kind,
            key,
            base_url,
        } => {
            let name = name.trim().to_lowercase();
            if !valid_name(&name) {
                anyhow::bail!(
                    "use lowercase letters, digits, hyphens, or underscores for the name"
                );
            }
            if !WEBSEARCH_KINDS.iter().any(|(known, _)| *known == kind) {
                anyhow::bail!("unknown web search provider kind {kind:?}");
            }
            let key = key.trim().to_owned();
            let keyless = kind == "searxng";
            let base_url = base_url
                .map(|url| url.trim().to_owned())
                .filter(|url| !url.is_empty());
            if keyless {
                let Some(url) = base_url.as_deref() else {
                    anyhow::bail!("SearXNG needs a base URL");
                };
                if !is_http_url(url) {
                    anyhow::bail!("enter an http:// or https:// base URL");
                }
            } else if key.is_empty() {
                anyhow::bail!("enter the API key");
            }
            let taken = cfg.profile().websearch.contains_key(&name);
            if taken {
                anyhow::bail!("a provider named {name} already exists");
            }
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    profile.websearch.insert(
                        name.clone(),
                        WebSearchInstance {
                            provider: kind.clone(),
                            api_key: None,
                            secret_ref: None,
                            base_url: keyless.then(|| base_url.clone().unwrap_or_default()),
                        },
                    );
                    if !key.is_empty() {
                        profile.place_websearch_key(&name, &key, Some(secrets.as_ref()));
                    }
                    if !profile.websearch_order.contains(&name) {
                        profile.websearch_order.push(name.clone());
                    }
                });
        }
        Command::RemoveWebsearch { name } => {
            let mut removed = None;
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    removed = profile.websearch.remove(&name);
                    profile.websearch_order.retain(|entry| entry != &name);
                });
            if let Some(removed) = removed
                && let Some(id) = removed.secret_ref
            {
                removed_secrets.push(id);
            }
        }
        Command::MoveWebsearch { name, up } => {
            let mut moved = false;
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    if !profile.websearch.contains_key(&name) {
                        return;
                    }
                    let Some(position) = profile
                        .websearch_order
                        .iter()
                        .position(|entry| entry == &name)
                    else {
                        if up {
                            profile.websearch_order.push(name.clone());
                            moved = true;
                        }
                        return;
                    };
                    let next = if up {
                        position.saturating_sub(1)
                    } else {
                        (position + 1).min(profile.websearch_order.len() - 1)
                    };
                    if next != position {
                        profile.websearch_order.remove(position);
                        profile.websearch_order.insert(next, name.clone());
                        moved = true;
                    }
                });
            if !moved {
                return Ok(());
            }
        }
        Command::SetDecisionEnabled { enabled } => {
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    profile.decision_enabled = Some(enabled);
                });
        }
        Command::AddDecision {
            name,
            kind,
            key,
            model,
            account_id,
            base_url,
        } => {
            let name = name.trim().to_lowercase();
            if !valid_name(&name) {
                anyhow::bail!(
                    "use lowercase letters, digits, hyphens, or underscores for the name"
                );
            }
            if !DECISION_KINDS.iter().any(|(known, _)| *known == kind) {
                anyhow::bail!("unknown decision model kind {kind:?}");
            }
            let key = key.trim().to_owned();
            if key.is_empty() {
                anyhow::bail!("enter the API key");
            }
            let account_id = account_id
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty());
            if kind == "clef"
                && account_id.is_none()
                && !std::env::var("CLOUDFLARE_ACCOUNT_ID")
                    .ok()
                    .is_some_and(|value| !value.trim().is_empty())
            {
                anyhow::bail!("Clef needs a Cloudflare account ID");
            }
            let model = model
                .map(|model| model.trim().to_owned())
                .filter(|model| !model.is_empty());
            let base_url = base_url
                .map(|url| url.trim().to_owned())
                .filter(|url| !url.is_empty());
            let taken = cfg
                .profile()
                .decision
                .as_ref()
                .is_some_and(|section| section.instances.contains_key(&name));
            if taken {
                anyhow::bail!("a decision model named {name} already exists");
            }
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    let section = profile.decision.get_or_insert_with(Default::default);
                    section.instances.insert(
                        name.clone(),
                        DecisionInstance {
                            provider: kind.clone(),
                            api_key: None,
                            secret_ref: None,
                            model,
                            account_id,
                            base_url,
                        },
                    );
                    profile.place_decision_key(&name, &key, Some(secrets.as_ref()));
                });
        }
        Command::RemoveDecision { name } => {
            let mut removed = None;
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    let Some(section) = profile.decision.as_mut() else {
                        return;
                    };
                    removed = section.instances.remove(&name);
                    if section.instance.as_deref() == Some(name.as_str()) {
                        section.instance = None;
                    }
                    if section.instances.is_empty() {
                        profile.decision = None;
                    }
                });
            if let Some(removed) = removed
                && let Some(id) = removed.secret_ref
            {
                removed_secrets.push(id);
            }
        }
        Command::SetDefaultDecision { name } => {
            let exists = cfg
                .profile()
                .decision
                .as_ref()
                .is_some_and(|section| section.instances.contains_key(&name));
            if !exists {
                anyhow::bail!("no decision model named {name}");
            }
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    if let Some(section) = profile.decision.as_mut() {
                        section.instance = Some(name);
                    }
                });
        }
        Command::SelectSandboxKind { kind } => {
            if !SANDBOX_KINDS.iter().any(|(known, _)| *known == kind) {
                anyhow::bail!("unknown sandbox kind {kind:?}");
            }
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    let section = profile.sandbox.get_or_insert_with(SandboxSettings::default);
                    section.kind = Some(kind.clone());
                    section.active = None;
                });
        }
        Command::ActivateSandboxInstance { name } => {
            let instance = cfg
                .profile()
                .sandbox_instances
                .get(&name)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no sandbox instance named {name}"))?;
            if !SANDBOX_KINDS
                .iter()
                .any(|(known, _)| *known == instance.kind)
            {
                anyhow::bail!("the {name} instance's kind is not one rhema runs");
            }
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    let section = profile.sandbox.get_or_insert_with(SandboxSettings::default);
                    section.kind = Some(instance.kind.clone());
                    section.active = Some(name.clone());
                });
        }
        Command::AddSandbox {
            name,
            kind,
            target,
            vm,
            host,
            network,
        } => {
            let name = name.trim().to_lowercase();
            if !valid_name(&name) {
                anyhow::bail!(
                    "use lowercase letters, digits, hyphens, or underscores for the name"
                );
            }
            if !SANDBOX_INSTANCE_KINDS
                .iter()
                .any(|(known, _)| *known == kind)
            {
                anyhow::bail!("unknown sandbox kind {kind:?}");
            }
            if cfg.profile().sandbox_instances.contains_key(&name) {
                anyhow::bail!("a sandbox instance named {name} already exists");
            }
            let target = target
                .map(|target| target.trim().to_owned())
                .filter(|target| !target.is_empty());
            if kind == "ssh" && target.is_none() {
                anyhow::bail!("enter the SSH destination");
            }
            let instance = SandboxInstance {
                kind: kind.clone(),
                target,
                vm: (kind == "lxd" && vm == Some(true)).then_some(true),
                bwrap: (kind == "bwrap").then(|| postures(host.as_deref(), network)),
            };
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    profile.place_sandbox_instance(name.clone(), instance);
                });
        }
        Command::RemoveSandbox { name } => {
            let mut removed = None;
            cfg.doc
                .settings
                .set_for_profile(Some(&profile_name), |profile| {
                    removed = profile.remove_sandbox_instance(&name);
                });
            if removed.is_none() {
                anyhow::bail!("no sandbox instance named {name}");
            }
        }
    }
    cfg.save_locked()?;
    for id in removed_secrets {
        if !cfg.secret_ref_in_use(&id) {
            let _ = secrets.delete(&id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_config::{Home, SettingsDocument};

    fn config_in(root: &std::path::Path) -> Cfg {
        let workspace = root.join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        Cfg {
            home: Home::under_home(root),
            doc: SettingsDocument::default(),
            profile_name: rhema_config::DEFAULT_PROFILE.to_owned(),
            workspace,
        }
    }

    #[test]
    fn websearch_add_moves_and_removes_persist() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        apply(
            &mut cfg,
            Command::AddWebsearch {
                name: "Brave-Work".into(),
                kind: "brave".into(),
                key: "secret".into(),
                base_url: None,
            },
        )
        .unwrap();
        apply(
            &mut cfg,
            Command::AddWebsearch {
                name: "exa".into(),
                kind: "exa".into(),
                key: "key-two".into(),
                base_url: None,
            },
        )
        .unwrap();
        assert!(
            apply(
                &mut cfg,
                Command::AddWebsearch {
                    name: "brave-work".into(),
                    kind: "exa".into(),
                    key: "again".into(),
                    base_url: None,
                }
            )
            .is_err()
        );
        let snapshot = Snapshot::from_cfg(&cfg);
        assert!(snapshot.websearch.enabled);
        let names: Vec<_> = snapshot
            .websearch
            .instances
            .iter()
            .map(|row| (row.name.as_str(), row.position))
            .collect();
        assert_eq!(names, vec![("brave-work", Some(1)), ("exa", Some(2))]);
        assert_eq!(snapshot.websearch.instances[0].kind, "brave");

        apply(
            &mut cfg,
            Command::MoveWebsearch {
                name: "exa".into(),
                up: true,
            },
        )
        .unwrap();
        let snapshot = Snapshot::from_cfg(&cfg);
        assert_eq!(snapshot.websearch.instances[0].name, "exa");
        assert_eq!(snapshot.websearch.instances[1].name, "brave-work");

        apply(&mut cfg, Command::RemoveWebsearch { name: "exa".into() }).unwrap();
        apply(&mut cfg, Command::SetWebsearchEnabled { enabled: false }).unwrap();
        let saved = SettingsDocument::load_from(&cfg.home.config_file()).unwrap();
        let profile = saved.settings.effective(Some("personal"));
        assert!(!profile.websearch.contains_key("exa"));
        assert_eq!(profile.websearch_order, vec!["brave-work".to_owned()]);
        assert!(!profile.is_websearch_enabled());
    }

    #[test]
    fn searxng_needs_a_base_url_and_keyed_kinds_need_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        assert!(
            apply(
                &mut cfg,
                Command::AddWebsearch {
                    name: "local".into(),
                    kind: "searxng".into(),
                    key: String::new(),
                    base_url: Some("localhost:8080".into()),
                }
            )
            .is_err()
        );
        apply(
            &mut cfg,
            Command::AddWebsearch {
                name: "local".into(),
                kind: "searxng".into(),
                key: String::new(),
                base_url: Some("http://localhost:8080".into()),
            },
        )
        .unwrap();
        assert!(
            apply(
                &mut cfg,
                Command::AddWebsearch {
                    name: "brave".into(),
                    kind: "brave".into(),
                    key: "  ".into(),
                    base_url: None,
                }
            )
            .is_err()
        );
    }

    #[test]
    fn decision_instances_default_and_remove_persist() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        apply(
            &mut cfg,
            Command::AddDecision {
                name: "jev-fast".into(),
                kind: "jev".into(),
                key: "typesafe".into(),
                model: None,
                account_id: None,
                base_url: None,
            },
        )
        .unwrap();
        apply(
            &mut cfg,
            Command::AddDecision {
                name: "clef-work".into(),
                kind: "clef".into(),
                key: "token".into(),
                model: Some("clef-flash".into()),
                account_id: Some("account".into()),
                base_url: None,
            },
        )
        .unwrap();
        assert!(
            apply(
                &mut cfg,
                Command::AddDecision {
                    name: "clef-bad".into(),
                    kind: "clef".into(),
                    key: "token".into(),
                    model: None,
                    account_id: None,
                    base_url: None,
                }
            )
            .is_err()
        );
        let snapshot = Snapshot::from_cfg(&cfg);
        assert!(snapshot.decision.enabled);
        assert!(snapshot.decision.instances.iter().all(|row| row.keyed));
        let default = snapshot
            .decision
            .instances
            .iter()
            .find(|row| row.default)
            .unwrap();
        assert_eq!(default.name, "clef-work");
        assert_eq!(default.model, "clef-flash");

        apply(
            &mut cfg,
            Command::SetDefaultDecision {
                name: "jev-fast".into(),
            },
        )
        .unwrap();
        let snapshot = Snapshot::from_cfg(&cfg);
        let jev = snapshot
            .decision
            .instances
            .iter()
            .find(|row| row.name == "jev-fast")
            .unwrap();
        assert!(jev.default);
        assert_eq!(jev.model, "jev-latest");

        apply(&mut cfg, Command::SetDecisionEnabled { enabled: false }).unwrap();
        apply(
            &mut cfg,
            Command::RemoveDecision {
                name: "jev-fast".into(),
            },
        )
        .unwrap();
        let saved = SettingsDocument::load_from(&cfg.home.config_file()).unwrap();
        let profile = saved.settings.effective(Some("personal"));
        let section = profile.decision.as_ref().unwrap();
        assert_eq!(section.instance, None);
        assert!(!section.instances.contains_key("jev-fast"));
        let fallback = Snapshot::from_cfg(&cfg)
            .decision
            .instances
            .into_iter()
            .find(|row| row.default)
            .unwrap();
        assert_eq!(fallback.name, "clef-work");
        assert!(!profile.is_decision_enabled());
    }

    #[test]
    fn sandbox_instances_store_activate_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        apply(
            &mut cfg,
            Command::AddSandbox {
                name: "dev".into(),
                kind: "docker".into(),
                target: Some("container".into()),
                vm: None,
                host: None,
                network: None,
            },
        )
        .unwrap();
        apply(
            &mut cfg,
            Command::AddSandbox {
                name: "light".into(),
                kind: "bwrap".into(),
                target: None,
                vm: None,
                host: Some("none".into()),
                network: Some(false),
            },
        )
        .unwrap();
        assert!(
            apply(
                &mut cfg,
                Command::AddSandbox {
                    name: "bad".into(),
                    kind: "ssh".into(),
                    target: None,
                    vm: None,
                    host: None,
                    network: None,
                }
            )
            .is_err()
        );
        let snapshot = Snapshot::from_cfg(&cfg);
        assert_eq!(snapshot.sandbox.kind, "local");
        assert_eq!(snapshot.sandbox.instances.len(), 2);
        apply(
            &mut cfg,
            Command::ActivateSandboxInstance { name: "dev".into() },
        )
        .unwrap();
        let snapshot = Snapshot::from_cfg(&cfg);
        assert_eq!(snapshot.sandbox.kind, "docker");
        assert_eq!(snapshot.sandbox.active.as_deref(), Some("dev"));
        let light = snapshot
            .sandbox
            .instances
            .iter()
            .find(|row| row.name == "light")
            .unwrap();
        assert_eq!(light.bwrap_host.as_deref(), Some("none"));
        assert_eq!(light.bwrap_network, Some(false));

        apply(&mut cfg, Command::RemoveSandbox { name: "dev".into() }).unwrap();
        let saved = SettingsDocument::load_from(&cfg.home.config_file()).unwrap();
        let profile = saved.settings.effective(Some("personal"));
        assert!(!profile.sandbox_instances.contains_key("dev"));
        assert_eq!(
            profile.sandbox.as_ref().and_then(|s| s.active.clone()),
            None
        );
        apply(
            &mut cfg,
            Command::SelectSandboxKind {
                kind: "local".into(),
            },
        )
        .unwrap();
        let snapshot = Snapshot::from_cfg(&cfg);
        assert_eq!(snapshot.sandbox.kind, "local");
        assert_eq!(snapshot.sandbox.active, None);
    }

    #[test]
    fn skills_and_subagent_settings_persist() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        apply(
            &mut cfg,
            Command::ToggleSkill {
                name: "unslop".into(),
            },
        )
        .unwrap();
        assert!(cfg.doc.settings.skills_disabled.contains("unslop"));
        apply(
            &mut cfg,
            Command::ToggleSkill {
                name: "unslop".into(),
            },
        )
        .unwrap();
        assert!(!cfg.doc.settings.skills_disabled.contains("unslop"));

        apply(&mut cfg, Command::SetSubagentJobs { jobs: 99 }).unwrap();
        assert_eq!(cfg.doc.settings.subagent_jobs, Some(MAX_SUBAGENT_JOBS));
        apply(
            &mut cfg,
            Command::SetSubagentModel {
                model: Some("openai/gpt-5".into()),
            },
        )
        .unwrap();
        let snapshot = Snapshot::from_cfg(&cfg);
        assert_eq!(snapshot.subagents.max_running, MAX_SUBAGENT_JOBS);
        assert_eq!(snapshot.subagents.model.as_deref(), Some("openai/gpt-5"));
        apply(&mut cfg, Command::SetSubagentModel { model: None }).unwrap();
        assert_eq!(Snapshot::from_cfg(&cfg).subagents.model, None);
    }

    #[test]
    fn skill_discovery_lists_files_and_reports_enabled_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config_in(dir.path());
        let folder = cfg.workspace.join(".rhema/skills/review");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\ndescription: Review the diff\n---\nbody\n",
        )
        .unwrap();
        apply(
            &mut cfg,
            Command::ToggleSkill {
                name: "review".into(),
            },
        )
        .unwrap();
        let snapshot = Snapshot::from_cfg(&cfg);
        assert_eq!(snapshot.skills.skills.len(), 1);
        let row = &snapshot.skills.skills[0];
        assert_eq!(row.name, "review");
        assert_eq!(row.description, "Review the diff");
        assert_eq!(row.source, "workspace");
        assert!(!row.enabled);
    }
}
