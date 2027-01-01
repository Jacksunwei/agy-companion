use std::sync::Arc;
use std::time::Duration;

use std::collections::{BTreeMap, HashSet};

use companion_core::{
    Config, CustomEndpointConfig, CustomManualModelConfig, SecretString, WakeDetector,
    find_custom_endpoint_preset, sanitize_model_display_name, validate_custom_endpoint_api_key,
    validate_custom_endpoint_id, validate_custom_model_id, validate_custom_session_id_header,
    validate_trimmed_ascii_field,
};
use companion_providers::{
    discover_custom_endpoint_models, is_deepseek_official_host,
    normalize_custom_openai_base_url_str, test_custom_endpoint_connection,
};

use crate::deepseek_balance::resolve_pollable_deepseek_endpoint;
use crate::server::{CompanionUiServer, LoadedCodexAuth, LoadedConfigAndAuth};
use crate::tools::MAX_TEST_CONNECTION_TIMEOUT_SECS;
use crate::types::{
    ApiKeyPatch, DiscoverCustomModelsArgs, DiscoverCustomModelsResult, SaveCustomEndpointArgs,
    SettingsSnapshot, TestCustomEndpointArgs, TestCustomEndpointResult,
};

enum ValidatedCustomKeyOp {
    Set(SecretString),
    Clear,
}

fn validate_custom_key_patch(
    patch: Option<ApiKeyPatch>,
) -> Result<Option<ValidatedCustomKeyOp>, String> {
    match patch {
        Some(ApiKeyPatch::Set(raw)) => {
            let clean = validate_custom_endpoint_api_key(&raw).map_err(|err| err.to_string())?;
            Ok(Some(ValidatedCustomKeyOp::Set(SecretString::new(clean))))
        }
        Some(ApiKeyPatch::Clear) => Ok(Some(ValidatedCustomKeyOp::Clear)),
        None => Ok(None),
    }
}

fn restore_custom_endpoint_key(
    auth_store: &dyn companion_core::AuthStore,
    endpoint_id: &str,
    prior_key: Option<SecretString>,
) {
    let res = match prior_key {
        Some(secret) => auth_store.set_custom_endpoint_api_key(endpoint_id, secret),
        None => auth_store.remove_custom_endpoint_api_key(endpoint_id),
    };
    if let Err(err) = res {
        tracing::warn!(
            endpoint_id,
            error = %err,
            "failed to roll back custom endpoint API key after config save failure"
        );
    }
}

