//! Cached Ollama Cloud balance/quota snapshots and poll-cooldown state beside `usage.db`.

use serde::{Deserialize, Serialize};

pub const OLLAMA_QUOTA_DB_FILENAME: &str = "ollama-quota.db";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaIncludedUsdBalance {
    pub balance_usd: f64,
    pub allowance_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_until: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaLegacyQuotaWindow {
    pub remaining_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OllamaBalanceSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included: Option<OllamaIncludedUsdBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purchased_balance_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<OllamaLegacyQuotaWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<OllamaLegacyQuotaWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_tier: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaQuotaRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<OllamaBalanceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    pub next_allowed_poll_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at_ms: Option<u64>,
}

#[cfg(feature = "sqlite")]
mod store;
#[cfg(feature = "sqlite")]
pub use store::OllamaQuotaStore;

#[cfg(all(test, feature = "sqlite"))]
mod tests;
