use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use companion_core::codex_quota::CodexQuotaStore;
use companion_core::fs_safe;
use companion_core::{
    AuthStore, CURATED_CODEX_MODELS, CURATED_GEMINI_MODELS, CURATED_OLLAMA_MODELS,
    CURATED_OPENROUTER_MODELS, CanonicalModelRef, CodexRateLimitsSnapshot,
    DEFAULT_GEMINI_CONTEXT_WINDOW, FALLBACK_CODEX_CONTEXT_WINDOW, FALLBACK_OLLAMA_CONTEXT_WINDOW,
    FALLBACK_OPENROUTER_CONTEXT_WINDOW, FileAuthStore, OLLAMA_QUOTA_DB_FILENAME,
    OPENROUTER_QUOTA_DB_FILENAME, OllamaLegacyQuotaWindow, OllamaQuotaRecord, OllamaQuotaStore,
    OllamaThinkingSupport, OpenCodeGoModelInfo, OpenRouterKeyStatusRecord,
    OpenRouterModelPriceRecord, OpenRouterQuotaStore, ProviderId, RoutingEffort,
    encode_routing_slug, find_curated_codex_model, find_curated_ollama_model,
    find_curated_openrouter_model, find_opencode_go_model, is_placeholder_api_key,
    is_supported_gemini_model, normalize_ollama_config_model_id,
    normalize_openrouter_config_model_id, opencode_go_catalog, opencode_go_default_effort,
    opencode_go_model_available, opencode_go_picker_efforts, opencode_go_upstream_model,
    openrouter_to_proxy_slug, validate_api_key_str, validate_ollama_local_model_id,
    validate_openrouter_config_model_id,
};
use companion_providers::{GEMINI_API_KEY_ENV_VAR, has_colon_modifier};
use companion_proxy::bridge::{
    FindModelsArgs, FindModelsOutput, FindModelsPrivacy, MAX_MCP_TOOL_PAYLOAD_BYTES,
    MAX_PROVIDER_STATUS_VARIANTS, McpDispatchInfo, McpModelVariant, ProviderStatusArgs,
    ProviderStatusEntry, ProviderStatusOutput,
};
use serde_json::{Value, json};

