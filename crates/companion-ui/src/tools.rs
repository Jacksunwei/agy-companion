use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "sqlite")]
use companion_core::codex_quota::CodexQuotaStore;
use companion_core::{ApiKey, Config, CoreError, GeminiCredentials, UsageRange, UsageSummary};
#[cfg(feature = "sqlite")]
use companion_providers::CodexQuotaPublisher;
use companion_providers::{CodexAuth, CodexProvider, GeminiProvider, ProviderAdapter};

use crate::server::{CompanionUiServer, LoadedCodexAuth};
use crate::types::{
    ApiKeyPatch, SaveSettingsArgs, SettingsSnapshot, StartCodexLoginPayload, TestConnectionPayload,
    TestConnectionProvider,
};

const MAX_TEST_CONNECTION_TIMEOUT_SECS: u64 = 15;

impl CompanionUiServer {
    pub async fn get_settings_snapshot(
        &self,
        conversation_id: Option<&str>,
    ) -> Result<SettingsSnapshot, String> {
        let (cfg, gemini_creds, codex_auth) = self.load_config_and_auth_blocking().await?;
        Ok(self
            .build_snapshot_with_session(
                &cfg,
                gemini_creds.as_ref(),
                Some(&codex_auth),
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
        enum ValidatedKeyOp {
            Clear,
            Set(GeminiCredentials),
        }

        let (config_patch, api_key_patch, has_config_changes) =
            args.into_config_and_auth_patches()?;
        let key_op = match api_key_patch {
            Some(ApiKeyPatch::Clear) => Some(ValidatedKeyOp::Clear),
            Some(ApiKeyPatch::Set(raw)) => Some(ValidatedKeyOp::Set(GeminiCredentials::new(
                ApiKey::parse_strict(&raw).map_err(|err| err.to_string())?,
            ))),
            None => None,
        };

        let write_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let save_outcome = tokio::task::spawn_blocking(
            move || -> Result<(Config, Option<GeminiCredentials>, LoadedCodexAuth), String> {
                let mut cfg =
                    Config::load_or_default(&config_path).map_err(|err| err.to_string())?;
                cfg.apply_patch(config_patch)
                    .map_err(|err| err.to_string())?;
                // Validate codex auth file upfront before mutating disk so corrupt/symlinked
                // auth/codex.json fails closed atomically.
                let codex_auth =
                    LoadedCodexAuth::load(auth_store.as_ref()).map_err(|err| err.to_string())?;

                let prev_creds: Option<Option<GeminiCredentials>> =
                    if has_config_changes && key_op.is_some() {
                        auth_store.load_gemini().ok()
                    } else {
                        None
                    };

                let gemini_creds = match key_op {
                    Some(ValidatedKeyOp::Set(creds)) => {
                        auth_store
                            .save_gemini(&creds)
                            .map_err(|err| err.to_string())?;
                        Some(creds)
                    }
                    Some(ValidatedKeyOp::Clear) => {
                        auth_store.clear_gemini().map_err(|err| err.to_string())?;
                        None
                    }
                    None => auth_store.load_gemini().map_err(|err| err.to_string())?,
                };

                if has_config_changes && let Err(err) = cfg.save_secure(&config_path) {
                    if let Some(prev) = prev_creds {
                        match prev {
                            Some(creds) => {
                                let _ = auth_store.save_gemini(&creds);
                            }
                            None => {
                                let _ = auth_store.clear_gemini();
                            }
                        }
                    }
                    return Err(err.to_string());
                }
                Ok((cfg, gemini_creds, codex_auth))
            },
        )
        .await
        .map_err(|err| format!("save_settings task failed: {err}"))?;
        drop(write_guard);

        let (cfg, gemini_creds, codex_auth) = save_outcome?;
        Ok(self
            .build_snapshot_with_session(
                &cfg,
                gemini_creds.as_ref(),
                Some(&codex_auth),
                None,
                conversation_id,
            )
            .await)
    }

    pub async fn test_connection_payload(
        &self,
        provider: TestConnectionProvider,
    ) -> Result<TestConnectionPayload, String> {
        let (cfg, gemini_creds, _codex_creds) = self.load_config_and_auth_blocking().await?;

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
        let outcome = tokio::task::spawn_blocking(
            move || -> Result<(Config, Option<GeminiCredentials>, LoadedCodexAuth, _), CoreError> {
                // Fail closed on corrupt/symlinked config on ALL platforms (including Windows where
                // enable_and_persist / disable_and_persist return Unsupported before reading config).
                let _ = Config::load_or_default(&config_path)?;
                let gemini_creds = auth_store.load_gemini()?;
                let codex_auth = LoadedCodexAuth::load(auth_store.as_ref())?;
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
                Ok((updated_cfg, gemini_creds, codex_auth, status))
            },
        )
        .await
        .map_err(|err| format!("set_launcher_integration task failed: {err}"))?;
        drop(config_guard);
        drop(integration_guard);

        let (cfg, gemini_creds, codex_auth, status) = outcome.map_err(|err| err.to_string())?;
        Ok(self
            .build_snapshot_with_session(
                &cfg,
                gemini_creds.as_ref(),
                Some(&codex_auth),
                Some(status),
                conversation_id,
            )
            .await)
    }

    pub async fn get_usage_summary(&self, range: UsageRange) -> Result<UsageSummary, String> {
        let cfg = self.load_config_blocking().await?;
        let agy_projects_dir = self.options.agy_projects_dir.clone();
        let outcome = tokio::task::spawn_blocking(move || -> Result<UsageSummary, CoreError> {
            let usage_dir = cfg.effective_usage_dir()?;
            #[cfg(feature = "sqlite")]
            {
                companion_core::usage::query_usage_summary_now_with_projects_dir(
                    &usage_dir,
                    range,
                    agy_projects_dir.as_deref(),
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
}