impl CompanionUiServer {
    pub async fn save_custom_endpoint(
        &self,
        args: SaveCustomEndpointArgs,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        let clean_id = validate_custom_endpoint_id(&args.id).map_err(|err| err.to_string())?;
        if args.name.chars().any(char::is_control) {
            return Err("custom_endpoints.name must not contain control characters".to_string());
        }
        let clean_name = args.name.trim().to_string();

        let trimmed_base_url =
            validate_trimmed_ascii_field(&args.base_url, "custom_endpoints.base_url")
                .map_err(|err| err.to_string())?;
        let normalized_base_url = normalize_custom_openai_base_url_str(&trimmed_base_url)
            .map_err(|err| err.to_string())?;

        let preset = args
            .preset
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        if let Some(ref preset_id) = preset
            && find_custom_endpoint_preset(preset_id).is_none()
        {
            return Err(format!("unknown custom endpoint preset '{preset_id}'"));
        }

        let mut clean_enabled_models = Vec::with_capacity(args.enabled_models.len());
        for raw_model in args.enabled_models {
            clean_enabled_models
                .push(validate_custom_model_id(&raw_model).map_err(|err| err.to_string())?);
        }

        let mut clean_manual_models = Vec::with_capacity(args.manual_models.len());
        for manual in args.manual_models {
            let clean_model_id =
                validate_custom_model_id(&manual.id).map_err(|err| err.to_string())?;
            if let Some(ref raw_display) = manual.display_name
                && raw_display.chars().any(char::is_control)
            {
                return Err(
                    "custom_endpoints.manual_models.display_name must not contain control characters"
                        .to_string(),
                );
            }
            let display_name = manual
                .display_name
                .as_deref()
                .and_then(sanitize_model_display_name);
            clean_manual_models.push(CustomManualModelConfig {
                id: clean_model_id,
                display_name,
            });
        }

        let allowed_ids: HashSet<&str> = clean_enabled_models
            .iter()
            .map(String::as_str)
            .chain(clean_manual_models.iter().map(|m| m.id.as_str()))
            .collect();
        let mut clean_metadata = BTreeMap::new();
        for (raw_model_id, mut meta) in args.model_metadata {
            let clean_model_id =
                validate_custom_model_id(&raw_model_id).map_err(|err| err.to_string())?;
            if !allowed_ids.contains(clean_model_id.as_str()) {
                continue;
            }
            if let Some(ref raw_display) = meta.display_name {
                if raw_display.chars().any(char::is_control) {
                    return Err(
                        "custom_endpoints.model_metadata.display_name must not contain control characters"
                            .to_string(),
                    );
                }
                meta.display_name = sanitize_model_display_name(raw_display);
            }
            meta.context_window = meta.context_window.filter(|&v| v > 0);
            meta.max_output_tokens = meta.max_output_tokens.filter(|&v| v > 0);
            let mut dedup_efforts = Vec::with_capacity(meta.effort_levels.len());
            for eff in meta.effort_levels {
                if !dedup_efforts.contains(&eff) {
                    dedup_efforts.push(eff);
                }
            }
            meta.effort_levels = dedup_efforts;
            meta.default_effort = meta
                .default_effort
                .filter(|d| !meta.effort_levels.is_empty() && meta.effort_levels.contains(d));
            if !meta.is_empty() {
                clean_metadata.insert(clean_model_id, meta);
            }
        }

        let clean_session_id_header = validate_custom_session_id_header(&args.session_id_header)
            .map_err(|err| err.to_string())?;
        let key_op = validate_custom_key_patch(args.api_key)?;

        let endpoint = CustomEndpointConfig {
            id: clean_id.clone(),
            name: clean_name,
            base_url: normalized_base_url,
            enabled: args.enabled,
            preset,
            enabled_models: clean_enabled_models,
            manual_models: clean_manual_models,
            model_metadata: clean_metadata,
            timeout_secs: args.timeout_secs,
            session_id_header: clean_session_id_header,
            capabilities: args.capabilities,
        };
        endpoint.validate().map_err(|err| err.to_string())?;

        let write_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let saved_id = clean_id.clone();
        let save_outcome =
            tokio::task::spawn_blocking(move || -> Result<LoadedConfigAndAuth, String> {
                let mut cfg =
                    Config::load_or_default(&config_path).map_err(|err| err.to_string())?;
                let gemini_creds = auth_store.load_gemini().map_err(|err| err.to_string())?;
                let codex_auth =
                    LoadedCodexAuth::load(auth_store.as_ref()).map_err(|err| err.to_string())?;
                let ollama_creds = auth_store.load_ollama().map_err(|err| err.to_string())?;
                let openrouter_creds = auth_store
                    .load_openrouter()
                    .map_err(|err| err.to_string())?;
                let existing_custom = auth_store
                    .load_custom_endpoints_credentials()
                    .map_err(|err| err.to_string())?;
                let prior_key = existing_custom
                    .as_ref()
                    .and_then(|creds| creds.get(&clean_id).cloned());

                if let Some(slot) = cfg
                    .providers
                    .custom_endpoints
                    .iter_mut()
                    .find(|existing| existing.id == clean_id)
                {
                    if slot.name != endpoint.name {
                        return Err(
                            "custom endpoint name cannot be changed after creation".to_string()
                        );
                    }
                    *slot = endpoint;
                } else {
                    cfg.providers.custom_endpoints.push(endpoint);
                }
                cfg.validate().map_err(|err| err.to_string())?;

                if let Some(ref op) = key_op {
                    match op {
                        ValidatedCustomKeyOp::Set(secret) => auth_store
                            .set_custom_endpoint_api_key(&clean_id, secret.clone())
                            .map_err(|err| err.to_string())?,
                        ValidatedCustomKeyOp::Clear => auth_store
                            .remove_custom_endpoint_api_key(&clean_id)
                            .map_err(|err| err.to_string())?,
                    }
                }

                if let Err(err) = cfg.save_secure(&config_path) {
                    if key_op.is_some() {
                        restore_custom_endpoint_key(auth_store.as_ref(), &clean_id, prior_key);
                    }
                    return Err(err.to_string());
                }

                let custom_endpoints_creds = auth_store
                    .load_custom_endpoints_credentials()
                    .map_err(|err| err.to_string())?;

                Ok(LoadedConfigAndAuth {
                    cfg,
                    gemini_creds,
                    codex_auth,
                    ollama_creds,
                    openrouter_creds,
                    custom_endpoints_creds,
                })
            })
            .await
            .map_err(|err| format!("save_custom_endpoint task failed: {err}"));
        drop(write_guard);

        let loaded = save_outcome??;
        if resolve_pollable_deepseek_endpoint(&loaded.cfg, loaded.custom_endpoints_creds.as_ref())
            .is_some_and(|(ep, _)| ep.id == saved_id)
        {
            self.deepseek_balance.reset_cooldown();
        }
        Ok(self
            .build_snapshot_with_session_full(
                &loaded.cfg,
                loaded.gemini_creds.as_ref(),
                Some(&loaded.codex_auth),
                loaded.ollama_creds.as_ref(),
                loaded.openrouter_creds.as_ref(),
                loaded.custom_endpoints_creds.as_ref(),
                None,
                conversation_id,
            )
            .await)
    }

