//! Exact per-conversation ("session") usage totals read straight from `usage.db`.
//!
//! The Monitor's live fold can only see the calls its own process collected, so its
//! numbers drift from the log (see `docs/design/usage-accounting.md`).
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

use super::session_types::*;
use super::sqlite::{
    SQLITE_BUSY_TIMEOUT_MS, check_schema_version, db_error, read_user_version_with_busy_retry,
    sqlite_i64_to_u64, validate_sqlite_paths,
};
use super::{
    USAGE_DB_FILENAME, canonicalize_usage_model_for_provider, is_custom_provider_key,
    sanitize_conversation_id,
};
use crate::config::CoreError;
use crate::fs_safe;
use crate::protocol::{ModelSessionStats, SubagentModelStats};

/// Upper bound on ancestor hops when resolving a conversation's session root. The
/// visited-set below already makes cycles terminate; this only bounds the query count.
const MAX_ANCESTOR_HOPS: usize = 64;

/// Recursive descendant walk that defines session membership.
///
/// Membership is a **conversation set resolved from parent edges**, never a row's own
/// attribution: `root_conversation_id` is a derivation the writer gets wrong at depth >= 2
/// (on the reporting user's log, 210 of 235 depth-2 conversations carry a root that is not
/// the true root), while `parent_conversation_id` is a fact about the child, written from
/// the child's own summary and correct regardless of ingestion order.
///
/// The anchor is guarded by `EXISTS` so a conversation the log has never heard of yields an
/// empty tree (and `conversation_count == 0`) rather than a phantom single-element tree,
/// and so a conversation that only appears as someone's parent — a root whose own calls
/// were never recorded — still owns the conversations beneath it. `UNION` (not
/// `UNION ALL`) deduplicates, so a cyclic parent pointer terminates too.
const SESSION_TREE_CTE: &str = "\
WITH RECURSIVE tree(cid) AS (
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
)";

/// Lifetime session usage for `conversation_id` in the usage log under `usage_dir`.
///
/// Three outcomes, and the caller renders a different thing for each:
///
/// * A **missing directory, missing log, empty log or pre-v2 schema** is a normal answer:
///   [`SessionUsage::no_calls_at`], i.e. `Some` with zero totals and `scope` naming the
///   conversation. A fresh install reports "no calls yet", never "unavailable".
/// * A conversation id that does not sanitize is `None` at the scope level — there is no
///   conversation to report.
/// * An **`Err`** means the log exists and could not be read: a `-shm` sidecar lost to a
///   crashed writer, a corrupt file, a rejected symlink, a future schema version. Callers
///   must treat it as "usage log unavailable · partial"; only a returned value carries
///   numbers.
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
    // A missing log is "no calls yet", not "unavailable": a fresh install has no
    // `usage.db` and must not be told its log is broken. `None`/`Err` stay for a log that
    // exists and cannot be read.
    let no_calls = || SessionUsage::no_calls_at(&conversation_id, now);

    if fs_safe::inspect_existing_dir(usage_dir)?.is_none() {
        return Ok(no_calls());
    }

    let db_path = usage_dir.join(USAGE_DB_FILENAME);
    if validate_sqlite_paths(&db_path)?.is_none() {
        return Ok(no_calls());
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn =
        Connection::open_with_flags(&db_path, flags).map_err(|err| db_error(&db_path, err))?;
    conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
        .map_err(|err| db_error(&db_path, err))?;

    let version = read_user_version_with_busy_retry(&db_path, &conn)?;
    check_schema_version(&db_path, version)?;
    // conversation_id / root / parent columns arrive in schema v2; a v1 log can hold rows
    // but none of them can be attributed to a conversation.
    if version < 2 {
        return Ok(no_calls());
    }

    // `is_subagent` is derived from the resolved root, the same fact the row-level split
    // uses, so scope and rows can never contradict each other.
    // One deferred read transaction for the whole snapshot: the tree size, the rows and
    // the newest timestamp must describe the same instant, or a row landing between them
    // makes `totals` and `last_persisted_at_utc` disagree with `by_model`.
    let tx = conn
        .unchecked_transaction()
        .map_err(|err| db_error(&db_path, err))?;

    let root_conversation_id = resolve_root_conversation_id(&db_path, &tx, &conversation_id)?;
    let is_subagent = root_conversation_id != conversation_id;

    let conversation_count = query_tree_size(&db_path, &tx, &conversation_id)?;
    let include_cache_write = version >= 2;
    let (mut by_model, last_persisted_at_utc) =
        query_by_model(&db_path, &tx, &conversation_id, include_cache_write)?;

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
        totals.cache_write = totals.cache_write.saturating_add(row.cache_write_tokens);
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
        last_persisted_at_utc,
    })
}

