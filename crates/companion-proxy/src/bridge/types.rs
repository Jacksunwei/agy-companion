use std::collections::BTreeMap;
use std::sync::Arc;

use companion_core::{
    CodexRateLimitsSnapshot, CodexSignInBinding, OllamaQuotaRecord, OpenRouterKeyStatusRecord,
};
use companion_providers::{BoxFuture, OpenCodeGoUsageSnapshot};
use serde::{Deserialize, Serialize};

use crate::activity::TelemetryProvider;

/// Maximum serialized byte size of a single MCP tool text payload (`16 KiB`).
pub const MAX_MCP_TOOL_PAYLOAD_BYTES: usize = 16 * 1024;
/// Maximum variants returned by `provider_status`.
pub const MAX_PROVIDER_STATUS_VARIANTS: usize = 24;
/// Maximum `limit` accepted by `find_models`.
pub const MAX_FIND_MODELS_LIMIT: usize = 15;
/// Default `limit` for `find_models`.
pub const DEFAULT_FIND_MODELS_LIMIT: usize = 12;
/// Maximum `query` byte length accepted by `find_models`.
pub const MAX_FIND_MODELS_QUERY_BYTES: usize = 64;

/// Synchronous, SQLite-free loader hook for Codex passive rate-limit snapshots.
pub type CodexQuotaLoader =
    Arc<dyn Fn(&CodexSignInBinding) -> Option<CodexRateLimitsSnapshot> + Send + Sync>;

/// Synchronous, SQLite-free loader hook for Ollama Cloud balance/quota snapshots.
pub type OllamaQuotaLoader = Arc<dyn Fn() -> Option<OllamaQuotaRecord> + Send + Sync>;

/// Synchronous, SQLite-free loader hook for OpenRouter `/api/v1/key` snapshots.
pub type OpenRouterKeyStatusLoader =
    Arc<dyn Fn() -> Option<OpenRouterKeyStatusRecord> + Send + Sync>;

/// Asynchronous fetcher hook for Sidecar's read-only LS snapshot (`GET /_bridge/v1/ls-snapshot`).
/// Receives optional validated loopback `X-Agyc-Client-Ls-Address`.
pub type SidecarSnapshotFetcher =
    Arc<dyn Fn(Option<&str>) -> BoxFuture<'static, Option<SidecarLsSnapshot>> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntigravitySubscriptionState {
    Loading,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravityQuotaBucket {
    pub window: String,
    pub remaining_fraction: f64,
    pub resets_at_ms: Option<u64>,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravityQuotaGroup {
    pub display_name: String,
    pub buckets: Vec<AntigravityQuotaBucket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedactedAntigravitySubscription {
    pub tier_name: String,
    pub groups: Vec<AntigravityQuotaGroup>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidecarLsModelEntry {
    pub label: String,
    pub model_id: Option<String>,
    pub alias: Option<String>,
    pub model_url: Option<String>,
    pub provider_enum: Option<String>,
    pub in_client_configs: bool,
    pub disabled: bool,
    pub quota_remaining_fraction: Option<f64>,
    pub quota_resets_at_utc: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SidecarLsSnapshot {
    pub schema_version: u32,
    pub pid: u32,
    pub started_at_ms: u64,
    pub ls_connected: bool,
    pub ls_hydrated: bool,
    pub hybrid_active: bool,
    pub antigravity_subscription: Option<RedactedAntigravitySubscription>,
    pub antigravity_subscription_state: Option<AntigravitySubscriptionState>,
    pub opencode_go_usage: Option<OpenCodeGoUsageSnapshot>,
    pub models: Vec<SidecarLsModelEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderStatusArgs {
    pub include_unconfigured: bool,
    pub include_non_callable: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindModelsPrivacy {
    #[default]
    Any,
    ZdrOnly,
    LocalOnly,
}

fn default_true() -> bool {
    true
}

fn default_find_limit() -> usize {
    DEFAULT_FIND_MODELS_LIMIT
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FindModelsArgs {
    pub provider: Option<String>,
    pub query: Option<String>,
    pub privacy: FindModelsPrivacy,
    #[serde(default = "default_true")]
    pub requires_tools: bool,
    pub requires_vision: bool,
    pub min_ctx_k: Option<u64>,
    #[serde(default = "default_true")]
    pub callable_only: bool,
    pub enabled_only: bool,
    #[serde(default = "default_find_limit")]
    pub limit: usize,
}

impl Default for FindModelsArgs {
    fn default() -> Self {
        Self {
            provider: None,
            query: None,
            privacy: FindModelsPrivacy::Any,
            requires_tools: true,
            requires_vision: false,
            min_ctx_k: None,
            callable_only: true,
            enabled_only: false,
            limit: DEFAULT_FIND_MODELS_LIMIT,
        }
    }
}

impl FindModelsArgs {
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(ref provider) = self.provider
            && TelemetryProvider::from_str_name(provider).is_none()
        {
            return Err("invalid provider");
        }
        if let Some(ref query) = self.query
            && (query.len() > MAX_FIND_MODELS_QUERY_BYTES || query.chars().any(char::is_control))
        {
            return Err("invalid query");
        }
        if let Some(min_ctx_k) = self.min_ctx_k
            && min_ctx_k > 100_000
        {
            return Err("invalid min_ctx_k");
        }
        if self.limit == 0 || self.limit > MAX_FIND_MODELS_LIMIT {
            return Err("invalid limit");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpDispatchInfo {
    pub mode: String,
    pub ls_hydrated: bool,
    pub hybrid_active: bool,
    pub proxy_reachable: bool,
    pub issue: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpModelVariant {
    pub provider: String,
    pub id: String,
    pub effort: Option<String>,
    pub invoke_subagent_model: Option<String>,
    pub create_conversation_model_id: Option<String>,
    pub routing_slug: Option<String>,
    pub callable_via_invoke_subagent: bool,
    pub ctx_k: u64,
    pub cost_tier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_per_1m: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ls_w5h_pct: Option<u8>,
    pub caps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zdr_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityGroupStatus {
    pub name: String,
    pub w5h_pct: Option<u8>,
    pub weekly_pct: Option<u8>,
    pub resets_5h_utc: Option<u64>,
    pub resets_weekly_utc: Option<u64>,
    pub headroom: String,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderStatusEntry {
    pub ready: bool,
    pub quota_source: String,
    pub headroom: String,
    pub in_flight: usize,
    pub recommended_max_concurrency: u32,
    pub cooldown_until_utc: Option<u64>,
    pub recent_429s: u32,
    pub observed_at_utc: Option<u64>,
    pub stale: bool,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<AntigravityGroupStatus>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w5h_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_5h_utc: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_weekly_utc: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zdr_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zdr_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_free_tier: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_remaining_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_model_daily_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_remaining_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchased_balance_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub single_model_preferred: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderStatusOutput {
    pub dispatch: McpDispatchInfo,
    pub providers: BTreeMap<String, ProviderStatusEntry>,
    pub variants: Vec<McpModelVariant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_variants: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindModelsOutput {
    pub total_matches: usize,
    pub returned: usize,
    pub variants: Vec<McpModelVariant>,
}