    pub async fn delete_custom_endpoint(
        &self,
        id: &str,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        let clean_id = validate_custom_endpoint_id(id).map_err(|err| err.to_string())?;

        let write_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let delete_outcome =
            tokio::task::spawn_blocking(move || -> Result<LoadedConfigAndAuth, String> {
                let mut cfg =
                    Config::load_or_default(&config_path).map_err(|err| err.to_string())?;
                let gemini_creds = auth_store.load_gemini().map_err(|err| err.to_string())?;
                let codex_auth =
                    LoadedCodexAuth::load(auth_store.as_ref()).map_err(|err| err.to_string())?;
                let ollama_creds = auth_store.load_ollama().map_err(|err| err.to_string())?;
                let openrouter_creds = auth_store
                    .load_openrouter()
                    .map_err(|err| err.to_string())?;

                let before_len = cfg.providers.custom_endpoints.len();
                cfg.providers
                    .custom_endpoints
                    .retain(|ep| ep.id != clean_id);
                if cfg.providers.custom_endpoints.len() != before_len {
                    cfg.save_secure(&config_path)
                        .map_err(|err| err.to_string())?;
                }

                auth_store
                    .remove_custom_endpoint_api_key(&clean_id)
                    .map_err(|err| err.to_string())?;

                let custom_endpoints_creds = auth_store
                    .load_custom_endpoints_credentials()
                    .map_err(|err| err.to_string())?;

                Ok(LoadedConfigAndAuth {
                    cfg,
                    gemini_creds,
                    codex_auth,
                    ollama_creds,
                    openrouter_creds,
                    custom_endpoints_creds,
                })
            })
            .await
            .map_err(|err| format!("delete_custom_endpoint task failed: {err}"));
        drop(write_guard);

        let loaded = delete_outcome??;
        Ok(self
            .build_snapshot_with_session_full(
                &loaded.cfg,
                loaded.gemini_creds.as_ref(),
                Some(&loaded.codex_auth),
                loaded.ollama_creds.as_ref(),
                loaded.openrouter_creds.as_ref(),
                loaded.custom_endpoints_creds.as_ref(),
                None,
                conversation_id,
            )
            .await)
    }