const CODEX_QUOTA_DB_FILENAME: &str = "codex-quota.db";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FallbackCallError {
    InvalidParams(&'static str),
    Internal(String),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FallbackOptions {
    pub(crate) env_fallback: bool,
    pub(crate) hybrid_active_override: Option<bool>,
}

impl Default for FallbackOptions {
    fn default() -> Self {
        Self {
            env_fallback: true,
            hybrid_active_override: None,
        }
    }
}

struct FallbackSnapshot {
    dispatch: McpDispatchInfo,
    providers: BTreeMap<String, ProviderStatusEntry>,
    provider_ready: [bool; 7],
    provider_exhausted: [bool; 7],
    codex_authenticated: bool,
    codex_enabled_models: Vec<String>,
    opencode_go_authenticated: bool,
    opencode_go_enabled_models: Vec<String>,
    openrouter_authenticated: bool,
    openrouter_zdr_only: bool,
    openrouter_enabled_models: Vec<String>,
    openrouter_metadata: HashMap<String, OpenRouterModelPriceRecord>,
    ollama_authenticated: bool,
    ollama_enabled_models: Vec<String>,
    ollama_local_enabled: bool,
    ollama_local_num_ctx: Option<u64>,
    ollama_local_enabled_models: Vec<String>,
    gemini_configured: bool,
    gemini_enabled_models: Vec<String>,
}

#[derive(Clone)]
struct FallbackCandidate {
    variant: McpModelVariant,
    is_primary_effort: bool,
    enabled: bool,
    supports_tools: bool,
    training_opt_in: bool,
    zdr_blocked: bool,
    quota_exhausted: bool,
    zdr_status: String,
    display_name_lower: String,
    provider_order: u8,
}

fn provider_idx(name: &str) -> Option<usize> {
    match name {
        "antigravity" => Some(0),
        "openai-codex" => Some(1),
        "opencode-go" => Some(2),
        "openrouter" => Some(3),
        "ollama" => Some(4),
        "ollama-local" => Some(5),
        "gemini" => Some(6),
        _ => None,
    }
}

fn current_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn round_usd_per_1m(v: f64) -> f64 {
    if !v.is_finite() || v < 0.0 {
        0.0
    } else {
        (v * 10_000.0).round() / 10_000.0
    }
}

fn headroom_from_pct(pct: u8) -> &'static str {
    if pct == 0 {
        "exhausted"
    } else if pct <= 5 {
        "critical"
    } else if pct <= 20 {
        "low"
    } else if pct <= 50 {
        "moderate"
    } else {
        "abundant"
    }
}

fn has_valid_env_gemini_key() -> bool {
    std::env::var(GEMINI_API_KEY_ENV_VAR)
        .ok()
        .is_some_and(|raw| {
            let trimmed = raw.trim();
            !trimmed.is_empty()
                && !is_placeholder_api_key(trimmed)
                && validate_api_key_str(trimmed).is_ok()
        })
}

fn load_fallback_snapshot(
    config_path: &Path,
    include_unconfigured: bool,
    load_openrouter_prices: bool,
    opts: FallbackOptions,
) -> Result<FallbackSnapshot, FallbackCallError> {
    let config = crate::load_config_checked(config_path)
        .map_err(|err| FallbackCallError::Internal(err.to_string()))?;
    let auth_store = FileAuthStore::for_config_path(config_path)
        .map_err(|err| FallbackCallError::Internal(err.to_string()))?;

    let gemini_configured = auth_store
        .load_gemini()
        .ok()
        .flatten()
        .is_some_and(|c| !is_placeholder_api_key(c.api_key.expose()))
        || (opts.env_fallback && has_valid_env_gemini_key());

    let (codex_authenticated, codex_plan, codex_binding) =
        match auth_store.load_codex().ok().flatten() {
            Some(creds) => (true, creds.plan_type.clone(), creds.quota_binding),
            None => (false, None, None),
        };

    let ollama_authenticated = auth_store
        .load_ollama()
        .ok()
        .flatten()
        .is_some_and(|c| !is_placeholder_api_key(c.api_key.expose()) && c.validate().is_ok());

    let openrouter_authenticated = auth_store
        .load_openrouter()
        .ok()
        .flatten()
        .is_some_and(|c| !is_placeholder_api_key(c.api_key.expose()) && c.validate().is_ok());

    let opencode_go_authenticated = auth_store
        .load_opencode_go()
        .ok()
        .flatten()
        .is_some_and(|c| !is_placeholder_api_key(c.api_key.expose()) && c.validate().is_ok());

    let usage_dir = config
        .effective_usage_dir()
        .map_err(|err| FallbackCallError::Internal(err.to_string()))?;

    // Dormant-DB invariant (S6): inspect directory and DB files BEFORE opening any SQLite store
    // so RO fallback NEVER creates usage_dir or any *-quota.db file.
    let usage_dir_exists = fs_safe::inspect_existing_dir(&usage_dir)
        .ok()
        .flatten()
        .is_some();

    let codex_limits = if usage_dir_exists
        && codex_authenticated
        && let Some(binding) = codex_binding
        && fs_safe::inspect_regular_file_if_exists(&usage_dir.join(CODEX_QUOTA_DB_FILENAME), None)
            .ok()
            .flatten()
            .is_some()
    {
        CodexQuotaStore::new(&usage_dir)
            .ok()
            .and_then(|store| store.read(binding).ok().flatten())
    } else {
        None
    };

    let ollama_quota = if usage_dir_exists
        && ollama_authenticated
        && fs_safe::inspect_regular_file_if_exists(&usage_dir.join(OLLAMA_QUOTA_DB_FILENAME), None)
            .ok()
            .flatten()
            .is_some()
    {
        OllamaQuotaStore::new(&usage_dir)
            .ok()
            .and_then(|store| store.read().ok().flatten())
    } else {
        None
    };

    let (openrouter_key_status, openrouter_metadata) = if usage_dir_exists
        && openrouter_authenticated
        && fs_safe::inspect_regular_file_if_exists(
            &usage_dir.join(OPENROUTER_QUOTA_DB_FILENAME),
            None,
        )
        .ok()
        .flatten()
        .is_some()
    {
        if let Ok(store) = OpenRouterQuotaStore::new(&usage_dir) {
            let key_status = store.load_key_status().ok().flatten();
            let prices = if load_openrouter_prices {
                store
                    .load_all_model_prices()
                    .ok()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|rec| (rec.model_id.clone(), rec))
                    .collect()
            } else {
                HashMap::new()
            };
            (key_status, prices)
        } else {
            (None, HashMap::new())
        }
    } else {
        (None, HashMap::new())
    };

    let now_ms = current_epoch_ms();
    let now_utc_s = now_ms / 1_000;
    let hybrid_active = opts
        .hybrid_active_override
        .unwrap_or_else(companion_core::integration::detect_hybrid_active);

    let dispatch = McpDispatchInfo {
        mode: "ro_sqlite_fallback".to_string(),
        ls_hydrated: false,
        hybrid_active,
        proxy_reachable: false,
        issue: Some("proxy_offline".to_string()),
    };

    let mut providers = BTreeMap::new();
    let mut provider_ready = [false; 7];
    let mut provider_exhausted = [false; 7];

    // 1. Antigravity built-in (offline without LS)
    if include_unconfigured {
        providers.insert(
            "antigravity".to_string(),
            ProviderStatusEntry {
                ready: false,
                quota_source: "unavailable".to_string(),
                headroom: "unmetered_or_unknown".to_string(),
                in_flight: 0,
                recommended_max_concurrency: 0,
                cooldown_until_utc: None,
                recent_429s: 0,
                observed_at_utc: None,
                stale: false,
                error: None,
                tier: None,
                groups: None,
                plan: None,
                w5h_pct: None,
                weekly_pct: None,
                monthly_pct: None,
                resets_5h_utc: None,
                resets_weekly_utc: None,
                zdr_only: None,
                zdr_verified: None,
                is_free_tier: None,
                limit_remaining_usd: None,
                rate_limit_requests: None,
                rate_limit_interval: None,
                free_model_daily_requests: None,
                included_remaining_usd: None,
                purchased_balance_usd: None,
                plan_tier: None,
                single_model_preferred: None,
            },
        );
    }

    // 2. OpenAI Codex
    if codex_authenticated || include_unconfigured {
        let entry = build_codex_fallback_status(
            codex_authenticated,
            codex_plan,
            codex_limits.as_ref(),
            now_utc_s,
        );
        provider_ready[1] = entry.ready;
        provider_exhausted[1] = entry.headroom == "exhausted";
        providers.insert("openai-codex".to_string(), entry);
    }

    // 3. OpenCode Go
    if opencode_go_authenticated || include_unconfigured {
        let entry = build_opencode_go_fallback_status(opencode_go_authenticated);
        provider_ready[2] = entry.ready;
        provider_exhausted[2] = false;
        providers.insert("opencode-go".to_string(), entry);
    }

    // 4. OpenRouter
    if openrouter_authenticated || include_unconfigured {
        let has_free_model = config
            .providers
            .openrouter
            .enabled_models
            .iter()
            .any(|id| has_colon_modifier(id, "free"));
        let entry = build_openrouter_fallback_status(
            openrouter_authenticated,
            config.providers.openrouter.zdr_only,
            has_free_model,
            openrouter_key_status.as_ref(),
        );
        provider_ready[3] = entry.ready;
        provider_exhausted[3] = entry.headroom == "exhausted";
        providers.insert("openrouter".to_string(), entry);
    }

    // 5. Ollama Cloud
    if ollama_authenticated || include_unconfigured {
        let entry = build_ollama_fallback_status(ollama_authenticated, ollama_quota.as_ref());
        provider_ready[4] = entry.ready;
        provider_exhausted[4] = entry.headroom == "exhausted";
        providers.insert("ollama".to_string(), entry);
    }

    // 6. Ollama Local
    if config.providers.ollama_local.enabled || include_unconfigured {
        let enabled = config.providers.ollama_local.enabled;
        let entry = ProviderStatusEntry {
            ready: enabled,
            quota_source: "unavailable".to_string(),
            headroom: "unmetered_or_unknown".to_string(),
            in_flight: 0,
            recommended_max_concurrency: u32::from(enabled),
            cooldown_until_utc: None,
            recent_429s: 0,
            observed_at_utc: None,
            stale: enabled,
            error: None,
            tier: None,
            groups: None,
            plan: None,
            w5h_pct: None,
            weekly_pct: None,
            monthly_pct: None,
            resets_5h_utc: None,
            resets_weekly_utc: None,
            zdr_only: None,
            zdr_verified: None,
            is_free_tier: None,
            limit_remaining_usd: None,
            rate_limit_requests: None,
            rate_limit_interval: None,
            free_model_daily_requests: None,
            included_remaining_usd: None,
            purchased_balance_usd: None,
            plan_tier: None,
            single_model_preferred: Some(true),
        };
        provider_ready[5] = entry.ready;
        providers.insert("ollama-local".to_string(), entry);
    }

    // 7. Gemini AI Studio BYOM
    if gemini_configured || include_unconfigured {
        let entry = ProviderStatusEntry {
            ready: gemini_configured,
            quota_source: "unavailable".to_string(),
            headroom: "unmetered_or_unknown".to_string(),
            in_flight: 0,
            recommended_max_concurrency: if gemini_configured { 4 } else { 0 },
            cooldown_until_utc: None,
            recent_429s: 0,
            observed_at_utc: None,
            stale: false,
            error: None,
            tier: None,
            groups: None,
            plan: None,
            w5h_pct: None,
            weekly_pct: None,
            monthly_pct: None,
            resets_5h_utc: None,
            resets_weekly_utc: None,
            zdr_only: None,
            zdr_verified: None,
            is_free_tier: None,
            limit_remaining_usd: None,
            rate_limit_requests: None,
            rate_limit_interval: None,
            free_model_daily_requests: None,
            included_remaining_usd: None,
            purchased_balance_usd: None,
            plan_tier: None,
            single_model_preferred: None,
        };
        provider_ready[6] = entry.ready;
        providers.insert("gemini".to_string(), entry);
    }

    Ok(FallbackSnapshot {
        dispatch,
        providers,
        provider_ready,
        provider_exhausted,
        codex_authenticated,
        codex_enabled_models: config.providers.codex.enabled_models,
        opencode_go_authenticated,
        opencode_go_enabled_models: config.providers.opencode_go.enabled_models,
        openrouter_authenticated,
        openrouter_zdr_only: config.providers.openrouter.zdr_only,
        openrouter_enabled_models: config.providers.openrouter.enabled_models,
        openrouter_metadata,
        ollama_authenticated,
        ollama_enabled_models: config.providers.ollama.enabled_models,
        ollama_local_enabled: config.providers.ollama_local.enabled,
        ollama_local_num_ctx: config.providers.ollama_local.num_ctx,
        ollama_local_enabled_models: config.providers.ollama_local.enabled_models,
        gemini_configured,
        gemini_enabled_models: config.providers.gemini.enabled_models,
    })
}

