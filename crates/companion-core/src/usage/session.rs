//! Exact per-conversation ("session") usage totals read straight from `usage.db`.
//!
//! The Monitor's live fold can only see the calls its own process collected, so its
//! numbers drift from the log (`docs/` design: session totals design, recommendation C).
//! This module answers the question the UI actually asks — "what did this conversation
//! and every conversation it spawned cost, over its whole life?" — from persisted rows.
//!
//! Deliberate properties:
//!
//! * **No time window.** There is no `timestamp_utc` predicate anywhere. A window is
//!   exactly the defect that made the old numbers shrink mid-session.
//! * **No caps.** No `LIMIT` on conversations or models, so a session with hundreds of
//!   sub-agents is summed in full.
//! * **Recursive tree, not `root_conversation_id`.** [`super::UsageEvent::root_conversation_id`]
//!   falls back to the *direct parent* when a summary omits the root, so
//!   `WHERE root_conversation_id = ?` silently drops depth-2+ descendants. Walking
//!   `parent_conversation_id` finds them regardless.
//! * **`totals` is the sum of `by_model`.** The footer and the rows can never disagree.
//! * **Read-only, never creates.** A missing log yields zeros instead of an empty database.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::sqlite::{
    SQLITE_BUSY_TIMEOUT_MS, check_schema_version, db_error, read_user_version_with_busy_retry,
    sqlite_i64_to_u64, validate_sqlite_paths,
};
use super::{USAGE_DB_FILENAME, sanitize_conversation_id};
use crate::config::CoreError;
use crate::fs_safe;
use crate::protocol::{ModelSessionStats, SubagentModelStats};

/// Upper bound on ancestor hops when resolving a conversation's session root. The
/// visited-set below already makes cycles terminate; this only bounds the query count.
const MAX_ANCESTOR_HOPS: usize = 64;

/// Recursive descendant walks used by both statements.
///
/// `tree` is seeded at the focused conversation (`?1`); `session_tree` at the session root
/// (`?2`). Each anchor is guarded by `EXISTS` so a conversation the log has never heard of
/// yields an empty tree rather than a phantom single-element tree, and so a conversation
/// that only appears as someone's parent — a root whose own calls were never recorded —
/// still owns the conversations beneath it. `UNION` (not `UNION ALL`) deduplicates, so a
/// cyclic parent pointer terminates too.
///
/// Two walks are needed because they answer different questions: membership (`tree`) and
/// "could the session walk have found this conversation at all" (`session_tree`). When the
/// focus *is* the session root the two are identical and the second costs one extra index
/// probe per level.
const SESSION_SCOPE_CTES: &str = "\
WITH RECURSIVE
tree(cid) AS (
    SELECT ?1
     WHERE EXISTS (
         SELECT 1 FROM usage_events
          WHERE conversation_id = ?1 OR parent_conversation_id = ?1
     )
    UNION
    SELECT e.conversation_id
      FROM usage_events e
      JOIN tree t ON e.parent_conversation_id = t.cid
     WHERE e.conversation_id IS NOT NULL
),
session_tree(cid) AS (
    SELECT ?2
     WHERE EXISTS (
         SELECT 1 FROM usage_events
          WHERE conversation_id = ?2 OR parent_conversation_id = ?2
     )
    UNION
    SELECT e.conversation_id
      FROM usage_events e
      JOIN session_tree s ON e.parent_conversation_id = s.cid
     WHERE e.conversation_id IS NOT NULL
)";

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
    /// panel shows freshness and slice 2 caches on it.
    pub generated_at_utc: String,
}

impl SessionUsage {
    /// The "nothing to read" value: no scope, zero totals, no rows.
    pub fn empty_at(now: DateTime<Utc>) -> Self {
        Self {
            scope: None,
            totals: SessionUsageTotals::default(),
            by_model: Vec::new(),
            generated_at_utc: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        }
    }
}

/// Lifetime session usage for `conversation_id` in the usage log under `usage_dir`.
///
/// A missing directory, missing log, empty log or pre-v2 schema is *not* an error: it
/// returns [`SessionUsage::empty_at`] with `scope: None`, which callers render as "usage
/// log unavailable · partial" rather than as a zero session. An `Err` means the log exists
/// but could not be read — a `-shm` sidecar lost to a crashed writer, a corrupt file, a
/// rejected symlink, a future schema version. Callers must treat `Err` as "log
/// unavailable" too; only a returned value carries numbers.
pub fn query_session_usage(
    usage_dir: &Path,
    conversation_id: &str,
) -> Result<SessionUsage, CoreError> {
    query_session_usage_at(usage_dir, conversation_id, Utc::now())
}

