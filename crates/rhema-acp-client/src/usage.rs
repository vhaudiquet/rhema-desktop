//! Per-instance remaining allowance lookups for the Providers page.
//!
//! The adapters own the endpoints, the figures, and the plan's
//! vocabulary; this module only routes each provider instance kind to
//! the adapter that reports one and normalizes the answer for the wire.

use std::collections::BTreeMap;

use rhema_config::Profile;
use rhema_config::secrets::SecretStore;
use rhema_provider::Allowance;
use rhema_provider_anthropic::AnthropicProvider;
use rhema_provider_copilot::CopilotProvider;
use rhema_provider_mistral::MistralProvider;
use rhema_provider_openai_compatible::{DEEPSEEK_BASE_URL, OpenAiCompatibleProvider};
use rhema_provider_opencode::OpenCodeProvider;
use rhema_provider_openrouter::OpenRouterProvider;
use rhema_provider_vercel::VercelProvider;

use crate::state::ProviderAllowance;

/// One instance whose kind reports remaining usage, with its resolved
/// credential and stored route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageTarget {
    pub name: String,
    pub kind: String,
    pub key: String,
    pub base_url: Option<String>,
}

/// Whether `kind` has an account endpoint to ask. API-key OpenAI,
/// Anthropic, Google, ChatGPT, and Fireworks, and local llama.cpp, Strata,
/// and QEngine servers report no plan or balance. OpenCode reports usage
/// only on its Go route.
pub fn supports_allowance(kind: &str) -> bool {
    matches!(
        kind,
        "openrouter"
            | "copilot"
            | "deepseek"
            | "zai"
            | "mistral"
            | "mistral-vibe"
            | "opencode"
            | "vercel"
            | "token-pass"
    )
}

/// The profile's instances that report remaining usage, each with its
/// key resolved and its stored route trimmed.
pub fn targets(profile: &Profile, secrets: Option<&dyn SecretStore>) -> Vec<UsageTarget> {
    profile
        .instance_entries()
        .into_iter()
        .filter_map(|(name, instance)| {
            if !supports_allowance(&instance.provider) {
                return None;
            }
            let key = profile.instance_api_key(instance, secrets)?;
            let base_url = instance
                .base_url
                .clone()
                .map(|url| url.trim().to_owned())
                .filter(|url| !url.is_empty());
            Some(UsageTarget {
                name: name.to_owned(),
                kind: instance.provider.clone(),
                key,
                base_url,
            })
        })
        .collect()
}

/// Fetches one target's remaining allowance. A provider with no
/// endpoint, or a request that fails, reports nothing; the row simply
/// shows no usage.
pub async fn fetch_one(target: &UsageTarget) -> Option<Allowance> {
    match target.kind.as_str() {
        "openrouter" => {
            let mut provider = OpenRouterProvider::new(target.key.clone());
            if let Some(base_url) = target.base_url.as_deref() {
                provider = provider.with_base_url(base_url);
            }
            provider.allowance().await.ok()
        }
        "copilot" => CopilotProvider::new(target.key.clone())
            .allowance()
            .await
            .ok(),
        "deepseek" => {
            let mut provider =
                OpenAiCompatibleProvider::new(target.key.clone()).with_base_url(DEEPSEEK_BASE_URL);
            if let Some(base_url) = target.base_url.as_deref() {
                provider = provider.with_base_url(base_url);
            }
            provider.balance().await.ok()
        }
        "zai" => {
            let mut provider = AnthropicProvider::zai(target.key.clone());
            if let Some(base_url) = target.base_url.as_deref() {
                provider = provider.with_base_url(base_url);
            }
            provider.allowance().await.ok().flatten()
        }
        "opencode" => {
            let mut provider = OpenCodeProvider::new(target.key.clone());
            if let Some(base_url) = target.base_url.as_deref() {
                provider = provider.with_base_url(base_url);
            }
            provider.allowance().await.ok().flatten()
        }
        "vercel" | "token-pass" => {
            let mut provider = if target.kind == "token-pass" {
                VercelProvider::token_pass(target.key.clone())
            } else {
                VercelProvider::new(target.key.clone())
            };
            if let Some(base_url) = target.base_url.as_deref() {
                provider = provider.with_base_url(base_url);
            }
            provider.allowance().await.ok().flatten()
        }
        "mistral" | "mistral-vibe" => {
            let mut provider = if target.kind == "mistral-vibe" {
                MistralProvider::vibe(target.key.clone())
            } else {
                MistralProvider::new(target.key.clone())
            };
            if let Some(base_url) = target.base_url.as_deref() {
                provider = provider.with_base_url(base_url);
            }
            provider.allowance().await.ok().flatten()
        }
        _ => None,
    }
}

