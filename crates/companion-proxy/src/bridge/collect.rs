use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use companion_core::{CodexRateLimitsSnapshot, OllamaQuotaRecord, OpenRouterKeyStatusRecord};
use companion_providers::{DEFAULT_LOCAL_OLLAMA_CATALOG_TTL, OpenCodeGoUsageSnapshot};

use crate::ProxyState;
use crate::activity::TelemetryProvider;

use super::status::{
    build_antigravity_status, build_codex_status, build_gemini_status, build_ollama_local_status,
    build_ollama_status, build_opencode_go_status, build_openrouter_status,
};
use super::types::ProviderStatusEntry;

const SUBFETCH_TIMEOUT: Duration = Duration::from_millis(1_000);
const COLD_LOCAL_OLLAMA_TIMEOUT: Duration = Duration::from_millis(800);

pub(crate) fn current_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

#[derive(Default)]
struct BlockingQuotaLoads {
    codex_plan: Option<String>,
    codex_limits: Option<CodexRateLimitsSnapshot>,
    ollama_quota: Option<OllamaQuotaRecord>,
    openrouter_key_status: Option<OpenRouterKeyStatusRecord>,
}

pub(crate) async fn collect_providers(
    state: &ProxyState,
    client_ls_address: Option<&str>,
    include_unconfigured: bool,
) -> BTreeMap<String, ProviderStatusEntry> {
    let active = state.active_provider().await;

    let openrouter_need_catalog = active.openrouter_authenticated
        && active
            .openrouter_client
            .as_ref()
            .is_some_and(|c| !c.catalog_cache().is_fresh());

    let opencode_go_cache_snapshot = state.opencode_go_usage_cache().snapshot();
    let opencode_go_need_refresh =
        active.opencode_go_provider.is_some() && opencode_go_cache_snapshot.stale;

    let local_need_probe = active.ollama_local_enabled
        && active.ollama_local_client.is_some()
        && !state.local_ollama_catalog().is_fresh(
            &active.ollama_local_base_url,
            DEFAULT_LOCAL_OLLAMA_CATALOG_TTL,
        );

    let sidecar_fut = state.fetch_sidecar_snapshot_bounded(client_ls_address);

    let openrouter_fut = async {
        let client = active.openrouter_client.as_ref()?;
        if !openrouter_need_catalog {
            return client.catalog_cache().cached_snapshot();
        }
        match tokio::time::timeout(
            SUBFETCH_TIMEOUT,
            client.catalog_cache().get_or_refresh_snapshot(),
        )
        .await
        {
            Ok(Ok(snap)) => Some(snap),
            _ => client.catalog_cache().cached_snapshot(),
        }
    };

    let opencode_go_fut = async {
        let provider = active.opencode_go_provider.as_ref()?;
        if !provider.is_authenticated().await {
            return None;
        }
        if !opencode_go_need_refresh {
            return Some(opencode_go_cache_snapshot);
        }
        Some(
            state
                .opencode_go_usage_cache()
                .get_or_refresh_bounded(provider, SUBFETCH_TIMEOUT)
                .await,
        )
    };

    let local_ollama_fut = async {
        if local_need_probe && let Some(ref client) = active.ollama_local_client {
            let _ = client
                .discover_local_models(COLD_LOCAL_OLLAMA_TIMEOUT)
                .await;
        }
    };

    // Isolate the 3 quota DB reads into independent bounded tasks so one busy DB cannot
    // stall past SUBFETCH_TIMEOUT and blank the other two providers.
    let auth_store = std::sync::Arc::clone(state.auth_store());
    let codex_loader = state.codex_quota_loader().cloned();
    let ollama_loader = state.ollama_quota_loader().cloned();
    let openrouter_loader = state.openrouter_key_status_loader().cloned();
    let codex_auth = active.codex_authenticated;
    let ollama_auth = active.ollama_authenticated;
    let openrouter_auth = active.openrouter_authenticated;
    let codex_db_fut = async {
        if !codex_auth {
            return (None, None);
        }
        let handle = tokio::task::spawn_blocking(move || {
            let mut plan = None;
            let mut limits = None;
            if let Ok(Some(creds)) = auth_store.load_codex() {
                plan = creds.plan_type.clone();
                if let (Some(binding), Some(loader)) = (creds.quota_binding, codex_loader) {
                    limits = loader(&binding);
                }
            }
            (plan, limits)
        });
        tokio::time::timeout(SUBFETCH_TIMEOUT, handle)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or((None, None))
    };
    let ollama_db_fut = async {
        let loader = ollama_loader.filter(|_| ollama_auth)?;
        let handle = tokio::task::spawn_blocking(move || loader());
        tokio::time::timeout(SUBFETCH_TIMEOUT, handle)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    };
    let openrouter_db_fut = async {
        let loader = openrouter_loader.filter(|_| openrouter_auth)?;
        let handle = tokio::task::spawn_blocking(move || loader());
        tokio::time::timeout(SUBFETCH_TIMEOUT, handle)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    };

    let (
        sidecar,
        openrouter_catalog,
        opencode_go_usage_opt,
        _,
        (codex_plan, codex_limits),
        ollama_quota,
        openrouter_key_status,
    ) = tokio::join!(
        sidecar_fut,
        openrouter_fut,
        opencode_go_fut,
        local_ollama_fut,
        codex_db_fut,
        ollama_db_fut,
        openrouter_db_fut
    );
    let blocking_loads = BlockingQuotaLoads {
        codex_plan,
        codex_limits,
        ollama_quota,
        openrouter_key_status,
    };

    let now_ms = current_epoch_ms();
    let now_utc_s = now_ms / 1_000;
    let mut providers = BTreeMap::new();

    // 1. Built-in Antigravity (via Desktop Sidecar LS snapshot)
    let agy_sub = sidecar
        .as_ref()
        .and_then(|s| s.antigravity_subscription.as_ref());
    let has_builtin_models = sidecar.as_ref().is_some_and(|s| s.ls_connected);
    let agy_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::Antigravity, now_ms);
    if agy_sub.is_some() || has_builtin_models || include_unconfigured {
        let entry = build_antigravity_status(agy_sub, has_builtin_models, &agy_err);
        providers.insert("antigravity".to_string(), entry);
    }

    // 2. OpenAI Codex
    let codex_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::OpenAiCodex, now_ms);
    if active.codex_authenticated || include_unconfigured {
        let entry = build_codex_status(
            active.codex_authenticated,
            blocking_loads.codex_plan,
            blocking_loads.codex_limits.as_ref(),
            &codex_err,
            now_ms,
        );
        providers.insert("openai-codex".to_string(), entry);
    }

    // 3. OpenCode Go
    let ocgo_authenticated = opencode_go_usage_opt.is_some();
    let effective_ocgo_usage = if ocgo_authenticated {
        pick_fresher_ocgo_usage(
            opencode_go_usage_opt,
            sidecar.as_ref().and_then(|s| s.opencode_go_usage.clone()),
        )
    } else {
        None
    };
    let ocgo_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::OpenCodeGo, now_ms);
    if ocgo_authenticated || include_unconfigured {
        let entry = build_opencode_go_status(
            ocgo_authenticated,
            effective_ocgo_usage.as_ref(),
            &ocgo_err,
            now_utc_s,
        );
        providers.insert("opencode-go".to_string(), entry);
    }

    // 4. OpenRouter
    let openrouter_zdr_verified = openrouter_catalog.as_ref().is_some_and(|c| c.zdr_fetched);
    let openrouter_observed_ms = active
        .openrouter_client
        .as_ref()
        .and_then(|c| c.catalog_cache().cached_fetched_at_ms());
    let or_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::OpenRouter, now_ms);
    if active.openrouter_authenticated || include_unconfigured {
        let entry = build_openrouter_status(
            active.openrouter_authenticated,
            active.openrouter_zdr_only,
            openrouter_zdr_verified,
            blocking_loads.openrouter_key_status.as_ref(),
            openrouter_observed_ms,
            &or_err,
            now_ms,
        );
        providers.insert("openrouter".to_string(), entry);
    }

    // 5. Ollama Cloud
    let ollama_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::Ollama, now_ms);
    if active.ollama_authenticated || include_unconfigured {
        let entry = build_ollama_status(
            active.ollama_authenticated,
            blocking_loads.ollama_quota.as_ref(),
            &ollama_err,
            now_ms,
        );
        providers.insert("ollama".to_string(), entry);
    }

    // 6. Ollama Local
    let local_snap = state.local_ollama_catalog().snapshot();
    let local_fetched_at_ms = state.local_ollama_catalog().fetched_at_ms();
    let local_stale = !state.local_ollama_catalog().is_fresh(
        &active.ollama_local_base_url,
        DEFAULT_LOCAL_OLLAMA_CATALOG_TTL,
    );
    let local_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::OllamaLocal, now_ms);
    if active.ollama_local_enabled || include_unconfigured {
        let entry = build_ollama_local_status(
            active.ollama_local_enabled,
            local_fetched_at_ms,
            local_stale,
            local_snap.last_error.is_some(),
            &local_err,
        );
        providers.insert("ollama-local".to_string(), entry);
    }

    // 7. Gemini AI Studio BYOM
    let gemini_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::Gemini, now_ms);
    if active.has_configured_api_key || include_unconfigured {
        let entry = build_gemini_status(active.has_configured_api_key, &gemini_err);
        providers.insert("gemini".to_string(), entry);
    }

    providers
}

fn pick_fresher_ocgo_usage(
    proxy_snap: Option<OpenCodeGoUsageSnapshot>,
    sidecar_snap: Option<OpenCodeGoUsageSnapshot>,
) -> Option<OpenCodeGoUsageSnapshot> {
    let is_healthy = |snap: &OpenCodeGoUsageSnapshot| !snap.last_failed && snap.usage.is_some();
    match (proxy_snap, sidecar_snap) {
        (Some(p), Some(s)) => match (is_healthy(&p), is_healthy(&s)) {
            (true, false) => Some(p),
            (false, true) => Some(s),
            _ => {
                if (!s.stale && p.stale)
                    || s.observed_at_utc.unwrap_or(0) > p.observed_at_utc.unwrap_or(0)
                {
                    Some(s)
                } else {
                    Some(p)
                }
            }
        },
        (Some(p), None) => Some(p),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}
