use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(feature = "sqlite")]
use companion_core::OllamaBalanceSnapshot;
#[cfg(feature = "sqlite")]
use companion_core::codex_quota::CodexQuotaStore;
#[cfg(feature = "sqlite")]
use companion_core::ollama_quota::OllamaQuotaStore;
#[cfg(feature = "sqlite")]
use companion_core::openrouter_quota::OpenRouterQuotaStore;
use companion_core::{
    ApiKey, AuthStore, Config, CoreError, CustomEndpointsCredentials, GeminiCredentials,
    OllamaCredentials, OpenRouterCredentials, SecretString, SessionUsage, UsageRange, UsageSummary,
    WakeDetector, validate_openrouter_api_key, validate_trimmed_ascii_field, validate_upstream_url,
};
use companion_providers::{
    CodexAuth, CodexProvider, DEFAULT_LOCAL_OLLAMA_CATALOG_TTL,
    DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT, GeminiProvider, LocalOllamaCatalogCache,
    OllamaProvider, OpenRouterProvider, ProviderAdapter,
};
#[cfg(feature = "sqlite")]
use companion_providers::{CodexQuotaPublisher, OllamaQuotaError};

use crate::server::{CompanionUiServer, LoadedCodexAuth, LoadedConfigAndAuth};
#[cfg(feature = "sqlite")]
use crate::swr_quota::{SwrQuotaSlot, compute_binding_fingerprint, normalize_binding_base_url};
use crate::types::{
    ApiKeyPatch, GetOllamaLocalModelsArgs, GetOllamaLocalModelsResult, OllamaBalanceStatus,
    SaveSettingsArgs, SettingsSnapshot, SplitSettingsPatch, StartCodexLoginPayload,
    TestConnectionPayload, TestConnectionProvider,
};

pub(crate) const MAX_TEST_CONNECTION_TIMEOUT_SECS: u64 = 15;
#[cfg(feature = "sqlite")]
pub const DEFAULT_OLLAMA_BALANCE_TTL_MS: u64 = 120_000;
#[cfg(feature = "sqlite")]
pub const OLLAMA_TRANSIENT_ERROR_BACKOFF_MS: u64 = 15_000;
#[cfg(feature = "sqlite")]
const MAX_OLLAMA_RETRY_AFTER_MS: u64 = 86_400_000;

#[cfg(feature = "sqlite")]
pub(crate) fn classify_core_error_kind(err: &CoreError) -> &'static str {
    match err {
        CoreError::Fs(fs_err) => match fs_err {
            companion_core::FsError::SymlinkRejected { .. } => "symlink_rejected",
            companion_core::FsError::NotRegularFile { .. } => "not_regular_file",
            companion_core::FsError::ConcurrentModification { .. } => "concurrent_modification",
            companion_core::FsError::NotDirectory { .. } => "not_directory",
            companion_core::FsError::SizeLimitExceeded { .. } => "size_limit_exceeded",
            _ => "fs_error",
        },
        CoreError::UsageDatabase { .. } => "sqlite_error",
        _ => "io_error",
    }
}

pub(crate) fn current_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn restore_gemini_creds(auth_store: &dyn AuthStore, prev: Option<Option<GeminiCredentials>>) {
    if let Some(prev_creds) = prev {
        match prev_creds {
            Some(creds) => {
                let _ = auth_store.save_gemini(&creds);
            }
            None => {
                let _ = auth_store.clear_gemini();
            }
        }
    }
}

fn restore_ollama_creds(auth_store: &dyn AuthStore, prev: Option<Option<OllamaCredentials>>) {
    if let Some(prev_creds) = prev {
        match prev_creds {
            Some(creds) => {
                let _ = auth_store.save_ollama(&creds);
            }
            None => {
                let _ = auth_store.clear_ollama();
            }
        }
    }
}

fn restore_openrouter_creds(
    auth_store: &dyn AuthStore,
    prev: Option<Option<OpenRouterCredentials>>,
) {
    if let Some(prev_creds) = prev {
        match prev_creds {
            Some(creds) => {
                let _ = auth_store.save_openrouter(&creds);
            }
            None => {
                let _ = auth_store.clear_openrouter();
            }
        }
    }
}

#[cfg(feature = "sqlite")]
fn ollama_next_poll_ms(
    observed_at_ms: u64,
    result: &Result<OllamaBalanceSnapshot, OllamaQuotaError>,
) -> u64 {
    match result {
        Ok(_) => observed_at_ms.saturating_add(DEFAULT_OLLAMA_BALANCE_TTL_MS),
        Err(OllamaQuotaError::RateLimited { retry_after_ms, .. }) => {
            let cooldown_ms = retry_after_ms
                .unwrap_or(OLLAMA_TRANSIENT_ERROR_BACKOFF_MS)
                .clamp(OLLAMA_TRANSIENT_ERROR_BACKOFF_MS, MAX_OLLAMA_RETRY_AFTER_MS);
            observed_at_ms.saturating_add(cooldown_ms)
        }
        Err(_) => observed_at_ms.saturating_add(OLLAMA_TRANSIENT_ERROR_BACKOFF_MS),
    }
}

