//! ChatGPT's rotating OAuth credential needs a store attached to every
//! provider instance: a refresh rotates the token and must be written back
//! to the profile's `secret_ref`, or the next catalog fetch or turn fails
//! with `invalid_grant`.

use std::sync::Arc;

use rhema_config::ProviderInstance;
use rhema_config::secrets::SecretStore;
use rhema_provider_chatgpt::ChatGptCredentialStore;
use rhema_provider_registry::Built;

/// The protected local entry a refreshed ChatGPT credential writes back to:
/// the instance's `secret_ref`.
struct StoredChatGptCredential {
    store: Arc<dyn SecretStore>,
    secret_ref: String,
}

#[async_trait::async_trait]
impl ChatGptCredentialStore for StoredChatGptCredential {
    async fn load(&self) -> Result<Option<String>, String> {
        self.store
            .get(&self.secret_ref)
            .map_err(|err| err.to_string())
    }

    async fn save(&self, credential: String) -> Result<(), String> {
        self.store
            .set(&self.secret_ref, &credential)
            .map_err(|error| error.to_string())
    }

    async fn lock_refresh(&self) -> Result<Box<dyn Send>, String> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store.lock_credentials())
            .await
            .map_err(|err| format!("the credential lock task failed: {err}"))?
            .map_err(|err| err.to_string())
    }
}

/// The store target for one ChatGPT instance, `None` when the credential
/// lives outside the encrypted secret store.
fn store(
    instance: &ProviderInstance,
    secrets: Option<Arc<dyn SecretStore>>,
) -> Option<Arc<dyn ChatGptCredentialStore>> {
    let store = secrets?;
    let secret_ref = instance.secret_ref.clone()?;
    Some(Arc::new(StoredChatGptCredential { store, secret_ref }))
}

/// Builds a kind's providers, attaching the credential store ChatGPT needs.
#[allow(clippy::too_many_arguments)]
pub fn build(
    kind: &str,
    api_key: Option<&str>,
    llama_url: Option<&str>,
    base_url: Option<&str>,
    api: Option<&str>,
    upstream: Option<&serde_json::Value>,
    instance: Option<&ProviderInstance>,
    secrets: Option<Arc<dyn SecretStore>>,
) -> Result<Built, rhema_provider_registry::BuildError> {
    if kind == "chatgpt" {
        let Some(key) = api_key else {
            return Err(rhema_provider_registry::BuildError::MissingKey(
                kind.to_owned(),
            ));
        };
        let store = instance.and_then(|instance| store(instance, secrets));
        return Ok(rhema_provider_registry::build_chatgpt(key, store));
    }
    rhema_provider_registry::build(kind, api_key, llama_url, base_url, api, upstream)
}
