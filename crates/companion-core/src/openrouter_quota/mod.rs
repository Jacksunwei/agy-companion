//! Cached OpenRouter `/api/v1/key` spend/limit snapshots, `/api/v1/models` live pricing table,
//! and per-call exact USD cost records beside `usage.db` (`v4`).

use serde::{Deserialize, Serialize};

pub const OPENROUTER_QUOTA_DB_FILENAME: &str = "openrouter-quota.db";
pub const OPENROUTER_QUOTA_DB_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenRouterKeyStatusRecord {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenRouterModelPriceRecord {
    pub model_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_usd_per_token: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_usd_per_token: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_usd_per_token: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_usd_per_token: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_usd: Option<f64>,
    pub supports_reasoning: bool,
    pub supports_vision: bool,
    pub supports_tools: bool,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenRouterCallCostRecord {
    pub response_id: String,
    pub timestamp_utc: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_inference_cost_usd: Option<f64>,
    pub is_byok: bool,
}

/// Aggregated spend across OpenRouter calls returned by [`OpenRouterQuotaStore::sum_call_costs_since`].
///
/// Per OpenRouter billing semantics, `cost_usd` is the total USD billed by OpenRouter across all
/// calls (full inference charge for non-BYOK calls; OpenRouter platform fee for BYOK calls), while
/// `byok_upstream_inference_cost_usd` sums `upstream_inference_cost_usd` strictly over `is_byok = 1`
/// rows. Total spend across direct + BYOK calls is `cost_usd + byok_upstream_inference_cost_usd`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenRouterCallCostTotals {
    pub calls: u64,
    pub cost_usd: f64,
    pub byok_upstream_inference_cost_usd: f64,
    pub byok_calls: u64,
}

#[cfg(feature = "sqlite")]
mod store;
#[cfg(feature = "sqlite")]
pub use store::OpenRouterQuotaStore;

#[cfg(all(test, feature = "sqlite"))]
mod tests;