fn build_codex_fallback_status(
    authenticated: bool,
    plan: Option<String>,
    limits: Option<&CodexRateLimitsSnapshot>,
    now_utc_s: u64,
) -> ProviderStatusEntry {
    let five = limits.and_then(|l| l.five_hour);
    let week = limits.and_then(|l| l.weekly);
    let observed_ms = [
        five.map(|w| w.observed_at_ms),
        week.map(|w| w.observed_at_ms),
    ]
    .into_iter()
    .flatten()
    .max();

    let reset_due_unverified = [five, week]
        .into_iter()
        .flatten()
        .any(|w| w.used_percent >= 95.0 && w.resets_at.is_some_and(|resets| now_utc_s > resets));

    let active_exhausted = [five, week].into_iter().flatten().any(|w| {
        let pct = (100.0 - w.used_percent).clamp(0.0, 100.0).round() as u8;
        pct == 0 && w.resets_at.is_none_or(|resets| now_utc_s <= resets)
    });

    let mut w5h_pct = five.map(|w| (100.0 - w.used_percent).clamp(0.0, 100.0).round() as u8);
    let weekly_pct = week.map(|w| (100.0 - w.used_percent).clamp(0.0, 100.0).round() as u8);
    let weekly_active_exhausted = week.is_some_and(|w| {
        let pct = (100.0 - w.used_percent).clamp(0.0, 100.0).round() as u8;
        pct == 0 && w.resets_at.is_none_or(|resets| now_utc_s <= resets)
    });
    if (weekly_active_exhausted || (!reset_due_unverified && weekly_pct == Some(0)))
        && w5h_pct.is_some()
    {
        w5h_pct = Some(0);
    }

    let headroom = if active_exhausted {
        "exhausted".to_string()
    } else if reset_due_unverified {
        "reset_due_unverified".to_string()
    } else {
        match (w5h_pct, weekly_pct) {
            (Some(a), Some(b)) => headroom_from_pct(a.min(b)).to_string(),
            (Some(a), None) => headroom_from_pct(a).to_string(),
            (None, Some(b)) => headroom_from_pct(b).to_string(),
            (None, None) => "unmetered_or_unknown".to_string(),
        }
    };

    let ready = authenticated && headroom != "exhausted";
    let rec_conc = if !ready {
        0
    } else if reset_due_unverified || headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        3
    };

    ProviderStatusEntry {
        ready,
        quota_source: if five.is_some() || week.is_some() {
            "passive_header".to_string()
        } else {
            "unavailable".to_string()
        },
        headroom,
        in_flight: 0,
        recommended_max_concurrency: rec_conc,
        cooldown_until_utc: None,
        recent_429s: 0,
        observed_at_utc: observed_ms.map(|ms| ms / 1_000),
        stale: authenticated,
        error: None,
        tier: None,
        groups: None,
        plan,
        w5h_pct,
        weekly_pct,
        monthly_pct: None,
        resets_5h_utc: five.and_then(|w| w.resets_at),
        resets_weekly_utc: week.and_then(|w| w.resets_at),
        zdr_only: None,
        zdr_verified: None,
        is_free_tier: None,
        limit_remaining_usd: None,
        rate_limit_requests: None,
        rate_limit_interval: None,
        free_model_daily_requests: None,
        included_remaining_usd: None,
        purchased_balance_usd: None,
        plan_tier: None,
        single_model_preferred: None,
    }
}

fn build_opencode_go_fallback_status(authenticated: bool) -> ProviderStatusEntry {
    ProviderStatusEntry {
        ready: authenticated,
        quota_source: "unavailable".to_string(),
        headroom: "unmetered_or_unknown".to_string(),
        in_flight: 0,
        recommended_max_concurrency: if authenticated { 3 } else { 0 },
        cooldown_until_utc: None,
        recent_429s: 0,
        observed_at_utc: None,
        stale: authenticated,
        error: None,
        tier: None,
        groups: None,
        plan: None,
        w5h_pct: None,
        weekly_pct: None,
        monthly_pct: None,
        resets_5h_utc: None,
        resets_weekly_utc: None,
        zdr_only: None,
        zdr_verified: None,
        is_free_tier: None,
        limit_remaining_usd: None,
        rate_limit_requests: None,
        rate_limit_interval: None,
        free_model_daily_requests: None,
        included_remaining_usd: None,
        purchased_balance_usd: None,
        plan_tier: None,
        single_model_preferred: None,
    }
}