#[cfg(feature = "sqlite")]
fn apply_ollama_outcome_to_l1(
    slot: &SwrQuotaSlot<OllamaBalanceSnapshot>,
    fingerprint: [u8; 32],
    generation: Option<u64>,
    observed_at_ms: u64,
    next_allowed_ms: u64,
    result: &Result<OllamaBalanceSnapshot, OllamaQuotaError>,
    abort_in_flight: bool,
) -> bool {
    match result {
        Ok(snapshot) => slot.apply_success(
            fingerprint,
            generation,
            snapshot.clone(),
            observed_at_ms,
            next_allowed_ms,
        ),
        // Terminal auth error (HTTP 401): clear L1 snapshot and bump generation.
        Err(OllamaQuotaError::NotAuthenticated(msg)) => slot.clear_on_auth_error(
            fingerprint,
            generation,
            observed_at_ms,
            next_allowed_ms,
            msg,
            abort_in_flight,
        ),
        // Transient errors (network/DNS/wake/429/5xx/403/invalid payload): preserve L1 snapshot.
        Err(err) => slot.apply_transient_error(
            fingerprint,
            generation,
            observed_at_ms,
            next_allowed_ms,
            &err.to_string(),
        ),
    }
}

#[cfg(feature = "sqlite")]
fn persist_ollama_balance_outcome(
    config_path: &std::path::Path,
    auth_store: &dyn AuthStore,
    tested_key: &str,
    tested_base_url: &str,
    observed_at_ms: u64,
    next_allowed_ms: u64,
    result: &Result<OllamaBalanceSnapshot, OllamaQuotaError>,
) -> Result<(), CoreError> {
    let current_cfg = Config::load_or_default(config_path)?;
    let Some(current_creds) = auth_store.load_ollama()? else {
        return Ok(());
    };
    if current_creds.api_key.expose() != tested_key
        || normalize_binding_base_url(&current_cfg.providers.ollama.base_url)
            != normalize_binding_base_url(tested_base_url)
        || current_creds.validate().is_err()
    {
        return Ok(());
    }
    let usage_dir = current_cfg.effective_usage_dir()?;
    let store = OllamaQuotaStore::new(usage_dir)?;
    match result {
        Ok(snapshot) => store.record_success(snapshot, observed_at_ms, next_allowed_ms),
        Err(OllamaQuotaError::NotAuthenticated(msg)) => {
            // Clear persisted balance immediately so cross-process bridge readers never serve a
            // revoked key's stale balance as ready.
            store.clear()?;
            store.record_error_cooldown(observed_at_ms, next_allowed_ms, msg)
        }
        Err(OllamaQuotaError::RateLimited { message, .. }) => {
            store.record_error_cooldown(observed_at_ms, next_allowed_ms, message)
        }
        Err(err) => store.record_error_cooldown(observed_at_ms, next_allowed_ms, &err.to_string()),
    }
}

