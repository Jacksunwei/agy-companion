use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use companion_core::config::{
    CloudCodeConfigPatch, CodexConfigPatch, ConfigPatch, GeminiConfigPatch, OllamaConfigPatch,
    OllamaLocalConfigPatch, OpenRouterConfigPatch, ProvidersConfigPatch, ProxyConfigPatch,
};
use companion_core::integration::{IntegrationOptions, IntegrationStatus};
use companion_core::{
    AuthStore, BUILTIN_CUSTOM_ENDPOINT_PRESETS, CLOUDCODE_DAILY_UPSTREAM_URL,
    CLOUDCODE_PROD_UPSTREAM_URL, ChatCompletionCapabilities, CloudCodeStatsSnapshot,
    CloudCodeStatus, CloudCodeUpstream, Config, CustomEndpointConfig, CustomEndpointPresetInfo,
    CustomManualModelConfig, DEFAULT_CLOUDCODE_UPSTREAM_URL, DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS,
    HostPlatform, InstallChannel, LocalOllamaModelInfo, ModelPreset, OllamaBalanceSnapshot,
    OllamaQuotaRecord, OpenRouterKeyStatusRecord, OpenRouterModelPriceRecord, ProxyHealthSummary,
    RedactedConfig, SessionUsage, StatsSnapshot, UsageRange, api_key_hint,
    curated_codex_model_presets, curated_model_presets, curated_ollama_model_presets,
};
#[cfg(not(test))]
use companion_providers::DEFAULT_PROBE_TIMEOUT;
use companion_providers::{
    CodexAuthManager, DeepSeekBalanceSnapshot, DiscoveredCustomModel, LocalOllamaCatalogCache,
    LsQuotaBucket, LsUserQuotaSummary, LsUserStatus, OpenRouterKeyInfo, OpenRouterModelInfo,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum UiError {
    #[error("failed to initialize HTTP probe client: {0}")]
    HttpClient(String),
    #[error("failed to initialize auth store: {0}")]
    Initialize(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UiHtmlSource {
    #[default]
    ProcessEnv,
    Fixed(Option<PathBuf>),
}

pub type UpdateStatusProvider = Arc<dyn Fn(&Config) -> Option<UpdateStatusSnapshot> + Send + Sync>;

/// Shared in-memory OpenRouter `/api/v1/models` metadata cache updated on sidecar catalog refreshes.
pub type OpenRouterMetadataCache = Arc<RwLock<HashMap<String, OpenRouterModelPriceRecord>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateLifecycleState {
    UpToDate,
    Available,
    Upgrading,
    Upgraded,
    Failed,
    Disabled,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatusSnapshot {
    pub state: UpdateLifecycleState,
    pub channel: InstallChannel,
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    pub can_one_click_upgrade: bool,
    pub fallback_command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub checking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_cooldown_remaining_secs: Option<u64>,
    #[serde(default = "default_true")]
    pub auto_check_enabled: bool,
    #[serde(default)]
    pub auto_check_disabled_by_env: bool,
}

#[derive(Clone)]
pub struct UiServerOptions {
    pub ui_html_source: UiHtmlSource,
    pub env_api_key_fallback: bool,
    pub test_connection_timeout_override: Option<Duration>,
    pub integration_options_override: Option<IntegrationOptions>,
    pub hybrid_active_override: Option<bool>,
    pub probe_timeout: Duration,
    pub auth_store_override: Option<Arc<dyn AuthStore>>,
    pub codex_auth_override: Option<Arc<CodexAuthManager>>,
    pub update_status_provider: Option<UpdateStatusProvider>,
    pub agy_projects_dir: Option<PathBuf>,
    pub agy_summaries_dbs: Vec<PathBuf>,
    pub openrouter_metadata_cache: Option<OpenRouterMetadataCache>,
    pub local_ollama_catalog: Option<Arc<LocalOllamaCatalogCache>>,
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) trust_loopback_codex_quota_fixture: bool,
    #[cfg(test)]
    pub(crate) agy_summaries_cache_ttl_override: Option<Duration>,
    #[cfg(test)]
    pub(crate) agy_summaries_clock_override: Option<Arc<dyn companion_core::Clock>>,
    #[cfg(test)]
    pub(crate) deepseek_balance_url_override: Option<String>,
}

impl fmt::Debug for UiServerOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiServerOptions")
            .field("ui_html_source", &self.ui_html_source)
            .field("env_api_key_fallback", &self.env_api_key_fallback)
            .field(
                "test_connection_timeout_override",
                &self.test_connection_timeout_override,
            )
            .field(
                "integration_options_override",
                &self.integration_options_override,
            )
            .field("hybrid_active_override", &self.hybrid_active_override)
            .field("probe_timeout", &self.probe_timeout)
            .field(
                "auth_store_override",
                &self.auth_store_override.as_ref().map(|_| "<AuthStore>"),
            )
            .field(
                "codex_auth_override",
                &self
                    .codex_auth_override
                    .as_ref()
                    .map(|_| "<CodexAuthManager>"),
            )
            .field(
                "update_status_provider",
                &self
                    .update_status_provider
                    .as_ref()
                    .map(|_| "<UpdateStatusProvider>"),
            )
            .field("agy_projects_dir", &self.agy_projects_dir)
            .field("agy_summaries_dbs_len", &self.agy_summaries_dbs.len())
            .field(
                "has_openrouter_metadata_cache",
                &self.openrouter_metadata_cache.is_some(),
            )
            .field(
                "has_local_ollama_catalog",
                &self.local_ollama_catalog.is_some(),
            )
            .finish()
    }
}

#[cfg(not(test))]
impl Default for UiServerOptions {
    fn default() -> Self {
        Self {
            ui_html_source: UiHtmlSource::ProcessEnv,
            env_api_key_fallback: true,
            test_connection_timeout_override: None,
            integration_options_override: None,
            hybrid_active_override: None,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
            auth_store_override: None,
            codex_auth_override: None,
            update_status_provider: None,
            agy_projects_dir: None,
            agy_summaries_dbs: Vec::new(),
            openrouter_metadata_cache: None,
            local_ollama_catalog: None,
            #[cfg(all(test, feature = "sqlite"))]
            trust_loopback_codex_quota_fixture: false,
            #[cfg(test)]
            agy_summaries_cache_ttl_override: None,
            #[cfg(test)]
            agy_summaries_clock_override: None,
            #[cfg(test)]
            deepseek_balance_url_override: None,
        }
    }
}

impl UiServerOptions {
    pub fn with_hybrid_active_override(mut self, hybrid_active: Option<bool>) -> Self {
        self.hybrid_active_override = hybrid_active;
        self
    }

    pub fn with_test_connection_timeout(mut self, timeout: Duration) -> Self {
        self.test_connection_timeout_override = Some(timeout);
        self
    }

    pub fn with_auth_store_override(mut self, store: Arc<dyn AuthStore>) -> Self {
        self.auth_store_override = Some(store);
        self
    }

    pub fn with_codex_auth_override(mut self, codex_auth: Arc<CodexAuthManager>) -> Self {
        self.codex_auth_override = Some(codex_auth);
        self
    }

    pub fn with_update_status_provider(mut self, provider: UpdateStatusProvider) -> Self {
        self.update_status_provider = Some(provider);
        self
    }

    pub fn with_agy_projects_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.agy_projects_dir = Some(dir.into());
        self
    }

    pub fn with_agy_summaries_dbs(mut self, dbs: Vec<PathBuf>) -> Self {
        self.agy_summaries_dbs = dbs;
        self
    }

    pub fn with_openrouter_metadata_cache(mut self, cache: OpenRouterMetadataCache) -> Self {
        self.openrouter_metadata_cache = Some(cache);
        self
    }

    pub fn with_local_ollama_catalog(mut self, cache: Arc<LocalOllamaCatalogCache>) -> Self {
        self.local_ollama_catalog = Some(cache);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountPlan {
    Auto,
    Personal,
    Organization,
}

impl AccountPlan {
    pub const fn to_upstream_str(self) -> &'static str {
        match self {
            Self::Auto => DEFAULT_CLOUDCODE_UPSTREAM_URL,
            Self::Personal => CLOUDCODE_DAILY_UPSTREAM_URL,
            Self::Organization => CLOUDCODE_PROD_UPSTREAM_URL,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountPlanMode {
    #[default]
    Auto,
    Personal,
    Organization,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedAccountPlan {
    Personal,
    Organization,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountPlanStatus {
    pub mode: AccountPlanMode,
    pub resolved: Option<ResolvedAccountPlan>,
}

fn map_upstream_url_to_resolved_plan(raw: &str) -> Option<ResolvedAccountPlan> {
    let normalized = raw.trim().trim_end_matches('/');
    if normalized.eq_ignore_ascii_case(CLOUDCODE_DAILY_UPSTREAM_URL) {
        Some(ResolvedAccountPlan::Personal)
    } else if normalized.eq_ignore_ascii_case(CLOUDCODE_PROD_UPSTREAM_URL) {
        Some(ResolvedAccountPlan::Organization)
    } else {
        None
    }
}

impl AccountPlanStatus {
    pub fn from_config_and_stats(
        configured: &CloudCodeUpstream,
        stats: Option<&CloudCodeStatsSnapshot>,
    ) -> Self {
        match configured {
            CloudCodeUpstream::Auto => {
                let resolved = stats
                    .filter(|s| s.mode.trim().eq_ignore_ascii_case("auto"))
                    .and_then(|s| s.resolved_upstream.as_deref())
                    .and_then(map_upstream_url_to_resolved_plan);
                Self {
                    mode: AccountPlanMode::Auto,
                    resolved,
                }
            }
            CloudCodeUpstream::Fixed(url) => match map_upstream_url_to_resolved_plan(url) {
                Some(ResolvedAccountPlan::Personal) => Self {
                    mode: AccountPlanMode::Personal,
                    resolved: Some(ResolvedAccountPlan::Personal),
                },
                Some(ResolvedAccountPlan::Organization) => Self {
                    mode: AccountPlanMode::Organization,
                    resolved: Some(ResolvedAccountPlan::Organization),
                },
                None => Self {
                    mode: AccountPlanMode::Custom,
                    resolved: None,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OllamaBalanceStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<OllamaBalanceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    #[serde(default)]
    pub next_allowed_poll_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at_ms: Option<u64>,
    #[serde(default)]
    pub refreshing: bool,
}

impl OllamaBalanceStatus {
    pub fn from_record(record: OllamaQuotaRecord, refreshing: bool) -> Self {
        Self {
            snapshot: record.snapshot,
            fetched_at_ms: record.fetched_at_ms,
            next_allowed_poll_at_ms: record.next_allowed_poll_at_ms,
            last_error: record.last_error,
            last_attempt_at_ms: record.last_attempt_at_ms,
            refreshing,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeepSeekBalanceStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<DeepSeekBalanceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at_ms: Option<u64>,
    #[serde(default)]
    pub refreshing: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenRouterKeyStatusSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_remaining_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_reset: Option<String>,
    pub include_byok_in_limit: bool,
    pub usage_usd: f64,
    pub usage_daily_usd: f64,
    pub usage_weekly_usd: f64,
    pub usage_monthly_usd: f64,
    pub byok_usage_usd: f64,
    pub byok_usage_daily_usd: f64,
    pub byok_usage_weekly_usd: f64,
    pub byok_usage_monthly_usd: f64,
    pub is_free_tier: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_model_daily_requests: Option<u64>,
    pub fetched_at_ms: u64,
    pub next_allowed_poll_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl From<OpenRouterKeyStatusRecord> for OpenRouterKeyStatusSnapshot {
    fn from(record: OpenRouterKeyStatusRecord) -> Self {
        Self {
            label: record.label,
            limit_usd: record.limit_usd,
            limit_remaining_usd: record.limit_remaining_usd,
            limit_reset: record.limit_reset,
            include_byok_in_limit: record.include_byok_in_limit,
            usage_usd: record.usage_usd,
            usage_daily_usd: record.usage_daily_usd,
            usage_weekly_usd: record.usage_weekly_usd,
            usage_monthly_usd: record.usage_monthly_usd,
            byok_usage_usd: record.byok_usage_usd,
            byok_usage_daily_usd: record.byok_usage_daily_usd,
            byok_usage_weekly_usd: record.byok_usage_weekly_usd,
            byok_usage_monthly_usd: record.byok_usage_monthly_usd,
            is_free_tier: record.is_free_tier,
            rate_limit_requests: record.rate_limit_requests,
            rate_limit_interval: record.rate_limit_interval,
            free_model_daily_requests: record.free_model_daily_requests,
            fetched_at_ms: record.fetched_at_ms,
            next_allowed_poll_at_ms: record.next_allowed_poll_at_ms,
            last_error: record.last_error,
        }
    }
}

impl OpenRouterKeyStatusSnapshot {
    pub fn from_key_info(info: &OpenRouterKeyInfo, next_allowed_poll_at_ms: u64) -> Self {
        Self::from(info.to_status_record(next_allowed_poll_at_ms))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSurface {
    #[default]
    DesktopSidecar,
    HubSidecar,
    StandaloneBrowser,
}

impl HostSurface {
    pub fn is_desktop_sidecar(&self) -> bool {
        matches!(self, Self::DesktopSidecar)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEndpointPresetDto {
    pub id: String,
    pub name: String,
    pub default_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_portal_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_portal_display: Option<String>,
    pub default_capabilities: ChatCompletionCapabilities,
}

impl From<&CustomEndpointPresetInfo> for CustomEndpointPresetDto {
    fn from(preset: &CustomEndpointPresetInfo) -> Self {
        Self {
            id: preset.id.to_string(),
            name: preset.name.to_string(),
            default_base_url: preset.default_base_url.to_string(),
            key_portal_url: preset.key_portal_url.map(str::to_string),
            key_portal_display: preset.key_portal_display.map(str::to_string),
            default_capabilities: preset.default_capabilities,
        }
    }
}

pub fn builtin_custom_endpoint_preset_dtos() -> Vec<CustomEndpointPresetDto> {
    BUILTIN_CUSTOM_ENDPOINT_PRESETS
        .iter()
        .map(CustomEndpointPresetDto::from)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsSnapshot {
    pub config: RedactedConfig,
    pub binary_version: String,
    pub proxy: ProxyHealthSummary,
    pub version_skew: bool,
    pub stats: Option<StatsSnapshot>,
    /// Exact lifetime totals for the conversation this request is scoped to, read from
    /// `usage.db`; the Monitor's numbers come from here, and the fold supplies only gauges.
    /// `None` means the request carried no conversation scope, or the log exists and could
    /// not be read. A missing log is `Some` with zero totals ("no calls yet"), never `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_usage: Option<SessionUsage>,
    pub launcher_integration: IntegrationStatus,
    pub cloudcode: CloudCodeStatus,
    #[serde(default = "curated_model_presets")]
    pub supported_models: Vec<ModelPreset>,
    #[serde(default = "curated_codex_model_presets")]
    pub supported_codex_models: Vec<ModelPreset>,
    #[serde(default = "curated_ollama_model_presets")]
    pub supported_ollama_models: Vec<ModelPreset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_endpoint_presets: Vec<CustomEndpointPresetDto>,
    #[serde(default)]
    pub codex_login_pending: bool,
    /// True while a live Windows "Reopen with Companion" helper (`agy-companion launch
    /// --after-exit`) waits for Antigravity to quit. Set by the sidecar overlay; omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reopen_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_usage_limits: Option<companion_core::CodexRateLimitsSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ollama_balance: Option<OllamaBalanceStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openrouter_key_status: Option<OpenRouterKeyStatusSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opencode_go_usage: Option<companion_providers::OpenCodeGoUsageSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deepseek_balance: Option<DeepSeekBalanceStatus>,
    #[serde(default)]
    pub platform: HostPlatform,
    #[serde(default, skip_serializing_if = "HostSurface::is_desktop_sidecar")]
    pub host_surface: HostSurface,
    #[serde(default)]
    pub account_plan: AccountPlanStatus,
    #[serde(default)]
    pub proxy_rss_bytes: Option<u64>,
    #[serde(default)]
    pub ls_telemetry_active: bool,
    #[serde(default)]
    pub last_catalog_refresh_at_ms: Option<u64>,
    /// True when this mutation response force-warmed Antigravity `language_server`'s model
    /// catalog cache (`GetAvailableModels({ forceRefresh: true })`), so a quick webview reload
    /// (`⌘R` on macOS) updates the picker without quitting Antigravity. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ls_catalog_refreshed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateStatusSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_subscription: Option<AntigravitySubscription>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_subscription_state: Option<AntigravitySubscriptionState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntigravitySubscriptionState {
    Loading,
    Ready,
    Unavailable,
}

/// Personal Antigravity subscription tier plus its rolling quota buckets, sourced from the
/// local Antigravity Language Server (`GetUserStatus` + `RetrieveUserQuotaSummary`).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravitySubscription {
    pub tier_name: String,
    pub email: Option<String>,
    pub groups: Vec<AntigravityQuotaGroup>,
}

impl fmt::Debug for AntigravitySubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AntigravitySubscription")
            .field("tier_name", &self.tier_name)
            .field("email", &self.email.as_ref().map(|_| "<redacted>"))
            .field("groups", &self.groups)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravityQuotaGroup {
    pub display_name: String,
    pub buckets: Vec<AntigravityQuotaBucket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravityQuotaBucket {
    pub window: String,
    pub remaining_fraction: f64,
    pub resets_at_ms: Option<u64>,
    pub disabled: bool,
}

fn non_blank(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// Rolling windows the UI knows how to label, in display order; other windows are dropped.
const ANTIGRAVITY_QUOTA_WINDOWS: [&str; 2] = ["5h", "weekly"];

impl AntigravityQuotaBucket {
    fn from_ls(bucket: &LsQuotaBucket) -> Option<Self> {
        let window = non_blank(bucket.window.as_deref())
            .filter(|w| ANTIGRAVITY_QUOTA_WINDOWS.contains(w))?
            .to_string();
        let remaining_fraction = if bucket.remaining_fraction.is_finite() {
            bucket.remaining_fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some(Self {
            window,
            remaining_fraction,
            resets_at_ms: bucket.reset_time_ms(),
            disabled: bucket.disabled,
        })
    }
}

impl AntigravitySubscription {
    /// Returns `None` unless the account has a consumer tier and at least one non-empty quota
    /// group (organization and pay-as-you-go accounts have no consumer quota summary).
    pub fn from_ls(status: &LsUserStatus, quota: &LsUserQuotaSummary) -> Option<Self> {
        let tier = status.user_tier.as_ref()?;
        let tier_name = non_blank(tier.name.as_deref())
            .or_else(|| non_blank(tier.id.as_deref()))?
            .to_string();
        let groups: Vec<AntigravityQuotaGroup> = quota
            .groups
            .iter()
            .filter_map(|group| {
                let display_name = group
                    .display_name
                    .as_deref()
                    .filter(|name| !name.trim().is_empty())?;
                let mut buckets: Vec<AntigravityQuotaBucket> = group
                    .buckets
                    .iter()
                    .filter_map(AntigravityQuotaBucket::from_ls)
                    .collect();
                if buckets.is_empty() {
                    return None;
                }
                let weekly_exhausted = buckets
                    .iter()
                    .any(|b| b.window == "weekly" && b.remaining_fraction <= 0.0);
                if weekly_exhausted {
                    for bucket in &mut buckets {
                        if bucket.window == "5h" {
                            if bucket.remaining_fraction > 0.0 {
                                bucket.disabled = true;
                            }
                            bucket.remaining_fraction = 0.0;
                        }
                    }
                }
                buckets.sort_by_key(|b| {
                    ANTIGRAVITY_QUOTA_WINDOWS
                        .iter()
                        .position(|w| *w == b.window)
                });
                Some(AntigravityQuotaGroup {
                    display_name: display_name.to_string(),
                    buckets,
                })
            })
            .collect();
        if groups.is_empty() {
            return None;
        }
        Some(Self {
            tier_name,
            email: non_blank(status.email.as_deref()).map(str::to_string),
            groups,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UsageRangeArg {
    #[serde(rename = "1d")]
    Today,
    #[serde(rename = "7d")]
    Days7,
    #[serde(rename = "30d")]
    Days30,
}

impl From<UsageRangeArg> for UsageRange {
    fn from(arg: UsageRangeArg) -> Self {
        match arg {
            UsageRangeArg::Today => Self::Today,
            UsageRangeArg::Days7 => Self::Days7,
            UsageRangeArg::Days30 => Self::Days30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetUsageArgs {
    pub range: UsageRangeArg,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProxySettingsPatch {
    pub host: Option<String>,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CloudCodeSettingsPatch {
    pub upstream: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyPatch {
    Clear,
    Set(String),
}

impl fmt::Debug for ApiKeyPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clear => f.write_str("ApiKeyPatch::Clear"),
            Self::Set(raw) => f
                .debug_tuple("ApiKeyPatch::Set")
                .field(&api_key_hint(Some(raw)))
                .finish(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeminiSettingsPatch {
    pub api_key: Option<ApiKeyPatch>,
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    pub enabled_models: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodexSettingsPatch {
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option_u64")]
    pub compaction_window: Option<Option<u64>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OllamaSettingsPatch {
    pub api_key: Option<ApiKeyPatch>,
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    pub enabled_models: Option<Vec<String>>,
}

fn deserialize_double_option_u64<'de, D>(deserializer: D) -> Result<Option<Option<u64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<u64>::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OllamaLocalSettingsPatch {
    pub enabled: Option<bool>,
    pub base_url: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_double_option_u64")]
    pub num_ctx: Option<Option<u64>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpenRouterSettingsPatch {
    pub api_key: Option<ApiKeyPatch>,
    pub base_url: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
    pub zdr_only: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProvidersSettingsPatch {
    pub gemini: Option<GeminiSettingsPatch>,
    pub codex: Option<CodexSettingsPatch>,
    pub ollama: Option<OllamaSettingsPatch>,
    pub ollama_local: Option<OllamaLocalSettingsPatch>,
    pub openrouter: Option<OpenRouterSettingsPatch>,
    pub custom_endpoints: Option<Vec<CustomEndpointConfig>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SaveSettingsArgs {
    pub proxy: Option<ProxySettingsPatch>,
    pub cloudcode: Option<CloudCodeSettingsPatch>,
    pub providers: Option<ProvidersSettingsPatch>,
    pub account_plan: Option<AccountPlan>,
    #[serde(default)]
    pub check_for_updates: Option<bool>,
}

impl From<ProxySettingsPatch> for ProxyConfigPatch {
    fn from(patch: ProxySettingsPatch) -> Self {
        Self {
            host: patch.host,
            port: patch.port,
        }
    }
}

impl From<CloudCodeSettingsPatch> for CloudCodeConfigPatch {
    fn from(patch: CloudCodeSettingsPatch) -> Self {
        Self {
            upstream: patch.upstream,
        }
    }
}

impl From<GeminiSettingsPatch> for GeminiConfigPatch {
    fn from(patch: GeminiSettingsPatch) -> Self {
        Self {
            base_url: patch.base_url,
            default_model: patch.default_model,
            enabled_models: patch.enabled_models,
            timeout_secs: None,
        }
    }
}

impl From<CodexSettingsPatch> for CodexConfigPatch {
    fn from(patch: CodexSettingsPatch) -> Self {
        Self {
            base_url: patch.base_url,
            default_model: patch.default_model,
            enabled_models: patch.enabled_models,
            timeout_secs: None,
            compaction_window: patch.compaction_window,
        }
    }
}

impl From<OllamaSettingsPatch> for OllamaConfigPatch {
    fn from(patch: OllamaSettingsPatch) -> Self {
        Self {
            base_url: patch.base_url,
            default_model: patch.default_model,
            enabled_models: patch.enabled_models,
            timeout_secs: None,
        }
    }
}

impl From<OllamaLocalSettingsPatch> for OllamaLocalConfigPatch {
    fn from(patch: OllamaLocalSettingsPatch) -> Self {
        Self {
            enabled: patch.enabled,
            base_url: patch.base_url,
            enabled_models: patch.enabled_models,
            timeout_secs: patch.timeout_secs,
            num_ctx: patch.num_ctx,
        }
    }
}

impl From<OpenRouterSettingsPatch> for OpenRouterConfigPatch {
    fn from(patch: OpenRouterSettingsPatch) -> Self {
        Self {
            base_url: patch.base_url,
            enabled_models: patch.enabled_models,
            timeout_secs: patch.timeout_secs,
            zdr_only: patch.zdr_only,
        }
    }
}

pub(crate) struct SplitSettingsPatch {
    pub config_patch: ConfigPatch,
    pub gemini_api_key: Option<ApiKeyPatch>,
    pub ollama_api_key: Option<ApiKeyPatch>,
    pub openrouter_api_key: Option<ApiKeyPatch>,
    pub has_config_changes: bool,
}

impl SaveSettingsArgs {
    pub(crate) fn into_config_and_auth_patches(mut self) -> Result<SplitSettingsPatch, String> {
        let gemini_api_key = self
            .providers
            .as_mut()
            .and_then(|p| p.gemini.as_mut())
            .and_then(|g| g.api_key.take());
        let ollama_api_key = self
            .providers
            .as_mut()
            .and_then(|p| p.ollama.as_mut())
            .and_then(|o| o.api_key.take());
        let openrouter_api_key = self
            .providers
            .as_mut()
            .and_then(|p| p.openrouter.as_mut())
            .and_then(|o| o.api_key.take());

        let has_config_changes = self
            .proxy
            .as_ref()
            .is_some_and(|p| p.host.is_some() || p.port.is_some())
            || self
                .cloudcode
                .as_ref()
                .is_some_and(|c| c.upstream.is_some())
            || self.account_plan.is_some()
            || self
                .providers
                .as_ref()
                .and_then(|p| p.gemini.as_ref())
                .is_some_and(|g| {
                    g.base_url.is_some() || g.default_model.is_some() || g.enabled_models.is_some()
                })
            || self
                .providers
                .as_ref()
                .and_then(|p| p.codex.as_ref())
                .is_some_and(|c| {
                    c.base_url.is_some()
                        || c.default_model.is_some()
                        || c.enabled_models.is_some()
                        || c.compaction_window.is_some()
                })
            || self
                .providers
                .as_ref()
                .and_then(|p| p.ollama.as_ref())
                .is_some_and(|o| {
                    o.base_url.is_some() || o.default_model.is_some() || o.enabled_models.is_some()
                })
            || self
                .providers
                .as_ref()
                .and_then(|p| p.ollama_local.as_ref())
                .is_some_and(|o| {
                    o.enabled.is_some()
                        || o.base_url.is_some()
                        || o.enabled_models.is_some()
                        || o.timeout_secs.is_some()
                        || o.num_ctx.is_some()
                })
            || self
                .providers
                .as_ref()
                .and_then(|p| p.openrouter.as_ref())
                .is_some_and(|o| {
                    o.base_url.is_some()
                        || o.enabled_models.is_some()
                        || o.timeout_secs.is_some()
                        || o.zdr_only.is_some()
                })
            || self
                .providers
                .as_ref()
                .is_some_and(|p| p.custom_endpoints.is_some())
            || self.check_for_updates.is_some();

        let config_patch = ConfigPatch::try_from(self)?;
        Ok(SplitSettingsPatch {
            config_patch,
            gemini_api_key,
            ollama_api_key,
            openrouter_api_key,
            has_config_changes,
        })
    }
}

impl From<ProvidersSettingsPatch> for ProvidersConfigPatch {
    fn from(patch: ProvidersSettingsPatch) -> Self {
        Self {
            gemini: patch.gemini.map(Into::into),
            codex: patch.codex.map(Into::into),
            ollama: patch.ollama.map(Into::into),
            ollama_local: patch.ollama_local.map(Into::into),
            openrouter: patch.openrouter.map(Into::into),
            opencode_go: None,
            custom_endpoints: patch.custom_endpoints,
        }
    }
}

impl TryFrom<SaveSettingsArgs> for ConfigPatch {
    type Error = String;

    fn try_from(args: SaveSettingsArgs) -> Result<Self, Self::Error> {
        let has_legacy_upstream = args
            .cloudcode
            .as_ref()
            .and_then(|c| c.upstream.as_ref())
            .is_some();
        if args.account_plan.is_some() && has_legacy_upstream {
            return Err("cannot specify both account_plan and cloudcode.upstream".to_string());
        }

        let cloudcode = match args.account_plan {
            Some(plan) => Some(CloudCodeConfigPatch {
                upstream: Some(plan.to_upstream_str().to_string()),
            }),
            None => args.cloudcode.map(Into::into),
        };

        Ok(Self {
            proxy: args.proxy.map(Into::into),
            cloudcode,
            providers: args.providers.map(Into::into),
            launcher_auto_start: None,
            check_for_updates: args.check_for_updates.map(Some),
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestConnectionProvider {
    #[default]
    Gemini,
    Codex,
    Ollama,
    OllamaLocal,
    #[serde(rename = "openrouter")]
    OpenRouter,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GetOllamaLocalModelsArgs {
    pub force_refresh: Option<bool>,
    pub base_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetOllamaLocalModelsResult {
    pub reachable: bool,
    pub models: Vec<LocalOllamaModelInfo>,
    pub cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TestConnectionArgs {
    pub provider: TestConnectionProvider,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestConnectionPayload {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenRouterCatalogScope {
    #[default]
    All,
    Coding,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GetOpenRouterModelsArgs {
    pub query: Option<String>,
    pub scope: Option<OpenRouterCatalogScope>,
    pub free_only: Option<bool>,
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GetOpenRouterModelsResult {
    pub models: Vec<OpenRouterModelInfo>,
    pub total_count: usize,
    pub coding_ready_count: usize,
    pub zdr_fetched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zdr_error: Option<String>,
    pub cached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    pub curated_models: Vec<ModelPreset>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GetOpenRouterKeyArgs {
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GetOpenRouterKeyResult {
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_status: Option<OpenRouterKeyStatusSnapshot>,
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartCodexLoginPayload {
    pub authorize_url: String,
    pub callback_listening: bool,
    pub manual_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteCodexLoginArgs {
    pub callback_input: String,
}

fn default_custom_endpoint_timeout_secs() -> u64 {
    DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS
}

fn default_custom_session_id_header() -> String {
    companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveCustomEndpointArgs {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub enabled_models: Vec<String>,
    #[serde(default)]
    pub manual_models: Vec<CustomManualModelConfig>,
    #[serde(default)]
    pub model_metadata: std::collections::BTreeMap<String, companion_core::CustomModelMetadata>,
    #[serde(default = "default_custom_endpoint_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_custom_session_id_header")]
    pub session_id_header: String,
    #[serde(default)]
    pub capabilities: Option<ChatCompletionCapabilities>,
    #[serde(default)]
    pub api_key: Option<ApiKeyPatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteCustomEndpointArgs {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverCustomModelsArgs {
    #[serde(default)]
    pub id: Option<String>,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<ApiKeyPatch>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverCustomModelsResult {
    pub supported: bool,
    pub normalized_base_url: String,
    #[serde(default)]
    pub models: Vec<DiscoveredCustomModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestCustomEndpointArgs {
    #[serde(default)]
    pub id: Option<String>,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<ApiKeyPatch>,
    #[serde(default)]
    pub probe_model: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCustomEndpointResult {
    pub ok: bool,
    pub discovery_supported: bool,
    pub normalized_base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub models_found: usize,
    pub message: String,
}