fn build_openrouter_fallback_status(
    authenticated: bool,
    zdr_only: bool,
    has_free_model: bool,
    key_status: Option<&OpenRouterKeyStatusRecord>,
) -> ProviderStatusEntry {
    let is_free_tier = key_status.is_some_and(|k| k.is_free_tier);
    let limit_remaining_usd = key_status.and_then(|k| k.limit_remaining_usd);
    let limit_usd = key_status.and_then(|k| k.limit_usd);

    let headroom = if let Some(rem) = limit_remaining_usd {
        if rem <= 0.0 {
            "exhausted".to_string()
        } else if let Some(lim) = limit_usd.filter(|&l| l > 0.0) {
            let pct = ((rem / lim) * 100.0).clamp(0.0, 100.0).round() as u8;
            headroom_from_pct(pct.max(1)).to_string()
        } else if rem >= 5.0 {
            "abundant".to_string()
        } else if rem >= 1.0 {
            "moderate".to_string()
        } else if rem >= 0.2 {
            "low".to_string()
        } else {
            "critical".to_string()
        }
    } else {
        "unmetered_or_unknown".to_string()
    };

    let observed_ms = key_status.map(|k| k.fetched_at_ms).filter(|&ms| ms > 0);
    let ready = authenticated && headroom != "exhausted";
    let rec_conc = if !ready {
        0
    } else if is_free_tier || has_free_model || headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        4
    };

    ProviderStatusEntry {
        ready,
        quota_source: if key_status.is_some() {
            "polled".to_string()
        } else {
            "unavailable".to_string()
        },
        headroom,
        in_flight: 0,
        recommended_max_concurrency: rec_conc,
        cooldown_until_utc: None,
        recent_429s: 0,
        observed_at_utc: observed_ms.map(|ms| ms / 1_000),
        stale: authenticated,
        error: None,
        tier: None,
        groups: None,
        plan: None,
        w5h_pct: None,
        weekly_pct: None,
        monthly_pct: None,
        resets_5h_utc: None,
        resets_weekly_utc: None,
        zdr_only: Some(zdr_only),
        zdr_verified: Some(false),
        is_free_tier: Some(is_free_tier),
        limit_remaining_usd,
        rate_limit_requests: key_status.and_then(|k| k.rate_limit_requests),
        rate_limit_interval: key_status.and_then(|k| k.rate_limit_interval.clone()),
        free_model_daily_requests: key_status.and_then(|k| k.free_model_daily_requests),
        included_remaining_usd: None,
        purchased_balance_usd: None,
        plan_tier: None,
        single_model_preferred: None,
    }
}

trait LegacyQuotaPct {
    fn remaining_fraction_pct(&self) -> u8;
}

impl LegacyQuotaPct for OllamaLegacyQuotaWindow {
    fn remaining_fraction_pct(&self) -> u8 {
        self.remaining_percent.clamp(0.0, 100.0).round() as u8
    }
}

fn build_ollama_fallback_status(
    authenticated: bool,
    record: Option<&OllamaQuotaRecord>,
) -> ProviderStatusEntry {
    let snap = record.and_then(|r| r.snapshot.as_ref());
    let included_remaining_usd = snap
        .and_then(|s| s.included.as_ref())
        .map(|i| i.balance_usd.max(0.0));
    let purchased_balance_usd = snap
        .and_then(|s| s.purchased_balance_usd)
        .map(|p| p.max(0.0));
    let plan_tier = snap.and_then(|s| s.plan_tier.clone());

    let headroom = if let Some(s) = snap {
        if let Some(inc) = s.included.as_ref().filter(|i| i.allowance_usd > 0.0) {
            if inc.balance_usd <= 0.0 {
                match purchased_balance_usd {
                    Some(p) if p >= 5.0 => "abundant".to_string(),
                    Some(p) if p >= 1.0 => "moderate".to_string(),
                    Some(p) if p > 0.0 => "low".to_string(),
                    _ => "exhausted".to_string(),
                }
            } else {
                let pct = ((inc.balance_usd / inc.allowance_usd) * 100.0)
                    .clamp(0.0, 100.0)
                    .round() as u8;
                headroom_from_pct(pct.max(1)).to_string()
            }
        } else if let Some(p) = purchased_balance_usd {
            if p <= 0.0 {
                "exhausted".to_string()
            } else if p >= 5.0 {
                "abundant".to_string()
            } else if p >= 1.0 {
                "moderate".to_string()
            } else {
                "low".to_string()
            }
        } else {
            let legacy_pct = [s.session.as_ref(), s.weekly.as_ref()]
                .into_iter()
                .flatten()
                .map(|w| w.remaining_fraction_pct())
                .min();
            match legacy_pct {
                Some(p) => headroom_from_pct(p).to_string(),
                None => "unmetered_or_unknown".to_string(),
            }
        }
    } else {
        "unmetered_or_unknown".to_string()
    };

    let observed_ms = record.and_then(|r| r.fetched_at_ms);
    let ready = authenticated && headroom != "exhausted";
    let rec_conc = if !ready {
        0
    } else if headroom == "critical" {
        1
    } else if headroom == "low" {
        2
    } else {
        3
    };

    ProviderStatusEntry {
        ready,
        quota_source: if snap.is_some() {
            "polled".to_string()
        } else {
            "unavailable".to_string()
        },
        headroom,
        in_flight: 0,
        recommended_max_concurrency: rec_conc,
        cooldown_until_utc: None,
        recent_429s: 0,
        observed_at_utc: observed_ms.map(|ms| ms / 1_000),
        stale: authenticated,
        error: None,
        tier: None,
        groups: None,
        plan: None,
        w5h_pct: None,
        weekly_pct: None,
        monthly_pct: None,
        resets_5h_utc: None,
        resets_weekly_utc: None,
        zdr_only: None,
        zdr_verified: None,
        is_free_tier: None,
        limit_remaining_usd: None,
        rate_limit_requests: None,
        rate_limit_interval: None,
        free_model_daily_requests: None,
        included_remaining_usd,
        purchased_balance_usd,
        plan_tier,
        single_model_preferred: None,
    }
}

fn compute_unavailable_reason(
    include_find_fields: bool,
    enabled: bool,
    supports_tools: bool,
    training_opt_in: bool,
    zdr_blocked: bool,
    quota_exhausted: bool,
) -> Option<String> {
    if !include_find_fields {
        return None;
    }
    if zdr_blocked {
        Some("zdr_blocked".to_string())
    } else if training_opt_in {
        Some("training_opt_in".to_string())
    } else if !supports_tools {
        Some("no_tools".to_string())
    } else if !enabled {
        Some("disabled_in_settings".to_string())
    } else if quota_exhausted {
        Some("quota_exhausted".to_string())
    } else {
        Some("ls_unhydrated".to_string())
    }
}

