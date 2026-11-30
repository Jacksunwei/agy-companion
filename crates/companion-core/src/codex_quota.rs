//! Passive Codex rate-limit snapshots scoped to the current OAuth sign-in.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Random key for one sign-in. This is unrelated to any provider account ID or token.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CodexSignInBinding([u8; 16]);

impl CodexSignInBinding {
    pub fn new_random() -> Self {
        Self(*uuid::Uuid::new_v4().as_bytes())
    }
}

impl fmt::Debug for CodexSignInBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CodexSignInBinding([REDACTED])")
    }
}

// Only the persisted auth format can serialize a binding; neither the snapshot nor the
// observation exposes its bytes via Serde.
pub(crate) mod auth_binding_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::CodexSignInBinding;

    pub fn serialize<S: Serializer>(
        binding: &Option<CodexSignInBinding>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        binding.map(|binding| binding.0).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<CodexSignInBinding>, D::Error> {
        Option::<[u8; 16]>::deserialize(deserializer).map(|bytes| bytes.map(CodexSignInBinding))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CodexRateLimitWindow {
    pub used_percent: f64,
    /// Absolute Unix seconds, as reported by the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    /// Unix milliseconds when these headers were observed locally.
    pub observed_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CodexRateLimitsSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<CodexRateLimitWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly: Option<CodexRateLimitWindow>,
}

#[derive(Debug, Clone)]
pub struct CodexRateLimitObservation {
    pub binding: CodexSignInBinding,
    pub dispatch_seq: u64,
    pub limits: CodexRateLimitsSnapshot,
}

#[cfg(feature = "sqlite")]
mod store;
#[cfg(feature = "sqlite")]
pub use store::{CodexQuotaStore, CodexQuotaWriter};

#[cfg(all(test, feature = "sqlite"))]
mod tests;