    async fn resolve_transient_or_stored_custom_key(
        &self,
        id: Option<&str>,
        api_key: Option<ApiKeyPatch>,
    ) -> Result<(String, Option<SecretString>), String> {
        let validated_id = match id {
            Some(raw) => Some(validate_custom_endpoint_id(raw).map_err(|err| err.to_string())?),
            None => None,
        };
        let effective_key = match validate_custom_key_patch(api_key)? {
            Some(ValidatedCustomKeyOp::Set(secret)) => Some(secret),
            Some(ValidatedCustomKeyOp::Clear) => None,
            None => {
                if let Some(ref endpoint_id) = validated_id {
                    let auth_store = Arc::clone(&self.auth_store);
                    let lookup_id = endpoint_id.clone();
                    tokio::task::spawn_blocking(move || {
                        let creds = auth_store
                            .load_custom_endpoints_credentials()
                            .map_err(|err| err.to_string())?;
                        Ok::<_, String>(creds.and_then(|c| c.get(&lookup_id).cloned()))
                    })
                    .await
                    .map_err(|err| format!("custom endpoint key lookup failed: {err}"))??
                } else {
                    None
                }
            }
        };
        let effective_id = validated_id.unwrap_or_else(|| "custom".to_string());
        Ok((effective_id, effective_key))
    }

    fn custom_probe_timeout(&self, timeout_secs: Option<u64>) -> Duration {
        self.options
            .test_connection_timeout_override
            .unwrap_or_else(|| {
                Duration::from_secs(
                    timeout_secs
                        .unwrap_or(MAX_TEST_CONNECTION_TIMEOUT_SECS)
                        .clamp(1, MAX_TEST_CONNECTION_TIMEOUT_SECS),
                )
            })
    }

    pub async fn discover_custom_models(
        &self,
        args: DiscoverCustomModelsArgs,
    ) -> Result<DiscoverCustomModelsResult, String> {
        let trimmed_base_url =
            validate_trimmed_ascii_field(&args.base_url, "custom_endpoints.base_url")
                .map_err(|err| err.to_string())?;
        let (effective_id, effective_key) = self
            .resolve_transient_or_stored_custom_key(args.id.as_deref(), args.api_key)
            .await?;
        let timeout = self.custom_probe_timeout(args.timeout_secs);
        let outcome = discover_custom_endpoint_models(
            &effective_id,
            &trimmed_base_url,
            effective_key.as_ref(),
            timeout,
            Arc::new(WakeDetector::new()),
        )
        .await
        .map_err(|err| err.to_string())?;

        Ok(DiscoverCustomModelsResult {
            supported: outcome.supported,
            normalized_base_url: outcome.normalized_base_url,
            models: outcome.models,
            message: outcome.message,
        })
    }

    pub async fn test_custom_endpoint(
        &self,
        args: TestCustomEndpointArgs,
    ) -> Result<TestCustomEndpointResult, String> {
        let trimmed_base_url =
            validate_trimmed_ascii_field(&args.base_url, "custom_endpoints.base_url")
                .map_err(|err| err.to_string())?;
        let key_patch = args.api_key;
        let (effective_id, effective_key) = self
            .resolve_transient_or_stored_custom_key(args.id.as_deref(), key_patch.clone())
            .await?;
        let timeout = self.custom_probe_timeout(args.timeout_secs);
        let outcome = test_custom_endpoint_connection(
            &effective_id,
            &trimmed_base_url,
            effective_key.as_ref(),
            args.probe_model.as_deref(),
            timeout,
            Arc::new(WakeDetector::new()),
        )
        .await
        .map_err(|err| err.to_string())?;

        if outcome.ok
            && is_deepseek_official_host(&outcome.normalized_base_url)
            && !matches!(key_patch, Some(ApiKeyPatch::Clear))
            && let Ok(loaded) = self.load_config_and_auth_blocking().await
            && let Some((promoted_ep, stored_key)) = resolve_pollable_deepseek_endpoint(
                &loaded.cfg,
                loaded.custom_endpoints_creds.as_ref(),
            )
            && promoted_ep.id == effective_id
            && effective_key
                .as_ref()
                .is_some_and(|tested| tested.expose() == stored_key.expose())
        {
            self.poll_deepseek_balance_force().await;
        }

        Ok(TestCustomEndpointResult {
            ok: outcome.ok,
            discovery_supported: outcome.discovery_supported,
            normalized_base_url: outcome.normalized_base_url,
            latency_ms: outcome.latency_ms,
            models_found: outcome.models_found,
            message: outcome.message,
        })
    }
}