fn build_fallback_candidates(
    snap: &FallbackSnapshot,
    include_disabled_catalog: bool,
    provider_filter: Option<&str>,
    include_find_fields: bool,
) -> Vec<FallbackCandidate> {
    let mut out = Vec::new();
    let want = |name: &str| provider_filter.is_none_or(|f| f == name);

    // 1. OpenAI Codex
    if want("openai-codex")
        && (snap.codex_authenticated || (include_disabled_catalog && provider_filter.is_some()))
    {
        let codex_exhausted = snap.provider_exhausted[1];
        let mut model_ids = snap.codex_enabled_models.clone();
        if include_disabled_catalog {
            for curated in CURATED_CODEX_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
        }
        for model_id in model_ids {
            let enabled = snap.codex_authenticated
                && snap.codex_enabled_models.iter().any(|m| m == &model_id);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = find_curated_codex_model(&model_id);
            let ctx_k = curated.map_or(FALLBACK_CODEX_CONTEXT_WINDOW, |m| m.context_window) / 1_000;
            let efforts: &[&str] =
                curated.map_or(&["low", "medium", "high"], |m| m.reasoning_efforts);
            let default_eff = if efforts.contains(&"high") {
                "high"
            } else {
                efforts[0]
            };
            for &eff in efforts {
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::OpenAiCodex,
                        upstream_model: model_id.clone(),
                    },
                    RoutingEffort::parse_wire(eff),
                );
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    enabled,
                    true,
                    false,
                    false,
                    codex_exhausted,
                );
                out.push(FallbackCandidate {
                    variant: McpModelVariant {
                        provider: "openai-codex".to_string(),
                        id: model_id.clone(),
                        effort: Some(eff.to_string()),
                        invoke_subagent_model: None,
                        create_conversation_model_id: None,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: false,
                        ctx_k,
                        cost_tier: "subscription".to_string(),
                        usd_per_1m: None,
                        ls_w5h_pct: None,
                        caps: vec![
                            "tools".to_string(),
                            "vision".to_string(),
                            "think".to_string(),
                        ],
                        enabled: include_find_fields.then_some(enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff == default_eff,
                    enabled,
                    supports_tools: true,
                    training_opt_in: false,
                    zdr_blocked: false,
                    quota_exhausted: codex_exhausted,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: curated
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| model_id.to_ascii_lowercase()),
                    provider_order: 1,
                });
            }
        }
    }

    // 2. OpenCode Go
    if want("opencode-go")
        && (snap.opencode_go_authenticated
            || (include_disabled_catalog && provider_filter.is_some()))
    {
        let ocgo_exhausted = snap.provider_exhausted[2];
        let catalog = opencode_go_catalog();
        let mut model_ids = snap.opencode_go_enabled_models.clone();
        if include_disabled_catalog {
            for m in &catalog.models {
                if !model_ids.iter().any(|id| id == &m.id) {
                    model_ids.push(m.id.clone());
                }
            }
        }
        for raw_id in model_ids {
            let bare = opencode_go_upstream_model(&raw_id)
                .unwrap_or(&raw_id)
                .to_string();
            if !opencode_go_model_available(&bare) {
                continue;
            }
            let enabled = snap.opencode_go_authenticated
                && snap
                    .opencode_go_enabled_models
                    .iter()
                    .any(|id| opencode_go_upstream_model(id).unwrap_or(id) == bare);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let info: Option<OpenCodeGoModelInfo> = find_opencode_go_model(&bare);
            let training_opt_in = info
                .as_ref()
                .map_or_else(|| bare.contains("-contributor"), |m| m.training);
            let supports_tools = info
                .as_ref()
                .is_none_or(|m| m.tool_choices.as_ref().is_none_or(|c| !c.is_empty()));
            let supports_vision = info.as_ref().is_some_and(|m| m.supports_vision);
            let supports_think = info.as_ref().is_some_and(|m| m.reasoning_supported);
            let ctx_k = info.as_ref().map_or(200, |m| m.context_window / 1_000);
            let usd_per_1m = info
                .as_ref()
                .and_then(|m| match (m.input_per_m, m.output_per_m) {
                    (Some(i), Some(o)) => Some([round_usd_per_1m(i), round_usd_per_1m(o)]),
                    _ => None,
                });
            let is_free = bare.ends_with("-free") || usd_per_1m == Some([0.0, 0.0]);
            let cost_tier = if is_free { "free_tier" } else { "subscription" };

            let picker_efforts = opencode_go_picker_efforts(&bare);
            let effort_list: Vec<Option<&'static str>> = if picker_efforts.is_empty() {
                vec![None]
            } else {
                picker_efforts.into_iter().map(Some).collect()
            };
            let default_eff = opencode_go_default_effort(&bare);

            for eff_opt in effort_list {
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::OpenCodeGo,
                        upstream_model: bare.clone(),
                    },
                    eff_opt.and_then(RoutingEffort::parse_wire),
                );
                let mut caps = Vec::new();
                if supports_tools {
                    caps.push("tools".to_string());
                }
                if supports_vision {
                    caps.push("vision".to_string());
                }
                if supports_think {
                    caps.push("think".to_string());
                }
                if training_opt_in {
                    caps.push("training_opt_in".to_string());
                }
                if is_free {
                    caps.push("free".to_string());
                }
                if ctx_k < 64 {
                    caps.push("low_ctx".to_string());
                }
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    enabled,
                    supports_tools,
                    training_opt_in,
                    false,
                    ocgo_exhausted,
                );
                out.push(FallbackCandidate {
                    variant: McpModelVariant {
                        provider: "opencode-go".to_string(),
                        id: bare.clone(),
                        effort: eff_opt.map(str::to_string),
                        invoke_subagent_model: None,
                        create_conversation_model_id: None,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: false,
                        ctx_k,
                        cost_tier: cost_tier.to_string(),
                        usd_per_1m,
                        ls_w5h_pct: None,
                        caps,
                        enabled: include_find_fields.then_some(enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff_opt == default_eff || eff_opt.is_none(),
                    enabled,
                    supports_tools,
                    training_opt_in,
                    zdr_blocked: false,
                    quota_exhausted: ocgo_exhausted,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: info
                        .as_ref()
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| bare.to_ascii_lowercase()),
                    provider_order: 2,
                });
            }
        }
    }

    // 3. OpenRouter (fail-closed ZDR: zdr_verified is always false offline -> "unverified")
    if want("openrouter")
        && (snap.openrouter_authenticated
            || (include_disabled_catalog && provider_filter.is_some()))
    {
        let or_exhausted = snap.provider_exhausted[3];
        let mut model_ids = Vec::new();
        for raw_id in &snap.openrouter_enabled_models {
            let norm = normalize_openrouter_config_model_id(raw_id).into_owned();
            if validate_openrouter_config_model_id(&norm).is_ok()
                && !model_ids.iter().any(|m| m == &norm)
            {
                model_ids.push(norm);
            }
        }
        if include_disabled_catalog {
            for curated in CURATED_OPENROUTER_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
        }

        for canonical_id in model_ids {
            let enabled = snap.openrouter_authenticated
                && snap
                    .openrouter_enabled_models
                    .iter()
                    .any(|raw| normalize_openrouter_config_model_id(raw) == canonical_id);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = find_curated_openrouter_model(&canonical_id);
            let upstream_lookup =
                companion_core::resolve_openrouter_upstream_model(&canonical_id).into_owned();
            let meta_rec = snap
                .openrouter_metadata
                .get(&upstream_lookup)
                .or_else(|| snap.openrouter_metadata.get(&canonical_id));

            // Guardrail #6: ZDR catalog cache is not on disk -> fail-closed "unverified".
            let zdr_status = "unverified";
            let zdr_blocked = snap.openrouter_zdr_only;

            let supports_tools = meta_rec
                .map(|r| r.supports_tools)
                .unwrap_or_else(|| curated.is_some());
            let supports_vision = meta_rec
                .map(|r| r.supports_vision)
                .unwrap_or_else(|| curated.is_some_and(|c| c.supports_vision));
            let supports_think = meta_rec
                .map(|r| r.supports_reasoning)
                .unwrap_or_else(|| curated.is_some_and(|c| c.default_reasoning));
            let ctx_k = meta_rec
                .and_then(|r| r.context_length)
                .or_else(|| curated.map(|c| c.context_window))
                .unwrap_or(FALLBACK_OPENROUTER_CONTEXT_WINDOW)
                / 1_000;

            let usd_per_1m =
                meta_rec.and_then(
                    |r| match (r.prompt_usd_per_token, r.completion_usd_per_token) {
                        (Some(p), Some(c)) => Some([
                            round_usd_per_1m(p * 1_000_000.0),
                            round_usd_per_1m(c * 1_000_000.0),
                        ]),
                        _ => None,
                    },
                );
            let is_free =
                has_colon_modifier(&canonical_id, "free") || usd_per_1m == Some([0.0, 0.0]);
            let cost_tier = if is_free {
                "free_tier"
            } else if let Some([in_m, out_m]) = usd_per_1m {
                if out_m <= 2.0 && in_m <= 0.6 {
                    "payg_low"
                } else if out_m <= 15.0 && in_m <= 5.0 {
                    "payg_mid"
                } else {
                    "payg_frontier"
                }
            } else {
                "unknown"
            };

            let efforts: Vec<Option<companion_core::OpenRouterReasoningEffort>> =
                if let Some(c) = curated {
                    if c.effort_variants.is_empty() {
                        vec![None]
                    } else {
                        c.effort_variants.iter().copied().map(Some).collect()
                    }
                } else {
                    vec![None]
                };
            let default_eff = curated.and_then(|c| c.default_effort);

            for eff_opt in efforts {
                let slug = openrouter_to_proxy_slug(&canonical_id, eff_opt);
                let mut caps = Vec::new();
                if supports_tools {
                    caps.push("tools".to_string());
                }
                if supports_vision {
                    caps.push("vision".to_string());
                }
                if supports_think {
                    caps.push("think".to_string());
                }
                if is_free {
                    caps.push("free".to_string());
                }
                if ctx_k < 64 {
                    caps.push("low_ctx".to_string());
                }
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    enabled,
                    supports_tools,
                    false,
                    zdr_blocked,
                    or_exhausted,
                );
                out.push(FallbackCandidate {
                    variant: McpModelVariant {
                        provider: "openrouter".to_string(),
                        id: canonical_id.clone(),
                        effort: eff_opt.map(|e| e.as_str().to_string()),
                        invoke_subagent_model: None,
                        create_conversation_model_id: None,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: false,
                        ctx_k,
                        cost_tier: cost_tier.to_string(),
                        usd_per_1m,
                        ls_w5h_pct: None,
                        caps,
                        enabled: include_find_fields.then_some(enabled),
                        zdr_status: include_find_fields.then(|| zdr_status.to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff_opt == default_eff || eff_opt.is_none(),
                    enabled,
                    supports_tools,
                    training_opt_in: false,
                    zdr_blocked,
                    quota_exhausted: or_exhausted,
                    zdr_status: zdr_status.to_string(),
                    display_name_lower: meta_rec
                        .map(|r| r.display_name.to_ascii_lowercase())
                        .or_else(|| curated.map(|c| c.display_name.to_ascii_lowercase()))
                        .unwrap_or_else(|| canonical_id.to_ascii_lowercase()),
                    provider_order: 3,
                });
            }
        }
    }

    // 4. Ollama Cloud
    if want("ollama")
        && (snap.ollama_authenticated || (include_disabled_catalog && provider_filter.is_some()))
    {
        let ollama_exhausted = snap.provider_exhausted[4];
        let mut model_ids = Vec::new();
        for raw in &snap.ollama_enabled_models {
            let norm = normalize_ollama_config_model_id(raw).into_owned();
            if !norm.is_empty() && !model_ids.iter().any(|m| m == &norm) {
                model_ids.push(norm);
            }
        }
        if include_disabled_catalog {
            for curated in CURATED_OLLAMA_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
        }
        for model_id in model_ids {
            let enabled = snap.ollama_authenticated
                && snap
                    .ollama_enabled_models
                    .iter()
                    .any(|raw| normalize_ollama_config_model_id(raw) == model_id);
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = find_curated_ollama_model(&model_id);
            let ctx_k =
                curated.map_or(FALLBACK_OLLAMA_CONTEXT_WINDOW, |m| m.context_window) / 1_000;
            let supports_vision = curated.is_some_and(|m| m.supports_vision);
            let (efforts, default_eff): (Vec<Option<&'static str>>, Option<&'static str>) =
                match curated.map(|m| m.thinking) {
                    Some(OllamaThinkingSupport::Levels {
                        values, default, ..
                    }) => (values.iter().copied().map(Some).collect(), Some(default)),
                    Some(OllamaThinkingSupport::Bool { default }) => (
                        vec![Some("off"), Some("on")],
                        Some(if default { "on" } else { "off" }),
                    ),
                    Some(OllamaThinkingSupport::None) | None => (vec![None], None),
                };

            for eff_opt in efforts {
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::Ollama,
                        upstream_model: model_id.clone(),
                    },
                    eff_opt.and_then(RoutingEffort::parse_wire),
                );
                let mut caps = vec!["tools".to_string()];
                if supports_vision {
                    caps.push("vision".to_string());
                }
                if eff_opt != Some("off")
                    && curated.is_some_and(|m| m.thinking != OllamaThinkingSupport::None)
                {
                    caps.push("think".to_string());
                }
                if ctx_k < 64 {
                    caps.push("low_ctx".to_string());
                }
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    enabled,
                    true,
                    false,
                    false,
                    ollama_exhausted,
                );
                out.push(FallbackCandidate {
                    variant: McpModelVariant {
                        provider: "ollama".to_string(),
                        id: model_id.clone(),
                        effort: eff_opt.map(str::to_string),
                        invoke_subagent_model: None,
                        create_conversation_model_id: None,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: false,
                        ctx_k,
                        cost_tier: "subscription".to_string(),
                        usd_per_1m: None,
                        ls_w5h_pct: None,
                        caps,
                        enabled: include_find_fields.then_some(enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff_opt == default_eff || eff_opt.is_none(),
                    enabled,
                    supports_tools: true,
                    training_opt_in: false,
                    zdr_blocked: false,
                    quota_exhausted: ollama_exhausted,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: curated
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| model_id.to_ascii_lowercase()),
                    provider_order: 4,
                });
            }
        }
    }

    // 5. Ollama Local
    if want("ollama-local") && snap.ollama_local_enabled {
        let mut model_ids = Vec::new();
        for raw in &snap.ollama_local_enabled_models {
            let trimmed = raw.trim();
            if validate_ollama_local_model_id(trimmed).is_ok()
                && !model_ids.iter().any(|m| m == trimmed)
            {
                model_ids.push(trimmed.to_string());
            }
        }
        let ctx_k = snap
            .ollama_local_num_ctx
            .unwrap_or(FALLBACK_OLLAMA_CONTEXT_WINDOW)
            / 1_000;
        for model_id in model_ids {
            let slug = encode_routing_slug(
                &CanonicalModelRef {
                    provider: ProviderId::OllamaLocal,
                    upstream_model: model_id.clone(),
                },
                None,
            );
            // Without live /api/show metadata from the proxy bridge, supports_tools is unprobed (false).
            let supports_tools = false;
            let mut caps = vec!["free".to_string(), "zdr".to_string()];
            if ctx_k < 64 {
                caps.push("low_ctx".to_string());
            }
            let unavailable_reason = compute_unavailable_reason(
                include_find_fields,
                true,
                supports_tools,
                false,
                false,
                false,
            );
            out.push(FallbackCandidate {
                variant: McpModelVariant {
                    provider: "ollama-local".to_string(),
                    id: model_id.clone(),
                    effort: None,
                    invoke_subagent_model: None,
                    create_conversation_model_id: None,
                    routing_slug: Some(slug),
                    callable_via_invoke_subagent: false,
                    ctx_k,
                    cost_tier: "free_local".to_string(),
                    usd_per_1m: Some([0.0, 0.0]),
                    ls_w5h_pct: None,
                    caps,
                    enabled: include_find_fields.then_some(true),
                    zdr_status: include_find_fields.then(|| "strict".to_string()),
                    unavailable_reason,
                },
                is_primary_effort: true,
                enabled: true,
                supports_tools,
                training_opt_in: false,
                zdr_blocked: false,
                quota_exhausted: false,
                zdr_status: "strict".to_string(),
                display_name_lower: model_id.to_ascii_lowercase(),
                provider_order: 5,
            });
        }
    }

    // 6. Gemini AI Studio BYOM
    if want("gemini")
        && (snap.gemini_configured || (include_disabled_catalog && provider_filter.is_some()))
    {
        let mut model_ids = Vec::new();
        for raw in &snap.gemini_enabled_models {
            let trimmed = raw.trim().strip_prefix("models/").unwrap_or(raw.trim());
            if is_supported_gemini_model(trimmed) && !model_ids.iter().any(|m| m == trimmed) {
                model_ids.push(trimmed.to_string());
            }
        }
        if include_disabled_catalog {
            for curated in CURATED_GEMINI_MODELS {
                if !model_ids.iter().any(|m| m == curated.id) {
                    model_ids.push(curated.id.to_string());
                }
            }
        }
        for model_id in model_ids {
            let enabled = snap.gemini_configured
                && snap.gemini_enabled_models.iter().any(|raw| {
                    raw.trim().strip_prefix("models/").unwrap_or(raw.trim()) == model_id
                });
            if !include_disabled_catalog && !enabled {
                continue;
            }
            let curated = CURATED_GEMINI_MODELS.iter().find(|m| m.id == model_id);
            let ctx_k = curated.map_or(DEFAULT_GEMINI_CONTEXT_WINDOW, |m| m.context_window) / 1_000;
            let cost_tier = match model_id.as_str() {
                "gemini-3.8-flash" | "gemini-4-argon" => "payg_low",
                "gemini-4-carbon" => "payg_frontier",
                _ => "payg_mid",
            };
            let efforts: &[&str] = match model_id.as_str() {
                "gemini-helium" | "gemini-4-hydrogen" | "gemini-4-neon" => {
                    &["low", "medium", "high", "xhigh"]
                }
                _ => &["low", "medium", "high"],
            };
            for &eff in efforts {
                let slug = encode_routing_slug(
                    &CanonicalModelRef {
                        provider: ProviderId::Gemini,
                        upstream_model: model_id.clone(),
                    },
                    RoutingEffort::parse_wire(eff),
                );
                let unavailable_reason = compute_unavailable_reason(
                    include_find_fields,
                    enabled,
                    true,
                    false,
                    false,
                    false,
                );
                out.push(FallbackCandidate {
                    variant: McpModelVariant {
                        provider: "gemini".to_string(),
                        id: model_id.clone(),
                        effort: Some(eff.to_string()),
                        invoke_subagent_model: None,
                        create_conversation_model_id: None,
                        routing_slug: Some(slug),
                        callable_via_invoke_subagent: false,
                        ctx_k,
                        cost_tier: cost_tier.to_string(),
                        usd_per_1m: None,
                        ls_w5h_pct: None,
                        caps: vec![
                            "tools".to_string(),
                            "vision".to_string(),
                            "think".to_string(),
                        ],
                        enabled: include_find_fields.then_some(enabled),
                        zdr_status: include_find_fields.then(|| "unverified".to_string()),
                        unavailable_reason,
                    },
                    is_primary_effort: eff == "high",
                    enabled,
                    supports_tools: true,
                    training_opt_in: false,
                    zdr_blocked: false,
                    quota_exhausted: false,
                    zdr_status: "unverified".to_string(),
                    display_name_lower: curated
                        .map(|m| m.display_name.to_ascii_lowercase())
                        .unwrap_or_else(|| model_id.to_ascii_lowercase()),
                    provider_order: 6,
                });
            }
        }
    }

    out
}