/// [`query_session_usage`] with an explicit clock, so callers and tests can pin
/// `generated_at_utc`.
pub fn query_session_usage_at(
    usage_dir: &Path,
    conversation_id: &str,
    now: DateTime<Utc>,
) -> Result<SessionUsage, CoreError> {
    // Read-only and lazy: a missing directory or log must not create either.
    let Some(conversation_id) = sanitize_conversation_id(conversation_id) else {
        return Ok(SessionUsage::empty_at(now));
    };
    let empty = || SessionUsage::empty_at(now);

    if fs_safe::inspect_existing_dir(usage_dir)?.is_none() {
        return Ok(empty());
    }

    let db_path = usage_dir.join(USAGE_DB_FILENAME);
    if validate_sqlite_paths(&db_path)?.is_none() {
        return Ok(empty());
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn =
        Connection::open_with_flags(&db_path, flags).map_err(|err| db_error(&db_path, err))?;
    conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
        .map_err(|err| db_error(&db_path, err))?;

    let version = read_user_version_with_busy_retry(&db_path, &conn)?;
    check_schema_version(&db_path, version)?;
    // conversation_id / root / parent columns arrive in schema v2.
    if version < 2 {
        return Ok(empty());
    }

    // The session root is resolved first: the orphan rescue below is anchored on it, and
    // `is_subagent` is derived from it so it can never contradict the row-level split.
    let root_conversation_id = resolve_root_conversation_id(&db_path, &conn, &conversation_id)?;
    let is_subagent = root_conversation_id != conversation_id;

    let conversation_count = query_tree_size(&db_path, &conn, &conversation_id)?;
    let mut by_model = query_by_model(&db_path, &conn, &conversation_id, &root_conversation_id)?;

    by_model.sort_by(|a, b| {
        b.input_tokens
            .cmp(&a.input_tokens)
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.source.cmp(&b.source))
    });

    // Sum the rows we are about to hand out, so the footer cannot disagree with them.
    let mut totals = SessionUsageTotals::default();
    for row in &by_model {
        totals.requests = totals.requests.saturating_add(row.requests);
        totals.input = totals.input.saturating_add(row.input_tokens);
        totals.cached = totals.cached.saturating_add(row.cached_tokens);
        totals.output = totals.output.saturating_add(row.output_tokens);
        totals.reasoning = totals.reasoning.saturating_add(row.reasoning_tokens);
    }
    totals.cache_hit_ratio = cache_hit_ratio(totals.input, totals.cached);

    Ok(SessionUsage {
        scope: Some(SessionUsageScope {
            root_conversation_id,
            is_subagent,
            conversation_count,
            conversation_id,
            since_utc: None,
        }),
        totals,
        by_model,
        generated_at_utc: now.to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

fn cache_hit_ratio(input: u64, cached: u64) -> f64 {
    if input == 0 {
        return 0.0;
    }
    let effective_cached = cached.min(input);
    // Both operands are below 2^64 but the ratio is in [0, 1], so the cast is exact
    // enough for display (an f64 carries 53 bits of mantissa).
    effective_cached as f64 / input as f64
}

/// Number of conversations in the focused conversation's descendant tree, including itself.
fn query_tree_size(
    db_path: &Path,
    conn: &Connection,
    conversation_id: &str,
) -> Result<u64, CoreError> {
    let sql = format!("{SESSION_SCOPE_CTES} SELECT COUNT(*) FROM tree");
    let count: i64 = conn
        .query_row(&sql, params![conversation_id, conversation_id], |row| {
            row.get(0)
        })
        .map_err(|err| db_error(db_path, err))?;
    Ok(sqlite_i64_to_u64(count))
}

/// `by_model` rollup for the whole tree, grouped by `(provider, source, model)`.
///
/// One statement, two disjoint membership branches:
///
/// * `conversation_id IN (tree)` — the tree proper, seeded at the focused conversation.
/// * `root_conversation_id = <session root>` and *not reachable from that root* — rows the
///   parent walk cannot place: calls the LS reconciler has not stamped with a conversation
///   id yet, and conversations whose parent link was lost entirely. The `NOT IN` guards
///   keep this branch disjoint from the tree, so nothing is counted twice, and scoping it
///   to `session_tree` rather than to the focus keeps a sub-agent view from absorbing its
///   parent's and siblings' calls (which `root_conversation_id IN (focus, root)` would do:
///   on the reporting user's log that turns an 83-call sub-agent into 724 calls).
///
/// Doing this in SQL rather than with chunked `IN (?, ?, …)` parameter lists means there is
/// no parameter-count ceiling, no multi-statement torn read, and no dedup bookkeeping.
///
/// The sub-agent marker is derived per group: any conversation other than the focused one
/// is a sub-agent, and rows without a conversation id stay on the main row.
fn by_model_sql() -> String {
    format!(
        "{SESSION_SCOPE_CTES}
         SELECT provider,
                source,
                model,
                CASE
                    WHEN conversation_id IS NULL OR conversation_id = ?1 THEN 0
                    ELSE 1
                END AS is_subagent,
                COUNT(*),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(cached_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(reasoning_tokens), 0),
                COALESCE(SUM(latency_ms), 0),
                MAX(model_display_name)
           FROM usage_events
          WHERE conversation_id IN (SELECT cid FROM tree)
             OR (
                 root_conversation_id = ?2
                 AND (
                     conversation_id IS NULL
                     OR conversation_id NOT IN (SELECT cid FROM session_tree)
                 )
             )
          GROUP BY provider, source, model, is_subagent"
    )
}

fn query_by_model(
    db_path: &Path,
    conn: &Connection,
    conversation_id: &str,
    root_conversation_id: &str,
) -> Result<Vec<SessionUsageRow>, CoreError> {
    let sql = by_model_sql();

    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(db_path, err))?;
    let rows = stmt
        .query_map(params![conversation_id, root_conversation_id], |row| {
            let is_subagent = row.get::<_, i64>(3)? != 0;
            Ok((
                ModelSessionStats {
                    provider: row.get(0)?,
                    source: row.get(1)?,
                    model: row.get(2)?,
                    model_display_name: row.get(10)?,
                    requests: sqlite_i64_to_u64(row.get(4)?),
                    input_tokens: sqlite_i64_to_u64(row.get(5)?),
                    cached_tokens: sqlite_i64_to_u64(row.get(6)?),
                    output_tokens: sqlite_i64_to_u64(row.get(7)?),
                    reasoning_tokens: sqlite_i64_to_u64(row.get(8)?),
                    total_latency_ms: sqlite_i64_to_u64(row.get(9)?),
                    subagent: None,
                },
                is_subagent,
            ))
        })
        .map_err(|err| db_error(db_path, err))?;

    let mut folded: BTreeMap<(String, String, String), ModelSessionStats> = BTreeMap::new();
    for row in rows {
        let (row, is_subagent) = row.map_err(|err| db_error(db_path, err))?;
        let key = (row.provider.clone(), row.source.clone(), row.model.clone());
        let entry = folded.entry(key).or_insert_with(|| ModelSessionStats {
            provider: row.provider.clone(),
            source: row.source.clone(),
            model: row.model.clone(),
            model_display_name: None,
            requests: 0,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            total_latency_ms: 0,
            subagent: None,
        });

        entry.requests = entry.requests.saturating_add(row.requests);
        entry.input_tokens = entry.input_tokens.saturating_add(row.input_tokens);
        entry.cached_tokens = entry.cached_tokens.saturating_add(row.cached_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(row.output_tokens);
        entry.reasoning_tokens = entry.reasoning_tokens.saturating_add(row.reasoning_tokens);
        entry.total_latency_ms = entry.total_latency_ms.saturating_add(row.total_latency_ms);
        entry.model_display_name = entry.model_display_name.take().max(row.model_display_name);

        if is_subagent {
            let sub = entry
                .subagent
                .get_or_insert_with(SubagentModelStats::default);
            sub.requests = sub.requests.saturating_add(row.requests);
            sub.input_tokens = sub.input_tokens.saturating_add(row.input_tokens);
            sub.cached_tokens = sub.cached_tokens.saturating_add(row.cached_tokens);
            sub.output_tokens = sub.output_tokens.saturating_add(row.output_tokens);
            sub.reasoning_tokens = sub.reasoning_tokens.saturating_add(row.reasoning_tokens);
        }
    }

    Ok(folded.into_values().collect())
}

/// Walks `parent_conversation_id` upwards to the top-most ancestor.
///
/// `root_conversation_id` cannot be used for this: it is written from the spawning
/// summary and degrades to the *direct parent* when the summary omits the real root.
fn resolve_root_conversation_id(
    db_path: &Path,
    conn: &Connection,
    conversation_id: &str,
) -> Result<String, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT parent_conversation_id
               FROM usage_events
              WHERE conversation_id = ?1 AND parent_conversation_id IS NOT NULL
              LIMIT 1",
        )
        .map_err(|err| db_error(db_path, err))?;

    let mut current = conversation_id.to_string();
    let mut seen: HashSet<String> = HashSet::from([current.clone()]);
    for _ in 0..MAX_ANCESTOR_HOPS {
        let parent: Option<String> = stmt
            .query_row(params![current], |row| row.get(0))
            .optional()
            .map_err(|err| db_error(db_path, err))?;
        match parent {
            Some(parent) if seen.insert(parent.clone()) => current = parent,
            _ => break,
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::usage::{SqliteUsageSink, TelemetrySource, UsageEvent};

    const ROOT: &str = "81e60d87-4d1f-4933-af6d-9d2f2adad663";
    const CHILD: &str = "14df2d73-08a5-4640-a386-0bd524f3d902";
    const GRANDCHILD: &str = "2d0a19ee-d059-4da8-b69d-455a039ea733";
    const UNRELATED: &str = "0306558b-f4b8-48c7-a1b3-3b8a208578d7";
    const MODEL: &str = "deepseek-v4.1-flash:1017";

    fn parse_utc(ts: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(ts)
            .expect("valid rfc3339")
            .with_timezone(&Utc)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_event(
        request_id: &str,
        model: &str,
        conversation_id: Option<&str>,
        root_conversation_id: Option<&str>,
        parent_conversation_id: Option<&str>,
        input: u64,
        cached: u64,
        output: u64,
        reasoning: u64,
    ) -> UsageEvent {
        UsageEvent {
            timestamp_utc: "2026-05-15T10:00:00Z".to_string(),
            request_id: request_id.to_string(),
            provider: "ollama".to_string(),
            model: model.to_string(),
            input_tokens: input,
            output_tokens: output,
            cached_tokens: cached,
            reasoning_tokens: reasoning,
            latency_ms: 1_000,
            source: "proxy".to_string(),
            response_id: None,
            conversation_id: conversation_id.map(str::to_string),
            root_conversation_id: root_conversation_id.map(str::to_string),
            parent_conversation_id: parent_conversation_id.map(str::to_string),
            cache_write_tokens: 0,
            ttft_ms: None,
            model_display_name: None,
            telemetry_source: TelemetrySource::Proxy,
            cascade_step_index: None,
            project: None,
        }
    }

    fn usage_dir(tmp: &TempDir) -> PathBuf {
        tmp.path().join("usage")
    }

    fn record(sink: &SqliteUsageSink, event: UsageEvent) {
        sink.record_checked(&event).expect("record usage event");
    }

    fn query(dir: &Path, conversation_id: &str) -> SessionUsage {
        query_session_usage_at(dir, conversation_id, parse_utc("2026-05-15T12:00:00Z"))
            .expect("query session usage")
    }

    fn assert_totals_match_rows(usage: &SessionUsage) {
        let requests: u64 = usage.by_model.iter().map(|row| row.requests).sum();
        let input: u64 = usage.by_model.iter().map(|row| row.input_tokens).sum();
        let cached: u64 = usage.by_model.iter().map(|row| row.cached_tokens).sum();
        let output: u64 = usage.by_model.iter().map(|row| row.output_tokens).sum();
        let reasoning: u64 = usage.by_model.iter().map(|row| row.reasoning_tokens).sum();
        assert_eq!(
            usage.totals.requests, requests,
            "requests: totals vs Σ rows"
        );
        assert_eq!(usage.totals.input, input, "input: totals vs Σ rows");
        assert_eq!(usage.totals.cached, cached, "cached: totals vs Σ rows");
        assert_eq!(usage.totals.output, output, "output: totals vs Σ rows");
        assert_eq!(
            usage.totals.reasoning, reasoning,
            "reasoning: totals vs Σ rows"
        );
    }

    #[test]
    fn missing_log_returns_no_scope_without_creating_files() {
        let tmp = TempDir::new().expect("tempdir");
        let missing_dir = tmp.path().join("does-not-exist");

        let usage = query(&missing_dir, ROOT);
        assert_eq!(usage.scope, None);
        assert_eq!(usage.totals, SessionUsageTotals::default());
        assert!(usage.by_model.is_empty());
        assert!(!missing_dir.exists(), "must not create the usage dir");

        let empty_dir = tmp.path().join("empty");
        std::fs::create_dir_all(&empty_dir).expect("mkdir");
        let usage = query(&empty_dir, ROOT);
        assert_eq!(usage.scope, None);
        assert!(
            !empty_dir.join(USAGE_DB_FILENAME).exists(),
            "must not create usage.db"
        );
    }

    #[test]
    fn invalid_conversation_id_is_not_bound_to_sql() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
        record(
            &sink,
            make_event("req-1", MODEL, Some(ROOT), Some(ROOT), None, 10, 0, 1, 0),
        );

        // `'` and over-long ids cannot reach the query.
        for id in ["", "short", "bad'id", &"x".repeat(65)] {
            assert_eq!(query(&usage_dir(&tmp), id).scope, None);
        }
        assert_eq!(query(&usage_dir(&tmp), ROOT).totals.requests, 1);
    }

    #[test]
    fn includes_depth_two_descendant_whose_root_fell_back_to_its_parent() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

        // Root rows.
        record(
            &sink,
            make_event(
                "req-root-1",
                MODEL,
                Some(ROOT),
                Some(ROOT),
                None,
                1_000,
                900,
                100,
                0,
            ),
        );
        record(
            &sink,
            make_event(
                "req-root-2",
                MODEL,
                Some(ROOT),
                Some(ROOT),
                None,
                1_000,
                900,
                100,
                0,
            ),
        );
        // Direct child, correctly stamped with the session root.
        record(
            &sink,
            make_event(
                "req-child",
                MODEL,
                Some(CHILD),
                Some(ROOT),
                Some(ROOT),
                2_000,
                1_900,
                200,
                0,
            ),
        );
        // Depth-2 child whose `root_conversation_id` fell back to its *direct parent*.
        // A `WHERE root_conversation_id = ?` query drops this row; the parent walk keeps it.
        record(
            &sink,
            make_event(
                "req-grandchild",
                MODEL,
                Some(GRANDCHILD),
                Some(CHILD),
                Some(CHILD),
                4_000,
                3_900,
                400,
                0,
            ),
        );

        let usage = query(&usage_dir(&tmp), ROOT);
        let scope = usage.scope.as_ref().expect("scope");
        assert_eq!(scope.conversation_id.as_str(), ROOT);
        assert_eq!(scope.root_conversation_id.as_str(), ROOT);
        assert!(!scope.is_subagent);
        assert_eq!(scope.conversation_count, 3, "root + child + grandchild");
        assert!(
            scope.since_utc.is_none(),
            "session totals are never windowed"
        );

        assert_eq!(usage.totals.requests, 4);
        assert_eq!(usage.totals.input, 8_000);
        assert_eq!(usage.totals.cached, 7_600);
        assert_eq!(usage.totals.output, 800);
        assert_eq!(usage.by_model.len(), 1, "one model, one folded row");
        let row = &usage.by_model[0];
        assert_eq!(row.requests, 4);
        assert_eq!(row.input_tokens, 8_000);
        // Root rows are the "main" slice; child + grandchild are the sub-agent slice.
        let sub = row.subagent.as_ref().expect("subagent slice");
        assert_eq!(sub.requests, 2);
        assert_eq!(sub.input_tokens, 6_000);
        assert_eq!(sub.output_tokens, 600);
        assert_totals_match_rows(&usage);
    }

    #[test]
    fn nested_focus_scopes_to_its_own_subtree_and_reports_the_true_root() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
        record(
            &sink,
            make_event(
                "req-root",
                MODEL,
                Some(ROOT),
                Some(ROOT),
                None,
                1_000,
                0,
                10,
                0,
            ),
        );
        // `root_conversation_id` records the direct parent, not the session root.
        record(
            &sink,
            make_event(
                "req-child",
                MODEL,
                Some(CHILD),
                Some(ROOT),
                Some(ROOT),
                2_000,
                0,
                20,
                0,
            ),
        );
        record(
            &sink,
            make_event(
                "req-grandchild",
                MODEL,
                Some(GRANDCHILD),
                Some(CHILD),
                Some(CHILD),
                4_000,
                0,
                40,
                0,
            ),
        );

        let usage = query(&usage_dir(&tmp), GRANDCHILD);
        let scope = usage.scope.as_ref().expect("scope");
        assert_eq!(scope.conversation_id.as_str(), GRANDCHILD);
        assert_eq!(
            scope.root_conversation_id.as_str(),
            ROOT,
            "root resolved by walking parents, not by trusting root_conversation_id"
        );
        assert!(scope.is_subagent);
        assert_eq!(
            scope.conversation_count, 1,
            "a leaf focus has no descendants"
        );
        assert_eq!(usage.totals.requests, 1);
        assert_eq!(usage.totals.input, 4_000);
        assert!(
            usage.by_model[0].subagent.is_none(),
            "the sub-agent slice is `calls below the focus`; the focus's own calls are its main slice"
        );
    }

    #[test]
    fn excludes_unrelated_conversation_sharing_the_log() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
        record(
            &sink,
            make_event(
                "req-root",
                MODEL,
                Some(ROOT),
                Some(ROOT),
                None,
                1_000,
                0,
                10,
                0,
            ),
        );
        // Another session entirely: no parent, its own root.
        record(
            &sink,
            make_event(
                "req-other",
                MODEL,
                Some(UNRELATED),
                Some(UNRELATED),
                None,
                9_000,
                0,
                90,
                0,
            ),
        );

        let usage = query(&usage_dir(&tmp), ROOT);
        assert_eq!(usage.scope.as_ref().expect("scope").conversation_count, 1);
        assert_eq!(usage.totals.requests, 1);
        assert_eq!(usage.totals.input, 1_000);
        assert_totals_match_rows(&usage);
    }

    #[test]
    fn reconciled_proxy_and_ls_pair_counts_once() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

        // Proxy saw the call but had no conversation attribution.
        let mut proxy = make_event("req-proxy", MODEL, None, None, None, 1_000, 900, 100, 0);
        proxy.response_id = Some("resp-shared-1".to_string());
        record(&sink, proxy);

        // The LS collector later reconciles the same response id and stamps the tree.
        let mut ls = make_event(
            "req-ls",
            MODEL,
            Some(CHILD),
            Some(ROOT),
            Some(ROOT),
            1_000,
            900,
            100,
            0,
        );
        ls.response_id = Some("resp-shared-1".to_string());
        ls.source = "ls".to_string();
        ls.telemetry_source = TelemetrySource::Ls;
        record(&sink, ls);

        let usage = query(&usage_dir(&tmp), ROOT);
        assert_eq!(usage.totals.requests, 1, "one call, one row");
        assert_eq!(usage.totals.input, 1_000);
        assert_eq!(usage.totals.output, 100);
        assert_eq!(usage.scope.as_ref().expect("scope").conversation_count, 2);
        assert_totals_match_rows(&usage);
    }

    #[test]
    fn totals_equal_the_sum_of_by_model_rows_across_models_and_subagents() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

        record(
            &sink,
            make_event(
                "req-root-a",
                "model-a",
                Some(ROOT),
                Some(ROOT),
                None,
                1_000,
                500,
                100,
                10,
            ),
        );
        record(
            &sink,
            make_event(
                "req-root-b",
                "model-b",
                Some(ROOT),
                Some(ROOT),
                None,
                2_000,
                1_000,
                200,
                20,
            ),
        );
        // Sub-agent only ever used model-b, plus model-c that the root never touched.
        record(
            &sink,
            make_event(
                "req-sub-b",
                "model-b",
                Some(CHILD),
                Some(ROOT),
                Some(ROOT),
                4_000,
                3_000,
                400,
                40,
            ),
        );
        record(
            &sink,
            make_event(
                "req-sub-c",
                "model-c",
                Some(GRANDCHILD),
                Some(CHILD),
                Some(CHILD),
                8_000,
                7_000,
                800,
                80,
            ),
        );

        let usage = query(&usage_dir(&tmp), ROOT);
        assert_eq!(usage.totals.requests, 4);
        assert_eq!(usage.totals.input, 15_000);
        assert_eq!(usage.totals.cached, 11_500);
        assert_eq!(usage.totals.output, 1_500);
        assert_eq!(usage.totals.reasoning, 150);
        assert_totals_match_rows(&usage);

        // Rows are ordered by input tokens, descending.
        let models: Vec<&str> = usage
            .by_model
            .iter()
            .map(|row| row.model.as_str())
            .collect();
        assert_eq!(models, vec!["model-c", "model-b", "model-a"]);

        let model_b = usage
            .by_model
            .iter()
            .find(|row| row.model == "model-b")
            .expect("model-b row");
        assert_eq!(model_b.requests, 2);
        assert_eq!(model_b.input_tokens, 6_000);
        let sub = model_b.subagent.as_ref().expect("model-b subagent slice");
        assert_eq!(sub.requests, 1);
        assert_eq!(sub.input_tokens, 4_000);

        let model_c = usage
            .by_model
            .iter()
            .find(|row| row.model == "model-c")
            .expect("model-c row");
        assert_eq!(model_c.requests, 1);
        assert_eq!(
            model_c.subagent.as_ref().map(|sub| sub.requests),
            Some(1),
            "sub-agent-only model carries its whole row on the sub-agent slice"
        );

        let model_a = usage
            .by_model
            .iter()
            .find(|row| row.model == "model-a")
            .expect("model-a row");
        assert!(
            model_a.subagent.is_none(),
            "root-only row has no sub-agent slice"
        );

        let expected_ratio = 11_500.0 / 15_000.0;
        assert!(
            (usage.totals.cache_hit_ratio - expected_ratio).abs() < f64::EPSILON,
            "cache hit ratio = cached / input"
        );
    }

    #[test]
    fn cache_hit_ratio_is_clamped_and_zero_input_is_safe() {
        assert_eq!(cache_hit_ratio(0, 0), 0.0);
        assert_eq!(cache_hit_ratio(0, 500), 0.0);
        assert_eq!(cache_hit_ratio(1_000, 250), 0.25);
        assert_eq!(
            cache_hit_ratio(1_000, 5_000),
            1.0,
            "cached > input is clamped, matching the pricing rule"
        );
    }

    #[test]
    fn unknown_conversation_reports_zero_totals_rather_than_failing() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
        record(
            &sink,
            make_event(
                "req-other",
                MODEL,
                Some(UNRELATED),
                Some(UNRELATED),
                None,
                5,
                0,
                1,
                0,
            ),
        );

        let usage = query(&usage_dir(&tmp), ROOT);
        let scope = usage.scope.as_ref().expect("scope");
        assert_eq!(scope.conversation_count, 0);
        assert_eq!(usage.totals, SessionUsageTotals::default());
        assert!(usage.by_model.is_empty());
    }

    #[test]
    fn subagent_focus_rescues_unreachable_rows_without_absorbing_parent_or_siblings() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

        record(
            &sink,
            make_event(
                "req-root",
                MODEL,
                Some(ROOT),
                Some(ROOT),
                None,
                1_000,
                0,
                10,
                0,
            ),
        );
        record(
            &sink,
            make_event(
                "req-child",
                MODEL,
                Some(CHILD),
                Some(ROOT),
                Some(ROOT),
                2_000,
                0,
                20,
                0,
            ),
        );
        record(
            &sink,
            make_event(
                "req-sibling",
                MODEL,
                Some(UNRELATED),
                Some(ROOT),
                Some(ROOT),
                8_000,
                0,
                80,
                0,
            ),
        );
        // A conversation the parent walk cannot place: no row of it names a parent inside
        // the tree, but its calls are attributed to this session by root.
        record(
            &sink,
            make_event(
                "req-orphan",
                MODEL,
                Some("ee35b56b-f458-4a21-a5f2-96f2281ba986"),
                Some(ROOT),
                None,
                4_000,
                0,
                40,
                0,
            ),
        );

        // Focusing the sub-agent keeps its own calls plus the unreachable orphan, and must
        // not absorb the parent conversation or the sibling sub-agent.
        let usage = query(&usage_dir(&tmp), CHILD);
        let scope = usage.scope.as_ref().expect("scope");
        assert_eq!(scope.root_conversation_id.as_str(), ROOT);
        assert!(scope.is_subagent);
        assert_eq!(scope.conversation_count, 1);
        assert_eq!(
            usage.totals.requests, 2,
            "own call + orphan, not parent/sibling"
        );
        assert_eq!(usage.totals.input, 6_000);
        assert_totals_match_rows(&usage);

        // The session-root scope still rescues the same orphan, and only counts it once.
        let root_usage = query(&usage_dir(&tmp), ROOT);
        assert_eq!(
            root_usage.scope.as_ref().expect("scope").conversation_count,
            3
        );
        assert_eq!(root_usage.totals.requests, 4);
        assert_eq!(root_usage.totals.input, 15_000);
        assert_totals_match_rows(&root_usage);
    }

    #[test]
    fn cyclic_parent_pointers_terminate_and_count_each_conversation_once() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

        // A -> B -> A: `UNION` dedups on cid, so the walk stops instead of looping.
        record(
            &sink,
            make_event(
                "req-a",
                MODEL,
                Some(ROOT),
                Some(ROOT),
                Some(CHILD),
                1_000,
                0,
                10,
                0,
            ),
        );
        record(
            &sink,
            make_event(
                "req-b",
                MODEL,
                Some(CHILD),
                Some(ROOT),
                Some(ROOT),
                2_000,
                0,
                20,
                0,
            ),
        );

        let usage = query(&usage_dir(&tmp), ROOT);
        assert_eq!(usage.scope.as_ref().expect("scope").conversation_count, 2);
        assert_eq!(usage.totals.requests, 2);
        assert_eq!(usage.totals.input, 3_000);
        assert_totals_match_rows(&usage);
    }

    fn explain_plan(conn: &Connection, sql: &str, focus: &str, root: &str) -> String {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare explain");
        let details: Vec<String> = stmt
            .query_map(params![focus, root], |row| row.get::<_, String>(3))
            .expect("explain")
            .map(|row| row.expect("plan row"))
            .collect();
        details.join("\n")
    }

    #[test]
    fn both_statements_plan_through_the_parent_conversation_index() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
        record(
            &sink,
            make_event(
                "req-child",
                MODEL,
                Some(CHILD),
                Some(ROOT),
                Some(ROOT),
                1_000,
                0,
                10,
                0,
            ),
        );

        let conn = Connection::open(usage_dir(&tmp).join(USAGE_DB_FILENAME)).expect("open db");
        let statements = [
            (
                "tree size",
                format!("{SESSION_SCOPE_CTES} SELECT COUNT(*) FROM tree"),
            ),
            ("by_model", by_model_sql()),
        ];
        for (label, sql) in statements {
            let plan = explain_plan(&conn, &sql, ROOT, ROOT);
            assert!(
                plan.contains("idx_usage_events_parent_conv"),
                "{label} must plan through the session-tree index. Without it SQLite builds an\n\
                 AUTOMATIC PARTIAL COVERING INDEX per query and a lost index stays invisible.\n\
                 Plan was:\n{plan}"
            );
        }
    }

    #[test]
    fn sums_more_than_four_hundred_descendants() {
        let tmp = TempDir::new().expect("tempdir");
        let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

        let mut events = vec![make_event(
            "req-root",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            None,
            10,
            5,
            1,
            0,
        )];
        for index in 0..420u32 {
            events.push(make_event(
                &format!("req-child-{index}"),
                MODEL,
                Some(&format!("child-{index:04}-conversation")),
                Some(ROOT),
                Some(ROOT),
                1_000,
                900,
                100,
                0,
            ));
        }
        sink.record_batch_checked(&events, None).expect("seed");

        let usage = query(&usage_dir(&tmp), ROOT);
        let scope = usage.scope.as_ref().expect("scope");
        assert_eq!(scope.conversation_count, 421);
        assert_eq!(usage.totals.requests, 421);
        assert_eq!(usage.totals.input, 420_000 + 10);
        assert_eq!(usage.totals.output, 42_000 + 1);
        assert_totals_match_rows(&usage);
    }
}
