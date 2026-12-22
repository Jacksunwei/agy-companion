//! Sidecar UI operations for the OpenCode Go subscription provider.
//!
//! Kept separate from the multi-provider `save_settings` pipeline: OpenCode Go has a single
//! secret (API key in `auth/opencode-go.json`) and one list setting (`enabled_models`).

use std::sync::Arc;
use std::time::Duration;

use companion_core::{
    ApiKeyPatch, Config, ConfigPatch, OpenCodeGoConfigPatch, OpenCodeGoCredentials,
    OpenCodeGoModelInfo, ProvidersConfigPatch, api_key_hint, opencode_go_catalog,
};
use companion_providers::{OpenCodeGoProvider, OpenCodeGoUsage, ProviderError};
use serde::{Deserialize, Serialize};

use crate::server::CompanionUiServer;

const TEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeGoModelItem {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub training: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_vision: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub thinking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_per_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_per_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_per_m: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeGoStatus {
    pub api_key_configured: bool,
    pub api_key_hint: Option<String>,
    pub enabled_models: Vec<String>,
    pub supported_models: Vec<OpenCodeGoModelItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ls_catalog_refreshed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SaveOpenCodeGoArgs {
    pub api_key: Option<ApiKeyPatch>,
    pub enabled_models: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeGoTestPayload {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<OpenCodeGoUsage>,
}

pub(super) fn model_item_from_info(m: &OpenCodeGoModelInfo) -> OpenCodeGoModelItem {
    OpenCodeGoModelItem {
        id: m.id.clone(),
        display_name: m.display_name.clone(),
        publisher: m.publisher.clone(),
        description: m.description.clone(),
        training: m.training,
        supports_vision: m.supports_vision,
        thinking: m.reasoning_supported,
        context_window: Some(m.context_window),
        input_per_m: m.input_per_m,
        cached_per_m: m.cached_per_m,
        cache_write_per_m: m.cache_write_per_m,
        output_per_m: m.output_per_m,
    }
}

fn status_from(cfg: &Config, creds: Option<&OpenCodeGoCredentials>) -> OpenCodeGoStatus {
    let hint = creds.and_then(|c| api_key_hint(Some(c.api_key.expose())));
    let supported_models = opencode_go_catalog()
        .models
        .iter()
        .map(model_item_from_info)
        .collect();
    OpenCodeGoStatus {
        api_key_configured: hint.is_some(),
        api_key_hint: hint,
        enabled_models: cfg.providers.opencode_go.enabled_models.clone(),
        supported_models,
        ls_catalog_refreshed: false,
    }
}

impl CompanionUiServer {
    pub async fn get_opencode_go_status(&self) -> Result<OpenCodeGoStatus, String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let (cfg, creds) = tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path).map_err(|e| e.to_string())?;
            let creds = auth_store
                .load_opencode_go()
                .map_err(|err| err.to_string())?;
            Ok::<_, String>((cfg, creds))
        })
        .await
        .map_err(|err| format!("opencode go status task failed: {err}"))??;
        // Best effort: refresh in the background so cold-start status checks never stall
        // up to 10 s on upstream catalog fetches; the cached or seed catalog is returned now.
        if let Ok(provider) = OpenCodeGoProvider::from_config_with_credentials(
            &cfg.providers.opencode_go,
            None,
            TEST_TIMEOUT,
        ) {
            tokio::spawn(async move {
                provider.refresh_catalog_if_stale().await;
            });
        }
        Ok(status_from(&cfg, creds.as_ref()))
    }

    pub async fn save_opencode_go(
        &self,
        args: SaveOpenCodeGoArgs,
    ) -> Result<OpenCodeGoStatus, String> {
        let key_op = match args.api_key {
            Some(ApiKeyPatch::Set(raw)) => Some(Some(
                OpenCodeGoCredentials::parse(&raw).map_err(|err| err.to_string())?,
            )),
            Some(ApiKeyPatch::Clear) => Some(None),
            None => None,
        };
        let models_patch = args.enabled_models;
        let key_changed = key_op.is_some();

        let _write_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let status = tokio::task::spawn_blocking(move || {
            // Validate everything before writing anything, then write the key before the
            // config and roll the key back if the config write fails: a failed save never
            // leaves half of the change behind.
            let mut cfg = Config::load_or_default(&config_path).map_err(|e| e.to_string())?;
            let models_changed = models_patch.is_some();
            if let Some(models) = models_patch {
                cfg.apply_patch(ConfigPatch {
                    providers: Some(ProvidersConfigPatch {
                        opencode_go: Some(OpenCodeGoConfigPatch {
                            enabled_models: Some(models),
                            ..OpenCodeGoConfigPatch::default()
                        }),
                        ..ProvidersConfigPatch::default()
                    }),
                    ..ConfigPatch::default()
                })
                .map_err(|e| e.to_string())?;
            }
            // When replacing or clearing the key, allow recovery from a corrupt auth file
            // (symlinks remain rejected fail-closed by save/clear).
            let previous_creds = if key_op.is_some() {
                auth_store.load_opencode_go().ok().flatten()
            } else {
                auth_store
                    .load_opencode_go()
                    .map_err(|err| err.to_string())?
            };
            match &key_op {
                Some(Some(creds)) => auth_store
                    .save_opencode_go(creds)
                    .map_err(|err| err.to_string())?,
                Some(None) => auth_store.clear_opencode_go().map_err(|e| e.to_string())?,
                None => {}
            }
            if models_changed && let Err(err) = cfg.save_secure(&config_path) {
                if key_op.is_some() {
                    let restored = match &previous_creds {
                        Some(prev) => auth_store.save_opencode_go(prev),
                        None => auth_store.clear_opencode_go(),
                    };
                    if let Err(rollback) = restored {
                        tracing::warn!(error = %rollback, "OpenCode Go key rollback failed");
                    }
                }
                return Err(err.to_string());
            }
            let creds = auth_store
                .load_opencode_go()
                .map_err(|err| err.to_string())?;
            Ok(status_from(&cfg, creds.as_ref()))
        })
        .await
        .map_err(|err| format!("save opencode go task failed: {err}"))??;
        if key_changed {
            self.opencode_go_usage_cache.invalidate();
        }
        Ok(status)
    }

    pub async fn test_opencode_go(&self) -> Result<OpenCodeGoTestPayload, String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let (cfg, creds) = tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path).map_err(|e| e.to_string())?;
            let creds = auth_store
                .load_opencode_go()
                .map_err(|err| err.to_string())?;
            Ok::<_, String>((cfg, creds))
        })
        .await
        .map_err(|err| format!("test opencode go task failed: {err}"))??;

        if creds.is_none() {
            self.opencode_go_usage_cache.invalidate();
            return Ok(OpenCodeGoTestPayload {
                ok: false,
                message: "Add an OpenCode Go API key first".to_string(),
                usage: None,
            });
        }
        let provider = OpenCodeGoProvider::from_config_with_credentials(
            &cfg.providers.opencode_go,
            creds,
            TEST_TIMEOUT,
        )
        .map_err(|e| e.to_string())?;
        Ok(match provider.fetch_usage().await {
            Ok(usage) => {
                self.opencode_go_usage_cache.record_success(usage.clone());
                OpenCodeGoTestPayload {
                    ok: true,
                    message: "Connected \u{00b7} OpenCode Go".to_string(),
                    usage: Some(usage),
                }
            }
            Err(err) => {
                match &err {
                    ProviderError::AuthExpired(_) => {
                        self.opencode_go_usage_cache.record_auth_expired();
                    }
                    ProviderError::NotAuthenticated(_) => {
                        self.opencode_go_usage_cache.invalidate();
                    }
                    _ => {
                        self.opencode_go_usage_cache.record_error();
                    }
                }
                OpenCodeGoTestPayload {
                    ok: false,
                    message: err.to_string(),
                    usage: None,
                }
            }
        })
    }
}

#[cfg(test)]
#[path = "opencode_go_tests.rs"]
mod tests;