fn execute_provider_status_fallback(
    config_path: &Path,
    args: ProviderStatusArgs,
    opts: FallbackOptions,
) -> Result<ProviderStatusOutput, FallbackCallError> {
    let snap = load_fallback_snapshot(config_path, args.include_unconfigured, true, opts)?;
    let mut candidates = build_fallback_candidates(&snap, false, None, false);

    // CUJ 7 rule: ls_hydrated == false, so do NOT filter out non-callable enabled variants.
    candidates.retain(|c| {
        c.enabled && c.supports_tools && !c.training_opt_in && !c.zdr_blocked && !c.quota_exhausted
    });

    candidates.sort_by(|a, b| {
        let a_ready = provider_idx(&a.variant.provider).is_some_and(|i| snap.provider_ready[i]);
        let b_ready = provider_idx(&b.variant.provider).is_some_and(|i| snap.provider_ready[i]);
        b.is_primary_effort
            .cmp(&a.is_primary_effort)
            .then_with(|| b_ready.cmp(&a_ready))
            .then_with(|| a.provider_order.cmp(&b.provider_order))
            .then_with(|| a.variant.id.cmp(&b.variant.id))
            .then_with(|| a.variant.effort.cmp(&b.variant.effort))
    });

    let total_candidates = candidates.len();
    let mut truncated = total_candidates.saturating_sub(MAX_PROVIDER_STATUS_VARIANTS);
    let variants: Vec<McpModelVariant> = candidates
        .into_iter()
        .take(MAX_PROVIDER_STATUS_VARIANTS)
        .map(|c| c.variant)
        .collect();

    let mut output = ProviderStatusOutput {
        dispatch: snap.dispatch,
        providers: snap.providers,
        variants,
        truncated_variants: (truncated > 0).then_some(truncated),
    };

    while serde_json::to_vec(&output)
        .map(|v| v.len())
        .unwrap_or(usize::MAX)
        > MAX_MCP_TOOL_PAYLOAD_BYTES
    {
        if output.variants.pop().is_some() {
            truncated = truncated.saturating_add(1);
            output.truncated_variants = Some(truncated);
        } else {
            break;
        }
    }

    Ok(output)
}

