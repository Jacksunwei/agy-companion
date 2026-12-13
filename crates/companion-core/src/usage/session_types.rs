//! Wire types for exact per-conversation ("session") usage totals.
//!
//! These are part of the settings payload, so they live outside the `sqlite` feature gate:
//! a serialized struct whose fields appear or disappear depending on a cargo feature is a
//! wire contract nobody can rely on. The query that fills them is
//! [`super::session::query_session_usage`], which *is* gated because it opens the log.

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::protocol::ModelSessionStats;

/// Which conversation a [`SessionUsage`] describes and how far the totals reach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUsageScope {
    /// The focused conversation.
    pub conversation_id: String,
    /// Top-most ancestor of [`Self::conversation_id`], resolved by walking
    /// `parent_conversation_id` (not read from `root_conversation_id`, which can hold the
    /// direct parent instead of the session root).
    pub root_conversation_id: String,
    /// Whether the focused conversation was itself spawned by another conversation.
    pub is_subagent: bool,
    /// Number of conversations in the focused conversation's tree, including the focused
    /// conversation itself. The focus is counted even when the log holds no calls of its
    /// own but names it as a parent, so "3 conversations" never means "3 with events".
    pub conversation_count: u64,
    /// Always `None`: these totals are lifetime totals and are never windowed.
    #[serde(default)]
    pub since_utc: Option<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Lifetime totals for a conversation tree.
///
/// `input` is the raw prompt-token sum; `cached` is the subset the provider served from
/// cache; `output` excludes `reasoning` (the pricing rule adds them, the protocol keeps
/// them apart).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionUsageTotals {
    pub requests: u64,
    pub input: u64,
    pub cached: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
    /// `cached / input`, clamped to `1.0` the way the pricing rule clamps
    /// `cached = min(input, cached)`. `0.0` when no input tokens were recorded.
    pub cache_hit_ratio: f64,
}

/// One `by_model` row. Aliased to the protocol shape so the Monitor's existing
/// renderer/estimator consumes it unchanged: `subagent` is the sub-agent slice of the
/// row's own totals (never an extra amount), and `total = main + subagent`.
pub type SessionUsageRow = ModelSessionStats;

/// Exact lifetime usage of one conversation and its whole descendant tree.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionUsage {
    /// `None` when there was nothing to read (missing directory, missing log, empty or
    /// pre-v2 schema). Callers render that as "log unavailable", not as a zero session.
    #[serde(default)]
    pub scope: Option<SessionUsageScope>,
    pub totals: SessionUsageTotals,
    pub by_model: Vec<SessionUsageRow>,
    /// When the numbers were read. Lifetime totals do not move on their own, but the
    /// panel shows freshness and the sidecar caches on it.
    pub generated_at_utc: String,
    /// `MAX(timestamp_utc)` over the scope's rows: the newest call the log knows about,
    /// which is what the panel shows instead of inventing an in-flight count. `None` when
    /// the scope has no rows at all.
    #[serde(default)]
    pub last_persisted_at_utc: Option<String>,
}

impl SessionUsage {
    /// The "nothing to read" value: no scope, zero totals, no rows.
    pub fn empty_at(now: DateTime<Utc>) -> Self {
        Self {
            scope: None,
            totals: SessionUsageTotals::default(),
            by_model: Vec::new(),
            generated_at_utc: now.to_rfc3339_opts(SecondsFormat::Secs, true),
            last_persisted_at_utc: None,
        }
    }

    /// A readable answer with nothing in it: the conversation exists but the log holds no
    /// calls for it (fresh install, or a conversation that has not run yet). Distinct from
    /// [`Self::empty_at`], which means there was no log to read at all.
    pub fn no_calls_at(conversation_id: &str, now: DateTime<Utc>) -> Self {
        Self {
            scope: Some(SessionUsageScope {
                conversation_id: conversation_id.to_string(),
                root_conversation_id: conversation_id.to_string(),
                is_subagent: false,
                conversation_count: 0,
                since_utc: None,
            }),
            totals: SessionUsageTotals::default(),
            by_model: Vec::new(),
            generated_at_utc: now.to_rfc3339_opts(SecondsFormat::Secs, true),
            last_persisted_at_utc: None,
        }
    }

    /// The payload form: `None` when there is no scope to report (an unsanitizable
    /// conversation id) or when the log exists and cannot be read; `Some` otherwise —
    /// including a missing log or a readable one that holds no calls yet, both of which are
    /// real answers ("no calls yet"), not an outage.
    pub fn into_available(self) -> Option<Self> {
        if self.scope.is_some() {
            Some(self)
        } else {
            None
        }
    }
}