/// Orders two `timestamp_utc` values as instants.
///
/// Lexical order is correct at second granularity (`YYYY-MM-DDTHH:MM:SSZ`), but fails inside
/// one second when the precision differs — `…:00.250Z` sorts before `…:00Z`. Parse when the
/// values are well-formed and fall back to the lexical order when they are not.
fn is_newer_utc(candidate: &str, current: &str) -> bool {
    match (
        DateTime::parse_from_rfc3339(candidate),
        DateTime::parse_from_rfc3339(current),
    ) {
        (Ok(candidate), Ok(current)) => candidate > current,
        _ => candidate > current,
    }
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
    let sql = format!("{SESSION_TREE_CTE} SELECT COUNT(*) FROM tree");
    let count: i64 = conn
        .query_row(&sql, params![conversation_id], |row| row.get(0))
        .map_err(|err| db_error(db_path, err))?;
    Ok(sqlite_i64_to_u64(count))
}

/// `by_model` rollup for the whole tree, grouped by `(provider, source, model)`.
///
/// Membership is exactly `conversation_id IN (tree)` — one branch, one index-driven set.
/// A row whose own attribution names the session but whose conversation the walk cannot
/// reach used to be rescued by a second branch (`root_conversation_id = ?2 AND …`). It was
/// measured to match **zero** rows on a 31k-row live log, and it cannot fire by
/// construction: a proxy row carries no root, the LS collector always writes a conversation
/// id, and the reconciler only ever fills attribution columns. It also cost 78-85 ms per
/// query on a 100k-row log (against 0.11 ms for the tree alone), because it seeks
/// `idx_usage_events_root_conv_ts` for every row of the session. Deleted.
///
/// Doing this in SQL rather than with chunked `IN (?, ?, …)` parameter lists means there is
/// no parameter-count ceiling, no multi-statement torn read, and no dedup bookkeeping.
///
/// The sub-agent marker is derived per group: in-scope rows always carry a conversation id,
/// so "not the focused conversation" is exactly the sub-agent slice.
fn by_model_sql(include_cache_write: bool) -> String {
    let cache_write_expr = if include_cache_write {
        "COALESCE(SUM(cache_write_tokens), 0)"
    } else {
        "0"
    };
    format!(
        "{SESSION_TREE_CTE}
         SELECT provider,
                source,
                model,
                CASE WHEN conversation_id = ?1 THEN 0 ELSE 1 END AS is_subagent,
                COUNT(*),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(cached_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(reasoning_tokens), 0),
                COALESCE(SUM(latency_ms), 0),
                MAX(model_display_name),
                MAX(timestamp_utc),
                {cache_write_expr}
           FROM usage_events
          WHERE conversation_id IN (SELECT cid FROM tree)
          GROUP BY provider, source, model, is_subagent"
    )
}

fn query_by_model(
    db_path: &Path,
    conn: &Connection,
    conversation_id: &str,
    include_cache_write: bool,
) -> Result<(Vec<SessionUsageRow>, Option<String>), CoreError> {
    let sql = by_model_sql(include_cache_write);

    let mut stmt = conn.prepare(&sql).map_err(|err| db_error(db_path, err))?;
    let rows = stmt
        .query_map(params![conversation_id], |row| {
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
                    cache_write_tokens: sqlite_i64_to_u64(row.get(12)?),
                    output_tokens: sqlite_i64_to_u64(row.get(7)?),
                    reasoning_tokens: sqlite_i64_to_u64(row.get(8)?),
                    total_latency_ms: sqlite_i64_to_u64(row.get(9)?),
                    subagent: None,
                },
                is_subagent,
                row.get::<_, Option<String>>(11)?,
            ))
        })
        .map_err(|err| db_error(db_path, err))?;

    let mut folded: BTreeMap<(String, String, String), ModelSessionStats> = BTreeMap::new();
    let mut last_persisted_at_utc: Option<String> = None;
    for row in rows {
        let (mut row, is_subagent, newest_utc) = row.map_err(|err| db_error(db_path, err))?;
        if row.provider == "opencode-go" || is_custom_provider_key(&row.provider) {
            row.model = canonicalize_usage_model_for_provider(&row.provider, &row.model);
        }
        if let Some(newest) = newest_utc
            && last_persisted_at_utc
                .as_deref()
                .is_none_or(|current: &str| is_newer_utc(&newest, current))
        {
            last_persisted_at_utc = Some(newest);
        }
        let key = (row.provider.clone(), row.source.clone(), row.model.clone());
        let entry = folded.entry(key).or_insert_with(|| ModelSessionStats {
            provider: row.provider.clone(),
            source: row.source.clone(),
            model: row.model.clone(),
            model_display_name: None,
            requests: 0,
            input_tokens: 0,
            cached_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            total_latency_ms: 0,
            subagent: None,
        });

        entry.requests = entry.requests.saturating_add(row.requests);
        entry.input_tokens = entry.input_tokens.saturating_add(row.input_tokens);
        entry.cached_tokens = entry.cached_tokens.saturating_add(row.cached_tokens);
        entry.cache_write_tokens = entry
            .cache_write_tokens
            .saturating_add(row.cache_write_tokens);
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
            sub.cache_write_tokens = sub
                .cache_write_tokens
                .saturating_add(row.cache_write_tokens);
            sub.output_tokens = sub.output_tokens.saturating_add(row.output_tokens);
            sub.reasoning_tokens = sub.reasoning_tokens.saturating_add(row.reasoning_tokens);
        }
    }

    Ok((folded.into_values().collect(), last_persisted_at_utc))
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
mod tests;
