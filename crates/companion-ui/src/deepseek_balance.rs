use std::sync::Arc;
use std::time::Duration;

use companion_core::{
    Config, CustomEndpointConfig, CustomEndpointsCredentials, RedactedCustomEndpointConfig,
    SecretString, is_placeholder_api_key,
};
use companion_providers::{
    DEFAULT_DEEPSEEK_BALANCE_TIMEOUT, DeepSeekBalanceSnapshot, fetch_deepseek_balance,
    is_deepseek_balance_auth_error, is_deepseek_official_host,
};

use crate::server::{CompanionUiServer, LoadedConfigAndAuth};
use crate::swr_quota::{compute_binding_fingerprint, normalize_binding_base_url};
use crate::tools::current_epoch_ms;
use crate::types::{DeepSeekBalanceStatus, SettingsSnapshot};

pub const DEFAULT_DEEPSEEK_BALANCE_TTL_MS: u64 = 120_000;
pub const DEEPSEEK_TRANSIENT_ERROR_BACKOFF_MS: u64 = 15_000;

/// Selects the promoted DeepSeek custom endpoint using the exact same rule as the Aux Panel UI:
/// official `deepseek.com` / `*.deepseek.com` `base_url`, tie-broken by:
/// `id == "deepseek"` -> `preset == "deepseek"` -> first matching endpoint.
pub(crate) fn find_promoted_deepseek_endpoint(
    endpoints: &[CustomEndpointConfig],
) -> Option<&CustomEndpointConfig> {
    let official: Vec<&CustomEndpointConfig> = endpoints
        .iter()
        .filter(|ep| is_deepseek_official_host(&ep.base_url))
        .collect();
    official
        .iter()
        .copied()
        .find(|ep| ep.id == "deepseek")
        .or_else(|| {
            official
                .iter()
                .copied()
                .find(|ep| ep.preset.as_deref() == Some("deepseek"))
        })
        .or_else(|| official.first().copied())
}

fn find_promoted_deepseek_redacted(
    endpoints: &[RedactedCustomEndpointConfig],
) -> Option<&RedactedCustomEndpointConfig> {
    let official: Vec<&RedactedCustomEndpointConfig> = endpoints
        .iter()
        .filter(|ep| is_deepseek_official_host(&ep.base_url))
        .collect();
    official
        .iter()
        .copied()
        .find(|ep| ep.id == "deepseek")
        .or_else(|| {
            official
                .iter()
                .copied()
                .find(|ep| ep.preset.as_deref() == Some("deepseek"))
        })
        .or_else(|| official.first().copied())
}

pub(crate) fn resolve_pollable_deepseek_endpoint<'a>(
    cfg: &'a Config,
    creds: Option<&'a CustomEndpointsCredentials>,
) -> Option<(&'a CustomEndpointConfig, SecretString)> {
    let ep = find_promoted_deepseek_endpoint(&cfg.providers.custom_endpoints)?;
    if !ep.enabled {
        return None;
    }
    let key = creds?.get(&ep.id)?;
    let raw = key.expose();
    if raw.trim().is_empty() || is_placeholder_api_key(raw) {
        return None;
    }
    Some((ep, key.clone()))
}

fn deepseek_binding_fingerprint(
    endpoint_id: &str,
    base_url: &str,
    api_key: &SecretString,
) -> [u8; 32] {
    let scope = format!("{endpoint_id}\n{}", normalize_binding_base_url(base_url));
    compute_binding_fingerprint(api_key.expose(), &scope)
}

impl CompanionUiServer {
    pub(crate) fn read_deepseek_balance(
        &self,
        cfg: &Config,
        custom_endpoints_creds: Option<&CustomEndpointsCredentials>,
    ) -> Option<DeepSeekBalanceStatus> {
        let Some((ep, key)) = resolve_pollable_deepseek_endpoint(cfg, custom_endpoints_creds)
        else {
            self.deepseek_balance.invalidate_and_clear();
            return None;
        };
        let fingerprint = deepseek_binding_fingerprint(&ep.id, &ep.base_url, &key);
        let _ = self.deepseek_balance.ensure_binding(fingerprint);
        let snap = self.deepseek_balance.snapshot(fingerprint)?;
        if snap.value.is_none()
            && !snap.refreshing
            && snap.last_error.is_none()
            && snap.next_allowed_poll_at_ms == 0
        {
            return None;
        }
        Some(DeepSeekBalanceStatus {
            snapshot: snap.value,
            last_error: snap.last_error,
            fetched_at_ms: snap.fetched_at_ms,
            last_attempt_at_ms: snap.last_attempt_at_ms,
            refreshing: snap.refreshing,
        })
    }

