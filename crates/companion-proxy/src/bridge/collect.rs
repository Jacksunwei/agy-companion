use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use companion_core::{
    CodexRateLimitsSnapshot, LocalOllamaModelInfo, OllamaQuotaRecord, OpenRouterKeyStatusRecord,
    OpenRouterModelPriceRecord,
};
use companion_providers::{
    DEFAULT_LOCAL_OLLAMA_CATALOG_TTL, OpenCodeGoUsageSnapshot, OpenRouterCatalogSnapshot,
    has_colon_modifier,
};

use crate::ProxyState;
use crate::activity::TelemetryProvider;

use super::status::{
    build_antigravity_status, build_codex_status, build_gemini_status, build_ollama_local_status,
    build_ollama_status, build_opencode_go_status, build_openrouter_status,
};
use super::types::{McpDispatchInfo, ProviderStatusEntry, SidecarLsModelEntry, SidecarLsSnapshot};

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

/// Plain configuration snapshot decoupled from live HTTP clients so both the
/// `:24141` bridge and the offline CLI fallback share identical projection logic.
#[derive(Debug, Clone, Default)]
pub struct BridgeConfigSnapshot {
    pub codex_authenticated: bool,
    pub codex_enabled_models: Vec<String>,
    pub opencode_go_enabled_models: Vec<String>,
    pub openrouter_authenticated: bool,
    pub openrouter_zdr_only: bool,
    pub openrouter_enabled_models: Vec<String>,
    pub ollama_authenticated: bool,
    pub ollama_enabled_models: Vec<String>,
    pub ollama_local_enabled: bool,
    pub ollama_local_num_ctx: Option<u64>,
    pub ollama_local_enabled_models: Vec<String>,
    pub has_configured_api_key: bool,
    pub enabled_models: Vec<String>,
}

impl BridgeConfigSnapshot {
    pub(crate) fn from_active(active: &crate::ActiveProvider) -> Self {
        Self {
            codex_authenticated: active.codex_authenticated,
            codex_enabled_models: active.codex_enabled_models.clone(),
            opencode_go_enabled_models: active.opencode_go_enabled_models.clone(),
            openrouter_authenticated: active.openrouter_authenticated,
            openrouter_zdr_only: active.openrouter_zdr_only,
            openrouter_enabled_models: active.openrouter_enabled_models.clone(),
            ollama_authenticated: active.ollama_authenticated,
            ollama_enabled_models: active.ollama_enabled_models.clone(),
            ollama_local_enabled: active.ollama_local_enabled,
            ollama_local_num_ctx: active.ollama_local_num_ctx,
            ollama_local_enabled_models: active.ollama_local_enabled_models.clone(),
            has_configured_api_key: active.has_configured_api_key,
            enabled_models: active.enabled_models.clone(),
        }
    }
}

pub struct BridgeSnapshot {
    pub config: BridgeConfigSnapshot,
    pub dispatch: McpDispatchInfo,
    pub sidecar: Option<SidecarLsSnapshot>,
    pub providers: BTreeMap<String, ProviderStatusEntry>,
    pub provider_ready: [bool; TelemetryProvider::COUNT],
    pub provider_exhausted: [bool; TelemetryProvider::COUNT],
    pub opencode_go_authenticated: bool,
    pub openrouter_catalog: Option<OpenRouterCatalogSnapshot>,
    pub openrouter_metadata: HashMap<String, OpenRouterModelPriceRecord>,
    pub openrouter_zdr_verified: bool,
    pub local_ollama_models: Vec<LocalOllamaModelInfo>,
    pub local_ollama_by_id: HashMap<String, LocalOllamaModelInfo>,
    pub ls_by_url: HashMap<String, SidecarLsModelEntry>,
}

fn compute_dispatch(
    sidecar: Option<&SidecarLsSnapshot>,
    client_hook_active: bool,
) -> McpDispatchInfo {
    match sidecar {
        Some(snap) => {
            if !snap.hybrid_active {
                McpDispatchInfo {
                    mode: "hybrid_inactive".to_string(),
                    ls_hydrated: false,
                    hybrid_active: false,
                    proxy_reachable: true,
                    issue: Some("hybrid_inactive_reopen_needed".to_string()),
                }
            } else if snap.ls_connected {
                McpDispatchInfo {
                    mode: "desktop_ls".to_string(),
                    ls_hydrated: snap.ls_hydrated,
                    hybrid_active: true,
                    proxy_reachable: true,
                    issue: None,
                }
            } else {
                McpDispatchInfo {
                    mode: "cli_proxy".to_string(),
                    ls_hydrated: false,
                    hybrid_active: true,
                    proxy_reachable: true,
                    issue: Some("ls_not_connected_cli_mode".to_string()),
                }
            }
        }
        None => McpDispatchInfo {
            mode: "cli_proxy".to_string(),
            ls_hydrated: false,
            hybrid_active: client_hook_active,
            proxy_reachable: true,
            issue: Some("ls_not_connected_cli_mode".to_string()),
        },
    }
}