fn execute_find_models_fallback(
    config_path: &Path,
    args: FindModelsArgs,
    opts: FallbackOptions,
) -> Result<FindModelsOutput, FallbackCallError> {
    let load_prices = matches!(args.provider.as_deref(), None | Some("openrouter"));
    let snap = load_fallback_snapshot(config_path, false, load_prices, opts)?;
    let mut candidates =
        build_fallback_candidates(&snap, !args.enabled_only, args.provider.as_deref(), true);
    let query_lower = args
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_ascii_lowercase);

    candidates.retain(|c| {
        match args.privacy {
            FindModelsPrivacy::LocalOnly => {
                if c.variant.provider != "ollama-local" {
                    return false;
                }
            }
            FindModelsPrivacy::ZdrOnly => {
                let is_local = c.variant.provider == "ollama-local";
                let is_strict_or = c.variant.provider == "openrouter" && c.zdr_status == "strict";
                if !is_local && !is_strict_or {
                    return false;
                }
            }
            FindModelsPrivacy::Any => {}
        }

        if args.requires_tools && !c.supports_tools {
            return false;
        }
        if args.requires_vision && !c.variant.caps.iter().any(|cap| cap == "vision") {
            return false;
        }
        if let Some(min_ctx) = args.min_ctx_k
            && c.variant.ctx_k < min_ctx
        {
            return false;
        }
        if args.enabled_only && !c.enabled {
            return false;
        }
        // CUJ 7 rule: ls_hydrated == false, so callable_only checks config/ZDR/tool/quota safety.
        if args.callable_only
            && (!c.enabled
                || !c.supports_tools
                || c.training_opt_in
                || c.zdr_blocked
                || c.quota_exhausted)
        {
            return false;
        }
        if let Some(ref q) = query_lower {
            let matches_query = c.variant.id.to_ascii_lowercase().contains(q)
                || c.display_name_lower.contains(q)
                || c.variant
                    .routing_slug
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(q))
                || c.variant.provider.contains(q);
            if !matches_query {
                return false;
            }
        }
        true
    });

    candidates.sort_by(|a, b| {
        let a_ready = provider_idx(&a.variant.provider).is_some_and(|i| snap.provider_ready[i]);
        let b_ready = provider_idx(&b.variant.provider).is_some_and(|i| snap.provider_ready[i]);
        b.enabled
            .cmp(&a.enabled)
            .then_with(|| b.is_primary_effort.cmp(&a.is_primary_effort))
            .then_with(|| b_ready.cmp(&a_ready))
            .then_with(|| a.provider_order.cmp(&b.provider_order))
            .then_with(|| a.variant.id.cmp(&b.variant.id))
            .then_with(|| a.variant.effort.cmp(&b.variant.effort))
    });

    let total_matches = candidates.len();
    let variants: Vec<McpModelVariant> = candidates
        .into_iter()
        .take(args.limit)
        .map(|c| c.variant)
        .collect();
    let mut output = FindModelsOutput {
        total_matches,
        returned: variants.len(),
        variants,
    };

    while serde_json::to_vec(&output)
        .map(|v| v.len())
        .unwrap_or(usize::MAX)
        > MAX_MCP_TOOL_PAYLOAD_BYTES
    {
        if output.variants.pop().is_some() {
            output.returned = output.variants.len();
        } else {
            break;
        }
    }

    Ok(output)
}