    /// Triggers a non-blocking single-flight background refresh for the promoted DeepSeek
    /// endpoint's account balance when the L1 SWR slot is due.
    pub fn schedule_deepseek_balance_refresh(self: &Arc<Self>, snapshot: &mut SettingsSnapshot) {
        let promoted = find_promoted_deepseek_redacted(&snapshot.config.providers.custom_endpoints);
        let pollable = promoted.is_some_and(|ep| ep.enabled && ep.api_key_configured);
        if !pollable {
            self.deepseek_balance.invalidate_and_clear();
            snapshot.deepseek_balance = None;
            return;
        }

        let now_ms = current_epoch_ms();
        if let Some((fingerprint, generation)) = self.deepseek_balance.begin_refresh_current(now_ms)
        {
            let ui = Arc::clone(self);
            let slot = Arc::clone(&self.deepseek_balance);
            let handle = tokio::spawn(async move {
                let _guard = slot.refresh_reset_guard(generation);
                let _flight = slot.single_flight().lock().await;
                if !slot.is_generation_current(fingerprint, generation) {
                    return;
                }
                ui.poll_deepseek_balance_inner(Some((fingerprint, generation)), false)
                    .await;
            });
            self.deepseek_balance
                .attach_abort_handle(generation, handle.abort_handle());
        }

        if self.deepseek_balance.is_refreshing() {
            match snapshot.deepseek_balance.as_mut() {
                Some(bal) => bal.refreshing = true,
                None => {
                    snapshot.deepseek_balance = Some(DeepSeekBalanceStatus {
                        refreshing: true,
                        ..Default::default()
                    });
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn poll_deepseek_balance_if_due(&self) {
        self.poll_deepseek_balance_inner(None, false).await;
    }

    pub(crate) async fn poll_deepseek_balance_force(&self) {
        let _flight = self.deepseek_balance.single_flight().lock().await;
        self.poll_deepseek_balance_inner(None, true).await;
    }

    async fn fetch_deepseek_balance_for_server(
        &self,
        base_url: &str,
        api_key: &SecretString,
        endpoint_id: &str,
    ) -> Result<DeepSeekBalanceSnapshot, String> {
        #[cfg(test)]
        if let Some(ref override_url) = self.options.deepseek_balance_url_override {
            let timeout = self
                .options
                .test_connection_timeout_override
                .unwrap_or(DEFAULT_DEEPSEEK_BALANCE_TIMEOUT);
            return companion_providers::fetch_deepseek_balance_from_url(
                override_url,
                api_key,
                endpoint_id,
                timeout,
            )
            .await;
        }
        let _ = DEFAULT_DEEPSEEK_BALANCE_TIMEOUT;
        let _ = Duration::ZERO;
        fetch_deepseek_balance(base_url, api_key, endpoint_id).await
    }

    async fn poll_deepseek_balance_inner(
        &self,
        expected_binding: Option<([u8; 32], u64)>,
        force: bool,
    ) {
        let Ok(LoadedConfigAndAuth {
            cfg,
            custom_endpoints_creds,
            ..
        }) = self.load_config_and_auth_blocking().await
        else {
            return;
        };

        let Some((ep, key)) =
            resolve_pollable_deepseek_endpoint(&cfg, custom_endpoints_creds.as_ref())
        else {
            self.deepseek_balance.invalidate_and_clear();
            return;
        };

        let endpoint_id = ep.id.clone();
        let base_url = ep.base_url.clone();
        let fingerprint = deepseek_binding_fingerprint(&endpoint_id, &base_url, &key);
        let expected_gen = match expected_binding {
            Some((expected_fp, expected_gen)) => {
                if expected_fp != fingerprint
                    || !self
                        .deepseek_balance
                        .is_generation_current(expected_fp, expected_gen)
                {
                    return;
                }
                Some(expected_gen)
            }
            None => {
                let _ = self.deepseek_balance.ensure_binding(fingerprint);
                None
            }
        };

        if !force {
            let now_ms = current_epoch_ms();
            let l1_due = self
                .deepseek_balance
                .snapshot(fingerprint)
                .is_none_or(|s| now_ms >= s.next_allowed_poll_at_ms);
            if !l1_due {
                return;
            }
        }

        let fetch_start_ms = current_epoch_ms();
        let result = self
            .fetch_deepseek_balance_for_server(&base_url, &key, &endpoint_id)
            .await;
        let finish_ms = current_epoch_ms().max(fetch_start_ms);

        // Re-verify persisted config/key under config_write_lock so a stale fetch cannot
        // repopulate a cleared or rotated endpoint.
        let write_guard = self.config_write_lock.lock().await;
        if let Some(generation) = expected_gen
            && !self
                .deepseek_balance
                .is_generation_current(fingerprint, generation)
        {
            drop(write_guard);
            return;
        }
        let Ok(LoadedConfigAndAuth {
            cfg: current_cfg,
            custom_endpoints_creds: current_creds,
            ..
        }) = self.load_config_and_auth_blocking().await
        else {
            drop(write_guard);
            return;
        };
        let still_matches = resolve_pollable_deepseek_endpoint(
            &current_cfg,
            current_creds.as_ref(),
        )
        .is_some_and(|(cur_ep, cur_key)| {
            deepseek_binding_fingerprint(&cur_ep.id, &cur_ep.base_url, &cur_key) == fingerprint
        });
        if !still_matches {
            self.deepseek_balance.invalidate_and_clear();
            drop(write_guard);
            return;
        }

        let abort_in_flight = expected_binding.is_none();
        match &result {
            Ok(snapshot) => {
                let next_allowed_ms = finish_ms.saturating_add(DEFAULT_DEEPSEEK_BALANCE_TTL_MS);
                let _ = self.deepseek_balance.apply_success(
                    fingerprint,
                    expected_gen,
                    snapshot.clone(),
                    finish_ms,
                    next_allowed_ms,
                );
            }
            Err(err) if is_deepseek_balance_auth_error(err) => {
                let next_allowed_ms = finish_ms.saturating_add(DEEPSEEK_TRANSIENT_ERROR_BACKOFF_MS);
                let _ = self.deepseek_balance.clear_on_auth_error(
                    fingerprint,
                    expected_gen,
                    finish_ms,
                    next_allowed_ms,
                    err,
                    abort_in_flight,
                );
            }
            Err(err) => {
                let next_allowed_ms = finish_ms.saturating_add(DEEPSEEK_TRANSIENT_ERROR_BACKOFF_MS);
                let _ = self.deepseek_balance.apply_transient_error(
                    fingerprint,
                    expected_gen,
                    finish_ms,
                    next_allowed_ms,
                    err,
                );
            }
        }
        drop(write_guard);
    }
}