impl CompanionUiServer {
    pub async fn get_settings_snapshot(
        &self,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        let loaded = self.load_config_and_auth_blocking().await?;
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

    pub async fn save_settings_snapshot(
        &self,
        args: SaveSettingsArgs,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        enum ValidatedGeminiKeyOp {
            Clear,
            Set(GeminiCredentials),
        }
        enum ValidatedOllamaKeyOp {
            Clear,
            Set(OllamaCredentials),
        }
        enum ValidatedOpenRouterKeyOp {
            Clear,
            Set(OpenRouterCredentials),
        }

        let SplitSettingsPatch {
            config_patch,
            gemini_api_key,
            ollama_api_key,
            openrouter_api_key,
            has_config_changes,
        } = args.into_config_and_auth_patches()?;

        let gemini_key_op = match gemini_api_key {
            Some(ApiKeyPatch::Clear) => Some(ValidatedGeminiKeyOp::Clear),
            Some(ApiKeyPatch::Set(raw)) => Some(ValidatedGeminiKeyOp::Set(GeminiCredentials::new(
                ApiKey::parse_strict(&raw).map_err(|err| err.to_string())?,
            ))),
            None => None,
        };
        let ollama_key_op = match ollama_api_key {
            Some(ApiKeyPatch::Clear) => Some(ValidatedOllamaKeyOp::Clear),
            Some(ApiKeyPatch::Set(raw)) => Some(ValidatedOllamaKeyOp::Set(
                OllamaCredentials::parse(&raw).map_err(|err| err.to_string())?,
            )),
            None => None,
        };
        let openrouter_key_op = match openrouter_api_key {
            Some(ApiKeyPatch::Clear) => Some(ValidatedOpenRouterKeyOp::Clear),
            Some(ApiKeyPatch::Set(raw)) => {
                let clean = validate_openrouter_api_key(&raw).map_err(|err| err.to_string())?;
                Some(ValidatedOpenRouterKeyOp::Set(OpenRouterCredentials::new(
                    SecretString::new(clean),
                )))
            }
            None => None,
        };

        let write_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let save_outcome = tokio::task::spawn_blocking(
            move || -> Result<(LoadedConfigAndAuth, bool, bool), String> {
                let (mut cfg, migrated) = Config::load_or_default_with_migrated(&config_path)
                    .map_err(|err| err.to_string())?;
                let prev_ollama_base_url = cfg.providers.ollama.base_url.clone();
                let prev_openrouter_base_url = cfg.providers.openrouter.base_url.clone();
                cfg.apply_patch(config_patch)
                    .map_err(|err| err.to_string())?;
                let ollama_base_url_changed = cfg.providers.ollama.base_url != prev_ollama_base_url;
                let openrouter_base_url_changed =
                    cfg.providers.openrouter.base_url != prev_openrouter_base_url;

                // Validate untouched auth files upfront before mutating disk so corrupt/symlinked
                // auth files fail closed atomically without partial mutations across providers.
                let codex_auth =
                    LoadedCodexAuth::load(auth_store.as_ref()).map_err(|err| err.to_string())?;
                let existing_gemini = if gemini_key_op.is_none() {
                    Some(auth_store.load_gemini().map_err(|err| err.to_string())?)
                } else {
                    None
                };
                let existing_ollama = if ollama_key_op.is_none() {
                    Some(auth_store.load_ollama().map_err(|err| err.to_string())?)
                } else {
                    None
                };
                let existing_openrouter = if openrouter_key_op.is_none() {
                    Some(
                        auth_store
                            .load_openrouter()
                            .map_err(|err| err.to_string())?,
                    )
                } else {
                    None
                };
                let custom_endpoints_creds = auth_store
                    .load_custom_endpoints_credentials()
                    .map_err(|err| err.to_string())?;

                let prev_gemini_for_rollback: Option<Option<GeminiCredentials>> = if gemini_key_op
                    .is_some()
                    && (ollama_key_op.is_some()
                        || openrouter_key_op.is_some()
                        || has_config_changes
                        || migrated)
                {
                    auth_store.load_gemini().ok()
                } else {
                    None
                };
                let prev_ollama_loaded: Option<Option<OllamaCredentials>> =
                    if ollama_key_op.is_some() {
                        auth_store.load_ollama().ok()
                    } else {
                        None
                    };
                let prev_openrouter_loaded: Option<Option<OpenRouterCredentials>> =
                    if openrouter_key_op.is_some() {
                        auth_store.load_openrouter().ok()
                    } else {
                        None
                    };
                let ollama_key_changed = match (&ollama_key_op, &prev_ollama_loaded) {
                    (Some(ValidatedOllamaKeyOp::Clear), _) => true,
                    (Some(ValidatedOllamaKeyOp::Set(new_creds)), Some(Some(old_creds))) => {
                        old_creds.api_key.expose() != new_creds.api_key.expose()
                    }
                    (Some(ValidatedOllamaKeyOp::Set(_)), _) => true,
                    (None, _) => false,
                };
                let openrouter_key_changed = match (&openrouter_key_op, &prev_openrouter_loaded) {
                    (Some(ValidatedOpenRouterKeyOp::Clear), _) => true,
                    (Some(ValidatedOpenRouterKeyOp::Set(new_creds)), Some(Some(old_creds))) => {
                        old_creds.api_key.expose() != new_creds.api_key.expose()
                    }
                    (Some(ValidatedOpenRouterKeyOp::Set(_)), _) => true,
                    (None, _) => false,
                };

                let gemini_creds = match gemini_key_op {
                    Some(ValidatedGeminiKeyOp::Set(creds)) => {
                        auth_store
                            .save_gemini(&creds)
                            .map_err(|err| err.to_string())?;
                        Some(creds)
                    }
                    Some(ValidatedGeminiKeyOp::Clear) => {
                        auth_store.clear_gemini().map_err(|err| err.to_string())?;
                        None
                    }
                    None => existing_gemini.flatten(),
                };

                let ollama_creds = match ollama_key_op {
                    Some(ValidatedOllamaKeyOp::Set(creds)) => {
                        if let Err(err) = auth_store.save_ollama(&creds) {
                            restore_gemini_creds(auth_store.as_ref(), prev_gemini_for_rollback);
                            return Err(err.to_string());
                        }
                        Some(creds)
                    }
                    Some(ValidatedOllamaKeyOp::Clear) => {
                        if let Err(err) = auth_store.clear_ollama() {
                            restore_gemini_creds(auth_store.as_ref(), prev_gemini_for_rollback);
                            return Err(err.to_string());
                        }
                        None
                    }
                    None => existing_ollama.flatten(),
                };

                let openrouter_creds = match openrouter_key_op {
                    Some(ValidatedOpenRouterKeyOp::Set(creds)) => {
                        if let Err(err) = auth_store.save_openrouter(&creds) {
                            restore_gemini_creds(auth_store.as_ref(), prev_gemini_for_rollback);
                            restore_ollama_creds(auth_store.as_ref(), prev_ollama_loaded);
                            return Err(err.to_string());
                        }
                        Some(creds)
                    }
                    Some(ValidatedOpenRouterKeyOp::Clear) => {
                        if let Err(err) = auth_store.clear_openrouter() {
                            restore_gemini_creds(auth_store.as_ref(), prev_gemini_for_rollback);
                            restore_ollama_creds(auth_store.as_ref(), prev_ollama_loaded);
                            return Err(err.to_string());
                        }
                        None
                    }
                    None => existing_openrouter.flatten(),
                };

                if (has_config_changes || migrated)
                    && let Err(err) = cfg.save_secure(&config_path)
                {
                    restore_gemini_creds(auth_store.as_ref(), prev_gemini_for_rollback);
                    restore_ollama_creds(auth_store.as_ref(), prev_ollama_loaded);
                    restore_openrouter_creds(auth_store.as_ref(), prev_openrouter_loaded);
                    return Err(err.to_string());
                }

                let ollama_endpoint_changed = ollama_key_changed || ollama_base_url_changed;
                #[cfg(feature = "sqlite")]
                if ollama_endpoint_changed
                    && let Ok(usage_dir) = cfg.effective_usage_dir()
                    && let Ok(store) = OllamaQuotaStore::new(usage_dir)
                    && let Err(err) = store.clear()
                {
                    tracing::warn!(
                        provider = "ollama",
                        error_kind = classify_core_error_kind(&err),
                        "failed to clear ollama-quota.db after settings change"
                    );
                }

                let openrouter_endpoint_changed =
                    openrouter_key_changed || openrouter_base_url_changed;
                #[cfg(feature = "sqlite")]
                if openrouter_endpoint_changed
                    && let Ok(usage_dir) = cfg.effective_usage_dir()
                    && let Ok(store) = OpenRouterQuotaStore::new(usage_dir)
                    && let Err(err) = store.clear_key_status()
                {
                    tracing::debug!(
                        error = %err,
                        "failed to clear openrouter-quota.db key status after settings change"
                    );
                }

                Ok((
                    LoadedConfigAndAuth {
                        cfg,
                        gemini_creds,
                        codex_auth,
                        ollama_creds,
                        openrouter_creds,
                        custom_endpoints_creds,
                    },
                    ollama_endpoint_changed,
                    openrouter_endpoint_changed,
                ))
            },
        )
        .await
        .map_err(|err| format!("save_settings task failed: {err}"))?;
        let (loaded, _ollama_endpoint_changed, openrouter_endpoint_changed) = match save_outcome {
            Ok(val) => {
                #[cfg(feature = "sqlite")]
                if val.1 {
                    self.ollama_balance.invalidate_and_clear();
                }
                #[cfg(feature = "sqlite")]
                if val.2 {
                    self.openrouter_key_status.invalidate_and_clear();
                }
                drop(write_guard);
                val
            }
            Err(err) => {
                drop(write_guard);
                return Err(err);
            }
        };
        #[cfg(not(feature = "sqlite"))]
        let _ = _ollama_endpoint_changed;
        if openrouter_endpoint_changed {
            self.openrouter_key_error_streak.store(0, Ordering::Relaxed);
            *self
                .openrouter_catalog
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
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

    pub async fn test_connection_payload(
        &self,
        provider: TestConnectionProvider,
    ) -> Result<TestConnectionPayload, String> {
        let LoadedConfigAndAuth {
            cfg,
            gemini_creds,
            codex_auth: _codex_creds,
            ollama_creds,
            openrouter_creds,
            custom_endpoints_creds: _,
        } = self.load_config_and_auth_blocking().await?;

        match provider {
            TestConnectionProvider::Gemini => {
                let timeout = self
                    .options
                    .test_connection_timeout_override
                    .unwrap_or_else(|| {
                        Duration::from_secs(
                            cfg.providers
                                .gemini
                                .timeout_secs
                                .clamp(1, MAX_TEST_CONNECTION_TIMEOUT_SECS),
                        )
                    });

                let provider = match GeminiProvider::from_config_with_timeout(
                    &cfg.providers.gemini,
                    gemini_creds.as_ref().map(|c| &c.api_key),
                    timeout,
                ) {
                    Ok(provider) => provider.with_env_fallback(self.options.env_api_key_fallback),
                    Err(err) => {
                        return Ok(TestConnectionPayload {
                            ok: false,
                            message: err.to_string(),
                        });
                    }
                };

                let payload = match provider.health_check().await {
                    Ok(()) => TestConnectionPayload {
                        ok: true,
                        message: "Connected \u{00b7} Google AI Studio".to_string(),
                    },
                    Err(err) => TestConnectionPayload {
                        ok: false,
                        message: err.to_string(),
                    },
                };
                Ok(payload)
            }
            TestConnectionProvider::Codex => {
                let timeout = self
                    .options
                    .test_connection_timeout_override
                    .unwrap_or_else(|| {
                        Duration::from_secs(
                            cfg.providers
                                .codex
                                .timeout_secs
                                .clamp(1, MAX_TEST_CONNECTION_TIMEOUT_SECS),
                        )
                    });

                let codex_auth: Arc<dyn CodexAuth> =
                    Arc::clone(&self.codex_auth) as Arc<dyn CodexAuth>;
                let provider = match CodexProvider::from_config_with_timeout(
                    &cfg.providers.codex,
                    codex_auth,
                    timeout,
                ) {
                    Ok(provider) => provider,
                    Err(err) => {
                        return Ok(TestConnectionPayload {
                            ok: false,
                            message: err.to_string(),
                        });
                    }
                };

                #[cfg(feature = "sqlite")]
                let (provider, mut quota_rx) = {
                    let (quota_tx, quota_rx) = tokio::sync::mpsc::channel(4);
                    #[allow(unused_mut)]
                    let mut provider =
                        provider.with_quota_publisher(CodexQuotaPublisher::new(quota_tx));
                    #[cfg(all(test, debug_assertions))]
                    if self.options.trust_loopback_codex_quota_fixture {
                        provider = provider.with_quota_loopback_fixture(true);
                    }
                    (provider, quota_rx)
                };

                let health_result = provider.health_check().await;
                drop(provider);

                #[cfg(feature = "sqlite")]
                {
                    let mut latest_observation = None;
                    while let Ok(observation) = quota_rx.try_recv() {
                        latest_observation = Some(observation);
                    }
                    if let Some(observation) = latest_observation
                        && !self.codex_auth.is_login_pending().await
                    {
                        let auth_store = Arc::clone(&self.auth_store);
                        let cfg_for_quota = cfg.clone();
                        match tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                            let Some(current) = auth_store.load_codex()? else {
                                return Ok(());
                            };
                            if current.quota_binding != Some(observation.binding)
                                || current.validate().is_err()
                            {
                                return Ok(());
                            }
                            let usage_dir = cfg_for_quota.effective_usage_dir()?;
                            CodexQuotaStore::new(usage_dir)?
                                .record_probe(observation.binding, &observation.limits)
                        })
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                tracing::debug!(
                                    error = %err,
                                    "Codex quota observation from health check not cached"
                                );
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "Codex quota persistence task failed"
                                );
                            }
                        }
                    }
                }

                let payload = match health_result {
                    Ok(()) => TestConnectionPayload {
                        ok: true,
                        message: "Connected \u{00b7} OpenAI Codex".to_string(),
                    },
                    Err(err) => TestConnectionPayload {
                        ok: false,
                        message: err.to_string(),
                    },
                };
                Ok(payload)
            }
            TestConnectionProvider::Ollama => {
                let timeout = self
                    .options
                    .test_connection_timeout_override
                    .unwrap_or_else(|| {
                        Duration::from_secs(
                            cfg.providers
                                .ollama
                                .timeout_secs
                                .clamp(1, MAX_TEST_CONNECTION_TIMEOUT_SECS),
                        )
                    });

                let provider = match OllamaProvider::from_config_with_timeout(
                    &cfg.providers.ollama,
                    ollama_creds.as_ref(),
                    timeout,
                ) {
                    Ok(provider) => provider,
                    Err(err) => {
                        return Ok(TestConnectionPayload {
                            ok: false,
                            message: err.to_string(),
                        });
                    }
                };

                let now_ms = current_epoch_ms();
                let balance_result = provider.quota_client().fetch_balance_at(now_ms).await;
                let payload = match &balance_result {
                    Ok(_) => TestConnectionPayload {
                        ok: true,
                        message: "Connected \u{00b7} Ollama Cloud".to_string(),
                    },
                    Err(err) => TestConnectionPayload {
                        ok: false,
                        message: err.to_string(),
                    },
                };

                #[cfg(feature = "sqlite")]
                if let Some(ref creds) = ollama_creds {
                    let finish_ms = current_epoch_ms().max(now_ms);
                    let tested_key = creds.api_key.expose().to_string();
                    let tested_base_url = cfg.providers.ollama.base_url.clone();
                    let fingerprint = compute_binding_fingerprint(
                        &tested_key,
                        normalize_binding_base_url(&tested_base_url),
                    );
                    let next_allowed_ms = ollama_next_poll_ms(finish_ms, &balance_result);
                    let write_guard = self.config_write_lock.lock().await;
                    let config_path = self.config_path.clone();
                    let auth_store = Arc::clone(&self.auth_store);
                    let slot = Arc::clone(&self.ollama_balance);
                    let persist_res =
                        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                            // Verify persisted (key, base_url) still matches before mutating L1 or L2
                            // so a stale test_connection probe cannot overwrite a newer binding.
                            let current_cfg = Config::load_or_default(&config_path)?;
                            let Some(current_creds) = auth_store.load_ollama()? else {
                                return Ok(());
                            };
                            if current_creds.api_key.expose() != tested_key
                                || normalize_binding_base_url(
                                    &current_cfg.providers.ollama.base_url,
                                ) != normalize_binding_base_url(&tested_base_url)
                                || current_creds.validate().is_err()
                            {
                                return Ok(());
                            }
                            let _ = slot.ensure_binding(fingerprint);
                            let _ = apply_ollama_outcome_to_l1(
                                &slot,
                                fingerprint,
                                None,
                                finish_ms,
                                next_allowed_ms,
                                &balance_result,
                                true,
                            );
                            persist_ollama_balance_outcome(
                                &config_path,
                                auth_store.as_ref(),
                                &tested_key,
                                &tested_base_url,
                                finish_ms,
                                next_allowed_ms,
                                &balance_result,
                            )
                        })
                        .await;
                    drop(write_guard);
                    match persist_res {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => {
                            self.ollama_balance
                                .log_error_transition("ollama", classify_core_error_kind(&err));
                        }
                        Err(_) => {
                            self.ollama_balance
                                .log_error_transition("ollama", "task_join_error");
                        }
                    }
                }

                Ok(payload)
            }
            TestConnectionProvider::OllamaLocal => {
                let timeout = self
                    .options
                    .test_connection_timeout_override
                    .unwrap_or(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT);
                let provider = match OllamaProvider::from_local_config_with_catalog(
                    &cfg.providers.ollama_local,
                    Arc::new(WakeDetector::new()),
                    Arc::clone(&self.local_ollama_catalog),
                ) {
                    Ok(provider) => provider,
                    Err(err) => {
                        return Ok(TestConnectionPayload {
                            ok: false,
                            message: err.to_string(),
                        });
                    }
                };
                match provider.discover_local_models(timeout).await {
                    Ok(models) => {
                        let count = models.len();
                        let noun = if count == 1 { "model" } else { "models" };
                        Ok(TestConnectionPayload {
                            ok: true,
                            message: format!("Connected \u{00b7} Ollama Local ({count} {noun})"),
                        })
                    }
                    Err(err) => Ok(TestConnectionPayload {
                        ok: false,
                        message: err.to_string(),
                    }),
                }
            }
            TestConnectionProvider::OpenRouter => {
                let timeout = self.openrouter_probe_timeout(&cfg);
                let provider = match OpenRouterProvider::from_config_with_timeout(
                    &cfg.providers.openrouter,
                    openrouter_creds.as_ref(),
                    timeout,
                ) {
                    Ok(provider) => provider,
                    Err(err) => {
                        return Ok(TestConnectionPayload {
                            ok: false,
                            message: err.to_string(),
                        });
                    }
                };

                let now_ms = current_epoch_ms();
                let key_result = provider.fetch_key_info().await;
                let payload = match &key_result {
                    Ok(_) => {
                        self.openrouter_key_error_streak.store(0, Ordering::Relaxed);
                        TestConnectionPayload {
                            ok: true,
                            message: "Connected \u{00b7} OpenRouter".to_string(),
                        }
                    }
                    Err(err) => TestConnectionPayload {
                        ok: false,
                        message: err.to_string(),
                    },
                };

                #[cfg(feature = "sqlite")]
                if let Some(ref creds) = openrouter_creds {
                    let finish_ms = current_epoch_ms().max(now_ms);
                    let next_allowed = self.next_openrouter_poll_at_ms(finish_ms, &key_result);
                    let is_auth_error = matches!(
                        key_result,
                        Err(companion_providers::ProviderError::NotAuthenticated(_))
                    );
                    self.persist_openrouter_key_result(
                        creds,
                        &cfg.providers.openrouter.base_url,
                        finish_ms,
                        next_allowed,
                        is_auth_error,
                        key_result.map_err(|e| e.to_string()),
                    )
                    .await;
                }
                #[cfg(not(feature = "sqlite"))]
                let _ = now_ms;

                Ok(payload)
            }
        }
    }

    /// Triggers a non-blocking single-flight background refresh for Ollama balance when the
    /// current L1 slot is due. Owned by `CompanionUiServer` so all callers share one L1 slot.
    pub fn schedule_ollama_balance_refresh(self: &Arc<Self>, snapshot: &mut SettingsSnapshot) {
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = snapshot;
        }
        #[cfg(feature = "sqlite")]
        {
            if !snapshot.config.providers.ollama.api_key_configured {
                self.ollama_balance.invalidate_and_clear();
                snapshot.ollama_balance = None;
                return;
            }
            let now_ms = current_epoch_ms();
            if let Some((fingerprint, generation)) =
                self.ollama_balance.begin_refresh_current(now_ms)
            {
                let ui = Arc::clone(self);
                let slot = Arc::clone(&self.ollama_balance);
                let handle = tokio::spawn(async move {
                    let _guard = slot.refresh_reset_guard(generation);
                    let _flight = slot.single_flight().lock().await;
                    if !slot.is_generation_current(fingerprint, generation) {
                        return;
                    }
                    ui.poll_ollama_balance_inner(Some((fingerprint, generation)))
                        .await;
                });
                self.ollama_balance
                    .attach_abort_handle(generation, handle.abort_handle());
            }
            if self.ollama_balance.is_refreshing() {
                match snapshot.ollama_balance.as_mut() {
                    Some(bal) => bal.refreshing = true,
                    None => {
                        snapshot.ollama_balance = Some(OllamaBalanceStatus {
                            refreshing: true,
                            ..Default::default()
                        });
                    }
                }
            }
        }
    }

    #[cfg(feature = "sqlite")]
    pub async fn poll_ollama_balance_if_due(&self) {
        self.poll_ollama_balance_inner(None).await;
    }

    #[cfg(feature = "sqlite")]
    async fn poll_ollama_balance_inner(&self, expected_binding: Option<([u8; 32], u64)>) {
        let Ok(LoadedConfigAndAuth {
            cfg, ollama_creds, ..
        }) = self.load_config_and_auth_blocking().await
        else {
            return;
        };
        let Some(creds) = ollama_creds else {
            self.ollama_balance.invalidate_and_clear();
            return;
        };
        if creds.validate().is_err() {
            self.ollama_balance.invalidate_and_clear();
            return;
        }

        let tested_key = creds.api_key.expose().to_string();
        let tested_base_url = cfg.providers.ollama.base_url.clone();
        let fingerprint =
            compute_binding_fingerprint(&tested_key, normalize_binding_base_url(&tested_base_url));
        let expected_gen = match expected_binding {
            Some((expected_fp, expected_gen)) => {
                if expected_fp != fingerprint
                    || !self
                        .ollama_balance
                        .is_generation_current(expected_fp, expected_gen)
                {
                    return;
                }
                Some(expected_gen)
            }
            None => {
                let _ = self.ollama_balance.ensure_binding(fingerprint);
                None
            }
        };

        let now_ms = current_epoch_ms();
        let l1_due = self
            .ollama_balance
            .snapshot(fingerprint)
            .is_none_or(|s| now_ms >= s.next_allowed_poll_at_ms);
        if !l1_due {
            return;
        }

        // Cross-process guard: respect an L2 cooldown written by another process.
        if expected_binding.is_none() {
            let cfg_for_due = cfg.clone();
            let due = tokio::task::spawn_blocking(move || -> Result<bool, CoreError> {
                let usage_dir = cfg_for_due.effective_usage_dir()?;
                let store = OllamaQuotaStore::new(usage_dir)?;
                let Some(existing) = store.read()? else {
                    return Ok(true);
                };
                Ok(now_ms >= existing.next_allowed_poll_at_ms)
            })
            .await;
            match due {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => return,
                Ok(Err(err)) => {
                    self.ollama_balance
                        .log_error_transition("ollama", classify_core_error_kind(&err));
                }
                Err(_) => {
                    self.ollama_balance
                        .log_error_transition("ollama", "task_join_error");
                }
            }
        }

        let timeout = self
            .options
            .test_connection_timeout_override
            .unwrap_or_else(|| {
                Duration::from_secs(
                    cfg.providers
                        .ollama
                        .timeout_secs
                        .clamp(1, MAX_TEST_CONNECTION_TIMEOUT_SECS),
                )
            });

        let Ok(provider) =
            OllamaProvider::from_config_with_timeout(&cfg.providers.ollama, Some(&creds), timeout)
        else {
            return;
        };

        let fetch_start_ms = current_epoch_ms();
        let balance_result = provider
            .quota_client()
            .fetch_balance_at(fetch_start_ms)
            .await;
        let finish_ms = current_epoch_ms().max(fetch_start_ms);
        let next_allowed_ms = ollama_next_poll_ms(finish_ms, &balance_result);

        let write_guard = self.config_write_lock.lock().await;
        if let Some(generation) = expected_gen
            && !self
                .ollama_balance
                .is_generation_current(fingerprint, generation)
        {
            drop(write_guard);
            return;
        }
        // Persist L2 before clearing L1's `refreshing` flag so observers never see a settled
        // 401/success in L1 before L2 write-through has committed.
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let tested_key_c = tested_key.clone();
        let tested_base_url_c = tested_base_url.clone();
        let result_for_l2 = balance_result.clone();
        let persist_res = tokio::task::spawn_blocking(move || {
            persist_ollama_balance_outcome(
                &config_path,
                auth_store.as_ref(),
                &tested_key_c,
                &tested_base_url_c,
                finish_ms,
                next_allowed_ms,
                &result_for_l2,
            )
        })
        .await;
        let abort_in_flight = expected_binding.is_none();
        let _applied_l1 = apply_ollama_outcome_to_l1(
            &self.ollama_balance,
            fingerprint,
            expected_gen,
            finish_ms,
            next_allowed_ms,
            &balance_result,
            abort_in_flight,
        );
        drop(write_guard);
        match persist_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                self.ollama_balance
                    .log_error_transition("ollama", classify_core_error_kind(&err));
            }
            Err(_) => {
                self.ollama_balance
                    .log_error_transition("ollama", "task_join_error");
            }
        }
    }

    pub async fn start_codex_login(&self) -> Result<StartCodexLoginPayload, String> {
        let started = self
            .codex_auth
            .start_login()
            .await
            .map_err(|err| err.to_string())?;
        Ok(StartCodexLoginPayload {
            authorize_url: started.authorize_url,
            callback_listening: started.callback_listening,
            manual_fallback: started.manual_fallback,
        })
    }

    pub async fn cancel_codex_login_snapshot(
        &self,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        self.codex_auth.cancel_login().await;
        self.get_settings_snapshot(conversation_id).await
    }

    pub async fn complete_codex_login_snapshot(
        &self,
        callback_input: &str,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        self.codex_auth
            .complete_login_manual(callback_input)
            .await
            .map_err(|err| err.to_string())?;
        self.get_settings_snapshot(conversation_id).await
    }

    pub async fn disconnect_codex_snapshot(
        &self,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        self.codex_auth
            .disconnect()
            .await
            .map_err(|err| err.to_string())?;
        self.get_settings_snapshot(conversation_id).await
    }

    pub async fn set_launcher_integration_snapshot(
        &self,
        enabled: bool,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        // Strict lock order: integration_write_lock -> config_write_lock (dropped before HTTP probes).
        let integration_guard = self.integration_write_lock.lock().await;
        let config_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let mut opts = self.integration_options();
        // Hard invariant: Sidecar UI NEVER follows RC symlinks.
        opts.follow_rc_symlink = false;
        let hybrid_override = self.options.hybrid_active_override;
        struct LauncherIntegrationOutcome {
            cfg: Config,
            gemini_creds: Option<GeminiCredentials>,
            codex_auth: LoadedCodexAuth,
            ollama_creds: Option<OllamaCredentials>,
            openrouter_creds: Option<OpenRouterCredentials>,
            custom_endpoints_creds: Option<CustomEndpointsCredentials>,
            status: companion_core::integration::IntegrationStatus,
        }
        let outcome = tokio::task::spawn_blocking(
            move || -> Result<LauncherIntegrationOutcome, CoreError> {
                // Fail closed on corrupt/symlinked config on ALL platforms (including Windows where
                // enable_and_persist / disable_and_persist return Unsupported before reading config).
                let _ = Config::load_or_default(&config_path)?;
                let gemini_creds = auth_store.load_gemini()?;
                let codex_auth = LoadedCodexAuth::load(auth_store.as_ref())?;
                let ollama_creds = auth_store.load_ollama()?;
                let openrouter_creds = auth_store.load_openrouter()?;
                let custom_endpoints_creds = auth_store.load_custom_endpoints_credentials()?;
                let status = if enabled {
                    companion_core::integration::enable_and_persist_with_hybrid_active(
                        &config_path,
                        &opts,
                        hybrid_override,
                    )?
                } else {
                    companion_core::integration::disable_and_persist_with_hybrid_active(
                        &config_path,
                        &opts,
                        hybrid_override,
                    )?
                };
                let updated_cfg = Config::load_or_default(&config_path)?;
                Ok(LauncherIntegrationOutcome {
                    cfg: updated_cfg,
                    gemini_creds,
                    codex_auth,
                    ollama_creds,
                    openrouter_creds,
                    custom_endpoints_creds,
                    status,
                })
            },
        )
        .await
        .map_err(|err| format!("set_launcher_integration task failed: {err}"))?;
        drop(config_guard);
        drop(integration_guard);

        let LauncherIntegrationOutcome {
            cfg,
            gemini_creds,
            codex_auth,
            ollama_creds,
            openrouter_creds,
            custom_endpoints_creds,
            status,
        } = outcome.map_err(|err| err.to_string())?;
        Ok(self
            .build_snapshot_with_session_full(
                &cfg,
                gemini_creds.as_ref(),
                Some(&codex_auth),
                ollama_creds.as_ref(),
                openrouter_creds.as_ref(),
                custom_endpoints_creds.as_ref(),
                Some(status),
                conversation_id,
            )
            .await)
    }

    pub async fn get_ollama_local_models(
        &self,
        args: GetOllamaLocalModelsArgs,
    ) -> Result<GetOllamaLocalModelsResult, String> {
        let mut cfg = self.load_config_blocking().await?;
        let mut base_url_overridden = false;
        if let Some(raw_url) = args.base_url {
            let trimmed = validate_trimmed_ascii_field(&raw_url, "ollama_local.base_url")
                .map_err(|err| err.to_string())?;
            if !trimmed.is_empty() {
                validate_upstream_url(&trimmed).map_err(|err| err.to_string())?;
                if trimmed != cfg.providers.ollama_local.base_url {
                    base_url_overridden = true;
                    cfg.providers.ollama_local.base_url = trimmed;
                }
            }
        }
        let catalog = if base_url_overridden {
            Arc::new(LocalOllamaCatalogCache::new(
                cfg.providers.ollama_local.base_url.clone(),
            ))
        } else {
            Arc::clone(&self.local_ollama_catalog)
        };
        let provider = OllamaProvider::from_local_config_with_catalog(
            &cfg.providers.ollama_local,
            Arc::new(WakeDetector::new()),
            Arc::clone(&catalog),
        )
        .map_err(|err| err.to_string())?;

        let force_refresh = args.force_refresh.unwrap_or(false);
        let normalized_url = provider.normalized_base_url().to_string();
        if !force_refresh && catalog.is_fresh(&normalized_url, DEFAULT_LOCAL_OLLAMA_CATALOG_TTL) {
            let snap = catalog.snapshot();
            return Ok(GetOllamaLocalModelsResult {
                reachable: true,
                models: snap.models,
                cached: true,
                error: None,
            });
        }

        let timeout = self
            .options
            .test_connection_timeout_override
            .unwrap_or(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT);
        match provider.discover_local_models(timeout).await {
            Ok(models) => Ok(GetOllamaLocalModelsResult {
                reachable: true,
                models,
                cached: false,
                error: None,
            }),
            Err(err) => Ok(GetOllamaLocalModelsResult {
                reachable: false,
                models: Vec::new(),
                cached: false,
                error: Some(err.to_string()),
            }),
        }
    }

    pub async fn get_usage_summary(&self, range: UsageRange) -> Result<UsageSummary, String> {
        let cfg = self.load_config_blocking().await?;
        let agy_projects_dir = self.options.agy_projects_dir.clone();
        #[cfg(feature = "sqlite")]
        let agy_summaries_dbs = self.options.agy_summaries_dbs.clone();
        #[cfg(feature = "sqlite")]
        let agy_summaries_cache = std::sync::Arc::clone(&self.agy_summaries_cache);
        #[cfg(feature = "sqlite")]
        let agy_summaries_clock = std::sync::Arc::clone(&self.agy_summaries_clock);
        #[cfg(all(feature = "sqlite", test))]
        let ttl = self
            .options
            .agy_summaries_cache_ttl_override
            .unwrap_or(crate::server::AGY_SUMMARIES_CACHE_TTL);
        #[cfg(all(feature = "sqlite", not(test)))]
        let ttl = crate::server::AGY_SUMMARIES_CACHE_TTL;

        let outcome = tokio::task::spawn_blocking(move || -> Result<UsageSummary, CoreError> {
            let usage_dir = cfg.effective_usage_dir()?;
            #[cfg(feature = "sqlite")]
            {
                if agy_summaries_dbs.is_empty() {
                    return companion_core::usage::query_usage_summary_now_with_projects_dir(
                        &usage_dir,
                        range,
                        agy_projects_dir.as_deref(),
                    );
                }

                let now = agy_summaries_clock.mono_now();
                let cached_map = {
                    let guard = agy_summaries_cache
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard
                        .as_ref()
                        .filter(|entry| now.saturating_sub(entry.fetched_at) < ttl)
                        .map(|entry| entry.by_conv.clone())
                };
                let resolved_map = match cached_map {
                    Some(map) => map,
                    None => {
                        let fresh = companion_core::load_all_conversation_agy_projects_from_dbs(
                            &agy_summaries_dbs,
                        );
                        let mut guard = agy_summaries_cache
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        *guard = Some(crate::server::CachedAgySummaries {
                            fetched_at: agy_summaries_clock.mono_now(),
                            by_conv: fresh.clone(),
                        });
                        fresh
                    }
                };
                companion_core::usage::query_usage_summary_now_with_projects_and_resolved_cids(
                    &usage_dir,
                    range,
                    agy_projects_dir.as_deref(),
                    &resolved_map,
                )
            }
            #[cfg(not(feature = "sqlite"))]
            {
                let _ = (usage_dir, agy_projects_dir);
                Ok(UsageSummary::empty(range))
            }
        })
        .await
        .map_err(|err| format!("get_usage task failed: {err}"))?;

        outcome.map_err(|err| err.to_string())
    }

    /// Exact lifetime totals for `conversation_id` and every conversation beneath it.
    ///
    /// `Ok(None)` means the log is missing or unreadable, which the caller renders as
    /// "usage log unavailable" — never as a zero session. `Ok(Some(_))` is a real answer and
    /// may legitimately carry zero requests ("no calls yet"). A read failure (`Err`) is
    /// reported so the caller can log it; it is not a number either.
    pub async fn get_session_usage(
        &self,
        conversation_id: &str,
    ) -> Result<Option<SessionUsage>, String> {
        let cfg = self.load_config_blocking().await?;
        let conversation_id = conversation_id.to_string();
        #[allow(unused_variables)]
        let outcome =
            tokio::task::spawn_blocking(move || -> Result<Option<SessionUsage>, CoreError> {
                let usage_dir = cfg.effective_usage_dir()?;
                #[cfg(feature = "sqlite")]
                {
                    Ok(
                        companion_core::usage::query_session_usage(&usage_dir, &conversation_id)?
                            .into_available(),
                    )
                }
                #[cfg(not(feature = "sqlite"))]
                {
                    let _ = (usage_dir, conversation_id);
                    Ok(None)
                }
            })
            .await
            .map_err(|err| format!("get_session_usage task failed: {err}"))?;

        outcome.map_err(|err| err.to_string())
    }
}
