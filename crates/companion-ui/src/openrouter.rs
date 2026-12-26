#[cfg(feature = "sqlite")]
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[cfg(feature = "sqlite")]
use companion_core::openrouter_quota::OpenRouterQuotaStore;
#[cfg(feature = "sqlite")]
use companion_core::{AuthStore, CoreError, OpenRouterCredentials, OpenRouterKeyStatusRecord};
use companion_core::{
    Config, OpenRouterModelPriceRecord, SecretString, curated_openrouter_model_presets,
};
use companion_providers::{
    DEFAULT_OPENROUTER_CATALOG_TTL, DEFAULT_OPENROUTER_METADATA_TIMEOUT, OpenRouterCatalogSnapshot,
    OpenRouterProvider, filter_openrouter_models,
};
#[cfg(feature = "sqlite")]
use companion_providers::{OpenRouterKeyInfo, ProviderError};

use crate::server::{CompanionUiServer, OpenRouterCatalogSlot};
#[cfg(feature = "sqlite")]
use crate::swr_quota::{SwrQuotaL2Record, compute_binding_fingerprint, normalize_binding_base_url};
#[cfg(feature = "sqlite")]
use crate::tools::classify_core_error_kind;
use crate::tools::{MAX_TEST_CONNECTION_TIMEOUT_SECS, current_epoch_ms};
use crate::types::{
    GetOpenRouterKeyArgs, GetOpenRouterKeyResult, GetOpenRouterModelsArgs,
    GetOpenRouterModelsResult, OpenRouterCatalogScope, OpenRouterKeyStatusSnapshot,
};

pub const DEFAULT_OPENROUTER_KEY_POLL_MIN_INTERVAL_MS: u64 = 60_000;
#[cfg(feature = "sqlite")]
const MAX_OPENROUTER_KEY_BACKOFF_MS: u64 = 960_000;
#[cfg(feature = "sqlite")]
const OPENROUTER_HARD_BACKOFF_MIN_STREAK: u32 = 2;

fn same_optional_secret(a: Option<&SecretString>, b: Option<&SecretString>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.expose() == y.expose(),
        (None, None) => true,
        _ => false,
    }
}

fn build_openrouter_models_result(
    snapshot: &OpenRouterCatalogSnapshot,
    args: &GetOpenRouterModelsArgs,
    cached: bool,
    fetched_at_ms: Option<u64>,
) -> GetOpenRouterModelsResult {
    let total_count = snapshot.models.len();
    let coding_ready_count = snapshot.models.iter().filter(|m| m.coding_ready).count();
    let scope = args.scope.unwrap_or_default();
    let free_only = args.free_only.unwrap_or(false);

    let mut filtered = filter_openrouter_models(&snapshot.models, args.query.as_deref());
    if scope == OpenRouterCatalogScope::Coding {
        filtered.retain(|m| m.coding_ready);
    }
    if free_only {
        filtered.retain(|m| m.pricing.prompt == Some(0.0) && m.pricing.completion == Some(0.0));
    }

    GetOpenRouterModelsResult {
        models: filtered,
        total_count,
        coding_ready_count,
        zdr_fetched: snapshot.zdr_fetched,
        zdr_error: snapshot.zdr_error.clone(),
        cached,
        fetched_at_ms,
        curated_models: curated_openrouter_model_presets(),
    }
}

#[cfg(feature = "sqlite")]
fn is_rate_limit_error_message(message: &str) -> bool {
    message.to_ascii_lowercase().contains("rate limit")
}

#[cfg(feature = "sqlite")]
fn compute_openrouter_key_backoff_ms(error_streak: u32, err: &ProviderError) -> u64 {
    let shift = error_streak.saturating_sub(1).min(4);
    let mut backoff_ms = DEFAULT_OPENROUTER_KEY_POLL_MIN_INTERVAL_MS
        .saturating_mul(1u64 << shift)
        .min(MAX_OPENROUTER_KEY_BACKOFF_MS);
    if is_rate_limit_error_message(&err.to_string()) {
        backoff_ms = backoff_ms.max(DEFAULT_OPENROUTER_KEY_POLL_MIN_INTERVAL_MS.saturating_mul(2));
    }
    backoff_ms
}