/// Fetches every target concurrently and keeps the ones that reported an
/// allowance.
pub async fn fetch_all(targets: Vec<UsageTarget>) -> BTreeMap<String, ProviderAllowance> {
    let mut pending = tokio::task::JoinSet::new();
    for target in targets {
        pending.spawn(async move {
            let name = target.name.clone();
            (name, fetch_one(&target).await)
        });
    }
    let mut allowances = BTreeMap::new();
    while let Some(joined) = pending.join_next().await {
        let Ok((name, Some(allowance))) = joined else {
            continue;
        };
        if allowance.amount.trim().is_empty() {
            continue;
        }
        allowances.insert(
            name,
            ProviderAllowance {
                amount: allowance.amount,
                kind: allowance.kind,
            },
        );
    }
    allowances
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_config::ProviderInstance;

    fn instance(kind: &str, api_key: Option<&str>, base_url: Option<&str>) -> ProviderInstance {
        ProviderInstance {
            provider: kind.to_owned(),
            api_key: api_key.map(str::to_owned),
            secret_ref: None,
            base_url: base_url.map(str::to_owned),
            api: None,
            upstream: None,
        }
    }

    #[test]
    fn only_allowance_backed_kinds_are_targeted() {
        let profile = Profile {
            instances: BTreeMap::from([
                (
                    "balance".to_owned(),
                    instance("deepseek", Some("sk-key"), None),
                ),
                (
                    "plan".to_owned(),
                    instance(
                        "mistral-vibe",
                        Some("sk-vibe"),
                        Some("  https://api.example/v1  "),
                    ),
                ),
                (
                    "gateway".to_owned(),
                    instance("vercel", Some("vgw-key"), None),
                ),
                (
                    "pass".to_owned(),
                    instance("token-pass", Some("vtp-key"), None),
                ),
                (
                    "plain".to_owned(),
                    instance("anthropic", Some("sk-ant"), None),
                ),
            ]),
            ..Profile::default()
        };

        let targets = targets(&profile, None);
        assert_eq!(targets.len(), 4);
        assert_eq!(targets[0].name, "balance");
        assert_eq!(targets[0].kind, "deepseek");
        assert_eq!(targets[0].base_url, None);
        assert_eq!(targets[1].name, "gateway");
        assert_eq!(targets[1].kind, "vercel");
        assert_eq!(targets[2].name, "pass");
        assert_eq!(targets[2].kind, "token-pass");
        assert_eq!(targets[3].name, "plan");
        assert_eq!(
            targets[3].base_url.as_deref(),
            Some("https://api.example/v1")
        );
        assert!(supports_allowance("openrouter"));
        assert!(supports_allowance("zai"));
        assert!(supports_allowance("opencode"));
        assert!(supports_allowance("vercel"));
        assert!(supports_allowance("token-pass"));
        assert!(!supports_allowance("anthropic"));
        assert!(!supports_allowance("llama-cpp"));
        assert!(!supports_allowance("strata"));
        assert!(!supports_allowance("fireworks"));
        assert!(!supports_allowance("qengine"));
    }
}
