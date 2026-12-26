use std::collections::BTreeMap;
use std::sync::Arc;

use companion_core::{
    CodexRateLimitsSnapshot, CodexSignInBinding, OllamaQuotaRecord, OpenRouterKeyStatusRecord,
};
use companion_providers::{BoxFuture, OpenCodeGoUsageSnapshot};
use serde::{Deserialize, Serialize};

/// Maximum serialized byte size of a single MCP tool text payload (`16 KiB`).
pub const MAX_MCP_TOOL_PAYLOAD_BYTES: usize = 16 * 1024;

/// Synchronous, SQLite-free loader hook for Codex passive rate-limit snapshots.
pub type CodexQuotaLoader =
    Arc<dyn Fn(&CodexSignInBinding) -> Option<CodexRateLimitsSnapshot> + Send + Sync>;

/// Synchronous, SQLite-free loader hook for Ollama Cloud balance/quota snapshots.
pub type OllamaQuotaLoader = Arc<dyn Fn() -> Option<OllamaQuotaRecord> + Send + Sync>;

/// Synchronous, SQLite-free loader hook for OpenRouter `/api/v1/key` snapshots.
pub type OpenRouterKeyStatusLoader =
    Arc<dyn Fn() -> Option<OpenRouterKeyStatusRecord> + Send + Sync>;

/// Asynchronous fetcher hook for Sidecar's read-only LS quota snapshot (`GET /_bridge/v1/ls-snapshot`).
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
pub struct SidecarLsSnapshot {
    pub schema_version: u32,
    pub pid: u32,
    pub started_at_ms: u64,
    pub ls_connected: bool,
    pub antigravity_subscription: Option<RedactedAntigravitySubscription>,
    pub antigravity_subscription_state: Option<AntigravitySubscriptionState>,
    pub opencode_go_usage: Option<OpenCodeGoUsageSnapshot>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderStatusArgs {
    pub include_unconfigured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityGroupStatus {
    pub name: String,
    pub w5h_pct: Option<u8>,
    pub weekly_pct: Option<u8>,
    pub resets_5h_utc: Option<u64>,
    pub resets_weekly_utc: Option<u64>,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderStatusEntry {
    pub ready: bool,
    pub quota_source: String,
    pub cooldown_until_utc: Option<u64>,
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
    pub providers: BTreeMap<String, ProviderStatusEntry>,
}