#[cfg(feature = "sqlite")]
fn persist_openrouter_key_outcome(
    config_path: &std::path::Path,
    auth_store: &dyn AuthStore,
    tested_key: &str,
    tested_base_url: &str,
    next_allowed_poll_at_ms: u64,
    is_auth_error: bool,
    outcome: Result<&OpenRouterKeyInfo, &str>,
) -> Result<bool, CoreError> {
    let current_cfg = Config::load_or_default(config_path)?;
    let Some(current_creds) = auth_store.load_openrouter()? else {
        return Ok(false);
    };
    if current_creds.api_key.expose() != tested_key
        || normalize_binding_base_url(&current_cfg.providers.openrouter.base_url)
            != normalize_binding_base_url(tested_base_url)
        || current_creds.validate().is_err()
    {
        return Ok(false);
    }
    let usage_dir = current_cfg.effective_usage_dir()?;
    let store = OpenRouterQuotaStore::new(usage_dir)?;
    match outcome {
        Ok(info) => store.upsert_key_status(&info.to_status_record(next_allowed_poll_at_ms))?,
        Err(err_msg) => {
            if is_auth_error {
                store.clear_key_status()?;
            }
            store.record_poll_error(next_allowed_poll_at_ms, err_msg)?;
        }
    }
    Ok(true)
}

#[cfg(feature = "sqlite")]
fn persist_openrouter_model_prices(
    config_path: &std::path::Path,
    auth_store: &dyn AuthStore,
    expected_key: &str,
    expected_base_url: &str,
    records: &[OpenRouterModelPriceRecord],
) -> Result<(), CoreError> {
    if records.is_empty() {
        return Ok(());
    }
    let current_cfg = Config::load_or_default(config_path)?;
    let Some(current_creds) = auth_store.load_openrouter()? else {
        return Ok(());
    };
    if current_creds.api_key.expose() != expected_key
        || current_cfg.providers.openrouter.base_url != expected_base_url
        || current_creds.validate().is_err()
    {
        return Ok(());
    }
    let usage_dir = current_cfg.effective_usage_dir()?;
    let store = OpenRouterQuotaStore::new(usage_dir)?;
    store.upsert_model_prices(records)
}

impl CompanionUiServer {
    pub(crate) fn openrouter_probe_timeout(&self, cfg: &Config) -> Duration {
        self.options
            .test_connection_timeout_override
            .unwrap_or_else(|| {
                Duration::from_secs(
                    cfg.providers
                        .openrouter
                        .timeout_secs
                        .clamp(1, MAX_TEST_CONNECTION_TIMEOUT_SECS),
                )
            })
    }