pub(crate) async fn collect_bridge_data(
    state: &ProxyState,
    client_ls_address: Option<&str>,
    client_hook_active: bool,
    include_unconfigured: bool,
) -> BridgeSnapshot {
    let active = state.active_provider().await;

    let openrouter_need_catalog = active.openrouter_authenticated
        && active
            .openrouter_client
            .as_ref()
            .is_some_and(|c| !c.catalog_cache().is_fresh());

    let opencode_go_cache_snapshot = state.opencode_go_usage_cache().snapshot();
    let opencode_go_need_refresh = active.opencode_go_provider.is_some()
        && opencode_go_cache_snapshot.stale
        && !active.opencode_go_enabled_models.is_empty();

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

    let auth_store = std::sync::Arc::clone(state.auth_store());
    let codex_loader = state.codex_quota_loader().cloned();
    let ollama_loader = state.ollama_quota_loader().cloned();
    let openrouter_loader = state.openrouter_key_status_loader().cloned();
    let codex_auth = active.codex_authenticated;
    let ollama_auth = active.ollama_authenticated;
    let openrouter_auth = active.openrouter_authenticated;
    let blocking_fut = async {
        let handle = tokio::task::spawn_blocking(move || {
            let mut loads = BlockingQuotaLoads::default();
            if codex_auth && let Ok(Some(creds)) = auth_store.load_codex() {
                loads.codex_plan = creds.plan_type.clone();
                if let (Some(binding), Some(loader)) = (creds.quota_binding, codex_loader) {
                    loads.codex_limits = loader(&binding);
                }
            }
            if ollama_auth && let Some(loader) = ollama_loader {
                loads.ollama_quota = loader();
            }
            if openrouter_auth && let Some(loader) = openrouter_loader {
                loads.openrouter_key_status = loader();
            }
            loads
        });
        tokio::time::timeout(SUBFETCH_TIMEOUT, handle)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };

    let (sidecar, openrouter_catalog, opencode_go_usage_opt, _, blocking_loads) = tokio::join!(
        sidecar_fut,
        openrouter_fut,
        opencode_go_fut,
        local_ollama_fut,
        blocking_fut
    );

    let openrouter_metadata = if active.openrouter_authenticated
        && openrouter_catalog.is_none()
        && !active.openrouter_enabled_models.is_empty()
    {
        state
            .snapshot_openrouter_metadata(&active.openrouter_enabled_models)
            .await
    } else {
        HashMap::new()
    };

    let now_ms = current_epoch_ms();
    let now_utc_s = now_ms / 1_000;
    let dispatch = compute_dispatch(sidecar.as_ref(), client_hook_active);

    let mut providers = BTreeMap::new();
    let mut provider_ready = [false; TelemetryProvider::COUNT];
    let mut provider_exhausted = [false; TelemetryProvider::COUNT];

    // 1. Antigravity built-in
    let agy_sub = sidecar
        .as_ref()
        .and_then(|s| s.antigravity_subscription.as_ref());
    let has_builtin_models = sidecar.as_ref().is_some_and(|s| {
        dispatch.ls_hydrated
            && s.models.iter().any(|m| {
                !m.model_url
                    .as_deref()
                    .is_some_and(|u| u.starts_with("gemini-api://"))
                    && !m
                        .model_id
                        .as_deref()
                        .is_some_and(|id| id.starts_with("companion/"))
            })
    });
    let agy_configured = agy_sub.is_some() || has_builtin_models;
    let agy_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::Antigravity, now_ms);
    let agy_in_flight = state.provider_in_flight_count(TelemetryProvider::Antigravity);
    if agy_configured || include_unconfigured {
        let entry = build_antigravity_status(
            agy_sub,
            has_builtin_models,
            agy_in_flight,
            &agy_err,
            now_utc_s,
        );
        provider_ready[TelemetryProvider::Antigravity.index()] = entry.ready;
        provider_exhausted[TelemetryProvider::Antigravity.index()] = entry.headroom == "exhausted";
        providers.insert("antigravity".to_string(), entry);
    }

    // 2. OpenAI Codex
    let codex_configured = active.codex_authenticated && !active.codex_enabled_models.is_empty();
    let codex_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::OpenAiCodex, now_ms);
    let codex_in_flight = state.provider_in_flight_count(TelemetryProvider::OpenAiCodex);
    if codex_configured || active.codex_authenticated || include_unconfigured {
        let entry = build_codex_status(
            active.codex_authenticated,
            blocking_loads.codex_plan,
            blocking_loads.codex_limits.as_ref(),
            codex_in_flight,
            &codex_err,
            now_ms,
        );
        provider_ready[TelemetryProvider::OpenAiCodex.index()] = entry.ready;
        provider_exhausted[TelemetryProvider::OpenAiCodex.index()] = entry.headroom == "exhausted";
        providers.insert("openai-codex".to_string(), entry);
    }

    // 3. OpenCode Go
    let ocgo_authenticated = opencode_go_usage_opt.is_some();
    let effective_ocgo_usage = pick_fresher_ocgo_usage(
        opencode_go_usage_opt,
        sidecar.as_ref().and_then(|s| s.opencode_go_usage.clone()),
    );
    let ocgo_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::OpenCodeGo, now_ms);
    let ocgo_in_flight = state.provider_in_flight_count(TelemetryProvider::OpenCodeGo);
    if ocgo_authenticated || include_unconfigured {
        let entry = build_opencode_go_status(
            ocgo_authenticated,
            effective_ocgo_usage.as_ref(),
            ocgo_in_flight,
            &ocgo_err,
            now_utc_s,
        );
        provider_ready[TelemetryProvider::OpenCodeGo.index()] = entry.ready;
        provider_exhausted[TelemetryProvider::OpenCodeGo.index()] = entry.headroom == "exhausted";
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
    let or_in_flight = state.provider_in_flight_count(TelemetryProvider::OpenRouter);
    if active.openrouter_authenticated || include_unconfigured {
        let has_free_model = active
            .openrouter_enabled_models
            .iter()
            .any(|id| has_colon_modifier(id, "free"));
        let entry = build_openrouter_status(
            active.openrouter_authenticated,
            active.openrouter_zdr_only,
            openrouter_zdr_verified,
            has_free_model,
            blocking_loads.openrouter_key_status.as_ref(),
            openrouter_observed_ms,
            or_in_flight,
            &or_err,
            now_ms,
        );
        provider_ready[TelemetryProvider::OpenRouter.index()] = entry.ready;
        provider_exhausted[TelemetryProvider::OpenRouter.index()] = entry.headroom == "exhausted";
        providers.insert("openrouter".to_string(), entry);
    }

    // 5. Ollama Cloud
    let ollama_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::Ollama, now_ms);
    let ollama_in_flight = state.provider_in_flight_count(TelemetryProvider::Ollama);
    if active.ollama_authenticated || include_unconfigured {
        let entry = build_ollama_status(
            active.ollama_authenticated,
            blocking_loads.ollama_quota.as_ref(),
            ollama_in_flight,
            &ollama_err,
            now_ms,
        );
        provider_ready[TelemetryProvider::Ollama.index()] = entry.ready;
        provider_exhausted[TelemetryProvider::Ollama.index()] = entry.headroom == "exhausted";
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
    let local_in_flight = state.provider_in_flight_count(TelemetryProvider::OllamaLocal);
    if active.ollama_local_enabled || include_unconfigured {
        let entry = build_ollama_local_status(
            active.ollama_local_enabled,
            local_fetched_at_ms,
            local_stale,
            local_snap.last_error.is_some(),
            local_in_flight,
            &local_err,
        );
        provider_ready[TelemetryProvider::OllamaLocal.index()] = entry.ready;
        provider_exhausted[TelemetryProvider::OllamaLocal.index()] = false;
        providers.insert("ollama-local".to_string(), entry);
    }

    // 7. Gemini AI Studio BYOM
    let gemini_err = state
        .stats()
        .provider_error_snapshot_at(TelemetryProvider::Gemini, now_ms);
    let gemini_in_flight = state.provider_in_flight_count(TelemetryProvider::Gemini);
    if active.has_configured_api_key || include_unconfigured {
        let entry =
            build_gemini_status(active.has_configured_api_key, gemini_in_flight, &gemini_err);
        provider_ready[TelemetryProvider::Gemini.index()] = entry.ready;
        provider_exhausted[TelemetryProvider::Gemini.index()] = false;
        providers.insert("gemini".to_string(), entry);
    }

    let mut local_ollama_by_id = HashMap::with_capacity(local_snap.models.len());
    for info in &local_snap.models {
        local_ollama_by_id.insert(info.id.clone(), info.clone());
    }

    let mut ls_by_url = HashMap::new();
    if dispatch.ls_hydrated
        && let Some(ref snap) = sidecar
    {
        for entry in &snap.models {
            if let Some(ref url) = entry.model_url {
                let replace = ls_by_url.get(url).is_none_or(|prev: &SidecarLsModelEntry| {
                    (!prev.in_client_configs || prev.disabled)
                        && entry.in_client_configs
                        && !entry.disabled
                });
                if replace {
                    ls_by_url.insert(url.clone(), entry.clone());
                }
            }
        }
    }

    BridgeSnapshot {
        config: BridgeConfigSnapshot::from_active(&active),
        dispatch,
        sidecar,
        providers,
        provider_ready,
        provider_exhausted,
        opencode_go_authenticated: ocgo_authenticated,
        openrouter_catalog,
        openrouter_metadata,
        openrouter_zdr_verified,
        local_ollama_models: local_snap.models,
        local_ollama_by_id,
        ls_by_url,
    }
}

fn pick_fresher_ocgo_usage(
    proxy_snap: Option<OpenCodeGoUsageSnapshot>,
    sidecar_snap: Option<OpenCodeGoUsageSnapshot>,
) -> Option<OpenCodeGoUsageSnapshot> {
    match (proxy_snap, sidecar_snap) {
        (Some(p), Some(s)) => {
            if (!s.stale && p.stale)
                || s.observed_at_utc.unwrap_or(0) > p.observed_at_utc.unwrap_or(0)
            {
                Some(s)
            } else {
                Some(p)
            }
        }
        (Some(p), None) => Some(p),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}