pub(crate) fn handle_mcp_fallback_sync_with_options(
    config_path: &Path,
    tool_name: &str,
    arguments: Option<Value>,
    opts: FallbackOptions,
) -> Result<Value, FallbackCallError> {
    let args_val = match arguments {
        None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
        Some(v @ Value::Object(_)) => v,
        Some(_) => return Err(FallbackCallError::InvalidParams("Invalid tool arguments")),
    };

    match tool_name {
        "provider_status" => {
            let args = serde_json::from_value::<ProviderStatusArgs>(args_val).map_err(|_| {
                FallbackCallError::InvalidParams("Invalid provider_status arguments")
            })?;
            let out = execute_provider_status_fallback(config_path, args, opts)?;
            let text = serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string());
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }))
        }
        "find_models" => {
            let args = serde_json::from_value::<FindModelsArgs>(args_val)
                .map_err(|_| FallbackCallError::InvalidParams("Invalid find_models arguments"))?;
            args.validate().map_err(FallbackCallError::InvalidParams)?;
            let out = execute_find_models_fallback(config_path, args, opts)?;
            let text = serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string());
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }))
        }
        _ => Err(FallbackCallError::InvalidParams("Unknown tool")),
    }
}

pub(crate) async fn handle_mcp_fallback(
    config_path: &Path,
    tool_name: &str,
    arguments: Option<Value>,
) -> Result<Value, FallbackCallError> {
    let cfg = config_path.to_path_buf();
    let name = tool_name.to_string();
    tokio::task::spawn_blocking(move || {
        handle_mcp_fallback_sync_with_options(&cfg, &name, arguments, FallbackOptions::default())
    })
    .await
    .map_err(|err| FallbackCallError::Internal(err.to_string()))?
}