    #[cfg(feature = "sqlite")]
    pub(crate) fn next_openrouter_poll_at_ms(
        &self,
        finish_ms: u64,
        result: &Result<OpenRouterKeyInfo, ProviderError>,
    ) -> u64 {
        match result {
            Ok(_) => finish_ms.saturating_add(DEFAULT_OPENROUTER_KEY_POLL_MIN_INTERVAL_MS),
            Err(err) => {
                let streak = self
                    .openrouter_key_error_streak
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1)
                    .min(5);
                finish_ms.saturating_add(compute_openrouter_key_backoff_ms(streak, err))
            }
        }
    }

    #[cfg(feature = "sqlite")]
    pub(crate) async fn persist_openrouter_key_result(
        &self,
        creds: &OpenRouterCredentials,
        base_url: &str,
        observed_at_ms: u64,
        next_allowed: u64,
        is_auth_error: bool,
        outcome: Result<OpenRouterKeyInfo, String>,
    ) {
        let tested_key = creds.api_key.expose().to_string();
        let tested_base_url = base_url.to_string();
        let fingerprint =
            compute_binding_fingerprint(&tested_key, normalize_binding_base_url(&tested_base_url));
        let write_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let slot = Arc::clone(&self.openrouter_key_status);
        let persist_res = tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            let outcome_ref = match &outcome {
                Ok(info) => Ok(info),
                Err(msg) => Err(msg.as_str()),
            };
            let current_cfg = Config::load_or_default(&config_path)?;
            let Some(current_creds) = auth_store.load_openrouter()? else {
                return Ok(());
            };
            if current_creds.api_key.expose() != tested_key
                || normalize_binding_base_url(&current_cfg.providers.openrouter.base_url)
                    != normalize_binding_base_url(&tested_base_url)
                || current_creds.validate().is_err()
            {
                return Ok(());
            }
            let _ = slot.ensure_binding(fingerprint);
            match &outcome {
                Ok(info) => {
                    let record = info.to_status_record(next_allowed);
                    let _ = slot.apply_success(
                        fingerprint,
                        None,
                        record,
                        info.fetched_at_ms.max(observed_at_ms),
                        next_allowed,
                    );
                }
                Err(msg) if is_auth_error => {
                    let _ = slot.clear_on_auth_error(
                        fingerprint,
                        None,
                        observed_at_ms,
                        next_allowed,
                        msg,
                        true,
                    );
                }
                Err(msg) => {
                    let _ = slot.apply_transient_error(
                        fingerprint,
                        None,
                        observed_at_ms,
                        next_allowed,
                        msg,
                    );
                }
            }
            let _ = persist_openrouter_key_outcome(
                &config_path,
                auth_store.as_ref(),
                &tested_key,
                &tested_base_url,
                next_allowed,
                is_auth_error,
                outcome_ref,
            )?;
            Ok(())
        })
        .await;
        drop(write_guard);
        match persist_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                self.openrouter_key_status
                    .log_error_transition("openrouter", classify_core_error_kind(&err));
            }
            Err(_) => {
                self.openrouter_key_status
                    .log_error_transition("openrouter", "task_join_error");
            }
        }
    }

    pub async fn get_openrouter_models(
        &self,
        args: GetOpenRouterModelsArgs,
    ) -> Result<GetOpenRouterModelsResult, String> {
        let (cfg, openrouter_creds) = self.load_openrouter_config_and_auth_blocking().await?;
        let force_refresh = args.force_refresh.unwrap_or(false);
        let timeout = self
            .options
            .test_connection_timeout_override
            .unwrap_or(DEFAULT_OPENROUTER_METADATA_TIMEOUT)
            .min(DEFAULT_OPENROUTER_METADATA_TIMEOUT);
        let base_url = cfg.providers.openrouter.base_url.clone();
        let api_key_opt = openrouter_creds.as_ref().map(|c| c.api_key.clone());
        let check_ms = current_epoch_ms();

        let existing_slot = {
            let guard = self
                .openrouter_catalog
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .filter(|slot| {
                    slot.base_url == base_url
                        && same_optional_secret(slot.api_key.as_ref(), api_key_opt.as_ref())
                })
                .map(|slot| {
                    let fresh = slot.is_fresh_at(check_ms, DEFAULT_OPENROUTER_CATALOG_TTL);
                    (slot.cache.clone(), slot.fetched_at_ms, fresh)
                })
        };

        let (cache, prev_fetched_at_ms, is_fresh) = match existing_slot {
            Some(found) => found,
            None => {
                // Build HTTP client & TLS roots outside the mutex.
                let provider = OpenRouterProvider::from_config_with_timeout(
                    &cfg.providers.openrouter,
                    openrouter_creds.as_ref(),
                    timeout,
                )
                .map_err(|err| err.to_string())?;
                let new_cache = provider.catalog_cache().clone();
                let mut guard = self
                    .openrouter_catalog
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let matches = guard.as_ref().is_some_and(|slot| {
                    slot.base_url == base_url
                        && same_optional_secret(slot.api_key.as_ref(), api_key_opt.as_ref())
                });
                if !matches {
                    *guard = Some(OpenRouterCatalogSlot {
                        base_url: base_url.clone(),
                        api_key: api_key_opt.clone(),
                        cache: new_cache,
                        fetched_at_ms: None,
                    });
                }
                let slot = guard
                    .as_ref()
                    .expect("openrouter_catalog slot initialized above");
                let fresh = slot.is_fresh_at(check_ms, DEFAULT_OPENROUTER_CATALOG_TTL);
                (slot.cache.clone(), slot.fetched_at_ms, fresh)
            }
        };

        if !force_refresh
            && is_fresh
            && let Some(cached_snapshot) = cache.cached_snapshot()
        {
            return Ok(build_openrouter_models_result(
                &cached_snapshot,
                &args,
                true,
                prev_fetched_at_ms,
            ));
        }

        match cache.force_refresh_snapshot().await {
            Ok(snapshot) => {
                let now_ms = current_epoch_ms();
                {
                    let mut guard = self
                        .openrouter_catalog
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(ref mut slot) = *guard
                        && slot.base_url == base_url
                        && same_optional_secret(slot.api_key.as_ref(), api_key_opt.as_ref())
                    {
                        slot.fetched_at_ms = Some(now_ms);
                    }
                }

                let records: Vec<OpenRouterModelPriceRecord> = snapshot
                    .models
                    .iter()
                    .map(|m| m.to_price_record(now_ms))
                    .collect();

                if let Some(ref metadata_cache) = self.options.openrouter_metadata_cache
                    && !records.is_empty()
                {
                    let mut guard = metadata_cache.write().unwrap_or_else(|e| e.into_inner());
                    for record in &records {
                        guard.insert(record.model_id.clone(), record.clone());
                    }
                }

                #[cfg(feature = "sqlite")]
                if let Some(ref creds) = openrouter_creds {
                    let expected_key = creds.api_key.expose().to_string();
                    let expected_base_url = base_url.clone();
                    let config_path = self.config_path.clone();
                    let auth_store = Arc::clone(&self.auth_store);
                    let persist_res = tokio::task::spawn_blocking(move || {
                        persist_openrouter_model_prices(
                            &config_path,
                            auth_store.as_ref(),
                            &expected_key,
                            &expected_base_url,
                            &records,
                        )
                    })
                    .await;
                    if let Ok(Err(err)) = persist_res {
                        tracing::debug!(
                            error = %err,
                            "OpenRouter catalog prices not persisted to openrouter-quota.db"
                        );
                    }
                }

                Ok(build_openrouter_models_result(
                    &snapshot,
                    &args,
                    false,
                    Some(now_ms),
                ))
            }
            Err(err) => {
                if !force_refresh && let Some(stale_snapshot) = cache.cached_snapshot() {
                    tracing::warn!(
                        error = %err,
                        stale_count = stale_snapshot.models.len(),
                        "OpenRouter /models refresh failed; returning stale cached catalog"
                    );
                    return Ok(build_openrouter_models_result(
                        &stale_snapshot,
                        &args,
                        true,
                        prev_fetched_at_ms,
                    ));
                }
                Err(err.to_string())
            }
        }
    }

    pub async fn get_openrouter_key(
        &self,
        args: GetOpenRouterKeyArgs,
    ) -> Result<GetOpenRouterKeyResult, String> {
        let (cfg, openrouter_creds) = self.load_openrouter_config_and_auth_blocking().await?;
        let Some(creds) = openrouter_creds else {
            #[cfg(feature = "sqlite")]
            self.openrouter_key_status.invalidate_and_clear();
            return Ok(GetOpenRouterKeyResult {
                configured: false,
                key_status: None,
                stale: false,
                last_error: None,
            });
        };
        if creds.validate().is_err() {
            #[cfg(feature = "sqlite")]
            self.openrouter_key_status.invalidate_and_clear();
            return Ok(GetOpenRouterKeyResult {
                configured: false,
                key_status: None,
                stale: false,
                last_error: Some("stored OpenRouter credentials are invalid".to_string()),
            });
        }

        let force_refresh = args.force_refresh.unwrap_or(false);
        let now_ms = current_epoch_ms();

        #[cfg(feature = "sqlite")]
        let fingerprint = compute_binding_fingerprint(
            creds.api_key.expose(),
            normalize_binding_base_url(&cfg.providers.openrouter.base_url),
        );
        #[cfg(feature = "sqlite")]
        let existing: Option<OpenRouterKeyStatusRecord> = {
            let (_changed, needs_l2_hydration) =
                self.openrouter_key_status.ensure_binding(fingerprint);
            if needs_l2_hydration {
                let cfg_for_read = cfg.clone();
                let read_res = tokio::task::spawn_blocking(
                    move || -> Result<Option<SwrQuotaL2Record<OpenRouterKeyStatusRecord>>, CoreError> {
                        let usage_dir = cfg_for_read.effective_usage_dir()?;
                        let Some(record) =
                            OpenRouterQuotaStore::new(usage_dir)?.load_key_status()?
                        else {
                            return Ok(None);
                        };
                        let has_snapshot = record.fetched_at_ms > 0;
                        Ok(Some(SwrQuotaL2Record {
                            fetched_at_ms: has_snapshot.then_some(record.fetched_at_ms),
                            next_allowed_poll_at_ms: record.next_allowed_poll_at_ms,
                            last_error: record.last_error.clone(),
                            last_attempt_at_ms: has_snapshot.then_some(record.fetched_at_ms),
                            value: has_snapshot.then_some(record),
                        }))
                    },
                )
                .await;
                match read_res {
                    Ok(Ok(record)) => {
                        self.openrouter_key_status
                            .hydrate_from_l2(fingerprint, record);
                    }
                    Ok(Err(err)) => {
                        self.openrouter_key_status
                            .log_error_transition("openrouter", classify_core_error_kind(&err));
                    }
                    Err(_) => {
                        self.openrouter_key_status
                            .log_error_transition("openrouter", "task_join_error");
                    }
                }
            }
            self.openrouter_key_status
                .snapshot(fingerprint)
                .and_then(|s| {
                    if let Some(mut record) = s.value {
                        record.next_allowed_poll_at_ms = s.next_allowed_poll_at_ms;
                        record.last_error = s.last_error;
                        Some(record)
                    } else if s.last_error.is_some() || s.next_allowed_poll_at_ms > 0 {
                        Some(OpenRouterKeyStatusRecord {
                            fetched_at_ms: 0,
                            next_allowed_poll_at_ms: s.next_allowed_poll_at_ms,
                            last_error: s.last_error,
                            ..OpenRouterKeyStatusRecord::default()
                        })
                    } else {
                        None
                    }
                })
        };
        #[cfg(not(feature = "sqlite"))]
        let existing: Option<OpenRouterKeyStatusSnapshot> = None;

        #[cfg(feature = "sqlite")]
        if let Some(ref record) = existing {
            let cooldown_active = now_ms < record.next_allowed_poll_at_ms;
            let in_hard_backoff = cooldown_active
                && record.last_error.is_some()
                && (self.openrouter_key_error_streak.load(Ordering::Relaxed)
                    >= OPENROUTER_HARD_BACKOFF_MIN_STREAK
                    || record.next_allowed_poll_at_ms.saturating_sub(now_ms)
                        > DEFAULT_OPENROUTER_KEY_POLL_MIN_INTERVAL_MS
                    || record
                        .last_error
                        .as_deref()
                        .is_some_and(is_rate_limit_error_message));
            if cooldown_active && (!force_refresh || in_hard_backoff) {
                let has_snapshot = record.fetched_at_ms > 0;
                return Ok(GetOpenRouterKeyResult {
                    configured: true,
                    key_status: has_snapshot
                        .then(|| OpenRouterKeyStatusSnapshot::from(record.clone())),
                    stale: !has_snapshot || record.last_error.is_some(),
                    last_error: record.last_error.clone(),
                });
            }
        }
        #[cfg(not(feature = "sqlite"))]
        let _ = force_refresh;

        let timeout = self.openrouter_probe_timeout(&cfg);
        let provider = OpenRouterProvider::from_config_with_timeout(
            &cfg.providers.openrouter,
            Some(&creds),
            timeout,
        )
        .map_err(|err| err.to_string())?;

        let key_result = provider.fetch_key_info().await;
        let finish_ms = current_epoch_ms().max(now_ms);

        match key_result {
            Ok(info) => {
                self.openrouter_key_error_streak.store(0, Ordering::Relaxed);
                let next_allowed =
                    finish_ms.saturating_add(DEFAULT_OPENROUTER_KEY_POLL_MIN_INTERVAL_MS);
                let snapshot = OpenRouterKeyStatusSnapshot::from_key_info(&info, next_allowed);

                #[cfg(feature = "sqlite")]
                self.persist_openrouter_key_result(
                    &creds,
                    &cfg.providers.openrouter.base_url,
                    finish_ms,
                    next_allowed,
                    false,
                    Ok(info),
                )
                .await;

                Ok(GetOpenRouterKeyResult {
                    configured: true,
                    key_status: Some(snapshot),
                    stale: false,
                    last_error: None,
                })
            }
            Err(err) => {
                let err_msg = err.to_string();
                let is_auth_error = matches!(err, ProviderError::NotAuthenticated(_));
                let streak = self
                    .openrouter_key_error_streak
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1)
                    .min(5);

                #[cfg(feature = "sqlite")]
                let next_allowed =
                    finish_ms.saturating_add(compute_openrouter_key_backoff_ms(streak, &err));
                #[cfg(not(feature = "sqlite"))]
                let _ = streak;

                #[cfg(feature = "sqlite")]
                self.persist_openrouter_key_result(
                    &creds,
                    &cfg.providers.openrouter.base_url,
                    finish_ms,
                    next_allowed,
                    is_auth_error,
                    Err(err_msg.clone()),
                )
                .await;

                #[cfg(feature = "sqlite")]
                let stale_snapshot = if is_auth_error {
                    None
                } else {
                    existing.filter(|r| r.fetched_at_ms > 0).map(|mut r| {
                        r.next_allowed_poll_at_ms = r.next_allowed_poll_at_ms.max(next_allowed);
                        r.last_error = Some(err_msg.clone());
                        OpenRouterKeyStatusSnapshot::from(r)
                    })
                };
                #[cfg(not(feature = "sqlite"))]
                let stale_snapshot = if is_auth_error { None } else { existing };

                Ok(GetOpenRouterKeyResult {
                    configured: true,
                    key_status: stale_snapshot,
                    stale: true,
                    last_error: Some(err_msg),
                })
            }
        }
    }
}
