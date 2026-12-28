use std::path::PathBuf;

use rusqlite::{Connection, Statement, TransactionBehavior, params};

use super::{SqliteUsageSink, should_invalidate_connection, u64_to_sqlite_i64};
use crate::config::CoreError;
use crate::usage::{
    LsSyncWatermark, ObservedModel, UsageEvent, canonicalize_project_path,
    canonicalize_usage_model_for_provider, normalize_utc_timestamp, sanitize_conversation_id,
    sanitize_model_display_name, sanitize_response_id,
};

const UPSERT_OBSERVED_MODEL_SQL: &str = "
INSERT INTO observed_models (
    provider, model, compaction_limit_tokens, updated_at_utc
) VALUES (?1, ?2, ?3, ?4)
ON CONFLICT(provider, model) DO UPDATE SET
    compaction_limit_tokens = excluded.compaction_limit_tokens,
    updated_at_utc = excluded.updated_at_utc
WHERE observed_models.compaction_limit_tokens IS NOT excluded.compaction_limit_tokens
";

const UPSERT_USAGE_EVENT_SQL: &str = "
INSERT INTO usage_events (
    timestamp_utc, request_id, provider, model,
    input_tokens, output_tokens, cached_tokens, reasoning_tokens,
    latency_ms, source,
    response_id, conversation_id, root_conversation_id, parent_conversation_id,
    cache_write_tokens, ttft_ms, model_display_name, telemetry_source, cascade_step_index,
    project
) VALUES (
    ?1, ?2, ?3, ?4,
    ?5, ?6, ?7, ?8,
    ?9, ?10,
    ?11, ?12, ?13, ?14,
    ?15, ?16, ?17, ?18, ?19,
    ?20
)
ON CONFLICT(request_id) DO NOTHING
ON CONFLICT(response_id) WHERE response_id IS NOT NULL DO UPDATE SET
    conversation_id = CASE
        WHEN usage_events.telemetry_source = 'proxy' AND excluded.telemetry_source = 'ls'
            THEN COALESCE(excluded.conversation_id, usage_events.conversation_id)
        ELSE COALESCE(usage_events.conversation_id, excluded.conversation_id)
    END,
    root_conversation_id = CASE
        WHEN usage_events.telemetry_source = 'proxy' AND excluded.telemetry_source = 'ls'
            THEN COALESCE(excluded.root_conversation_id, usage_events.root_conversation_id)
        WHEN usage_events.telemetry_source IN ('ls', 'reconciled')
            AND excluded.telemetry_source = 'ls'
            AND usage_events.conversation_id IS NOT NULL
            THEN usage_events.root_conversation_id
        ELSE COALESCE(usage_events.root_conversation_id, excluded.root_conversation_id)
    END,
    parent_conversation_id = CASE
        WHEN usage_events.telemetry_source = 'proxy' AND excluded.telemetry_source = 'ls'
            THEN COALESCE(excluded.parent_conversation_id, usage_events.parent_conversation_id)
        WHEN usage_events.telemetry_source IN ('ls', 'reconciled')
            AND excluded.telemetry_source = 'ls'
            AND usage_events.conversation_id IS NOT NULL
            THEN usage_events.parent_conversation_id
        ELSE COALESCE(usage_events.parent_conversation_id, excluded.parent_conversation_id)
    END,
    cascade_step_index = CASE
        WHEN usage_events.telemetry_source = 'proxy' AND excluded.telemetry_source = 'ls'
            THEN COALESCE(excluded.cascade_step_index, usage_events.cascade_step_index)
        WHEN usage_events.telemetry_source IN ('ls', 'reconciled')
            AND excluded.telemetry_source = 'ls'
            AND usage_events.conversation_id IS NOT NULL
            THEN usage_events.cascade_step_index
        ELSE COALESCE(usage_events.cascade_step_index, excluded.cascade_step_index)
    END,
    project = CASE
        WHEN usage_events.project LIKE 'agy:%'
            THEN usage_events.project
        WHEN excluded.project LIKE 'agy:%'
            THEN excluded.project
        WHEN (
            usage_events.project LIKE '%/.gemini/antigravity/worktrees/%'
            OR usage_events.project LIKE '%/.gemini/antigravity-cli/worktrees/%'
        )
            AND excluded.project IS NOT NULL
            AND excluded.project NOT LIKE '%/.gemini/antigravity/worktrees/%'
            AND excluded.project NOT LIKE '%/.gemini/antigravity-cli/worktrees/%'
            THEN excluded.project
        WHEN usage_events.telemetry_source = 'proxy' AND excluded.telemetry_source = 'ls'
            THEN CASE
                WHEN usage_events.project IS NOT NULL
                    AND usage_events.project NOT LIKE '%/.gemini/antigravity/worktrees/%'
                    AND usage_events.project NOT LIKE '%/.gemini/antigravity-cli/worktrees/%'
                    AND (
                        excluded.project LIKE '%/.gemini/antigravity/worktrees/%'
                        OR excluded.project LIKE '%/.gemini/antigravity-cli/worktrees/%'
                    )
                    THEN usage_events.project
                ELSE COALESCE(excluded.project, usage_events.project)
            END
        WHEN usage_events.telemetry_source IN ('ls', 'reconciled')
            AND excluded.telemetry_source = 'ls'
            AND usage_events.project IS NOT NULL
            THEN usage_events.project
        ELSE COALESCE(usage_events.project, excluded.project)
    END,
    source = CASE
        WHEN usage_events.telemetry_source = 'ls' AND excluded.telemetry_source = 'proxy'
            THEN excluded.source
        ELSE usage_events.source
    END,
    provider = CASE
        WHEN usage_events.telemetry_source = 'ls' AND excluded.telemetry_source = 'proxy'
            THEN excluded.provider
        ELSE usage_events.provider
    END,
    model = CASE
        WHEN (
            usage_events.model = ''
            OR usage_events.model = 'unknown'
            OR usage_events.model = 'antigravity-builtin'
            OR usage_events.model LIKE 'MODEL_PLACEHOLDER_%'
            OR (usage_events.model != '' AND usage_events.model NOT GLOB '*[^0-9]*')
            OR usage_events.model LIKE '% %'
        ) AND (
            excluded.model != ''
            AND excluded.model != 'unknown'
            AND excluded.model != 'antigravity-builtin'
            AND excluded.model NOT LIKE 'MODEL_PLACEHOLDER_%'
            AND excluded.model GLOB '*[^0-9]*'
            AND excluded.model NOT LIKE '% %'
        )
            THEN excluded.model
        WHEN usage_events.telemetry_source = 'ls'
            AND excluded.telemetry_source = 'proxy'
            AND excluded.model != ''
            AND excluded.model != 'unknown'
            AND excluded.model != 'antigravity-builtin'
            AND excluded.model NOT LIKE 'MODEL_PLACEHOLDER_%'
            AND excluded.model GLOB '*[^0-9]*'
            AND excluded.model NOT LIKE '% %'
            THEN excluded.model
        ELSE usage_events.model
    END,
    latency_ms = CASE
        WHEN usage_events.telemetry_source = 'ls' AND excluded.telemetry_source = 'proxy' AND excluded.latency_ms > 0
            THEN excluded.latency_ms
        WHEN usage_events.latency_ms = 0 AND excluded.latency_ms > 0
            THEN excluded.latency_ms
        ELSE usage_events.latency_ms
    END,
    ttft_ms = COALESCE(usage_events.ttft_ms, excluded.ttft_ms),
    model_display_name = COALESCE(usage_events.model_display_name, excluded.model_display_name),
    cache_write_tokens = MAX(usage_events.cache_write_tokens, excluded.cache_write_tokens),
    telemetry_source = CASE
        WHEN usage_events.telemetry_source != excluded.telemetry_source
            THEN 'reconciled'
        ELSE usage_events.telemetry_source
    END
WHERE
    NOT (usage_events.telemetry_source IN ('ls', 'reconciled') AND excluded.telemetry_source = 'ls')
    OR usage_events.conversation_id IS NULL
    OR usage_events.ttft_ms IS NULL
    OR usage_events.model_display_name IS NULL
    OR excluded.cache_write_tokens > usage_events.cache_write_tokens
    OR (
        (
            usage_events.model = ''
            OR usage_events.model = 'unknown'
            OR usage_events.model = 'antigravity-builtin'
            OR usage_events.model LIKE 'MODEL_PLACEHOLDER_%'
            OR (usage_events.model != '' AND usage_events.model NOT GLOB '*[^0-9]*')
            OR usage_events.model LIKE '% %'
        ) AND (
            excluded.model != ''
            AND excluded.model != 'unknown'
            AND excluded.model != 'antigravity-builtin'
            AND excluded.model NOT LIKE 'MODEL_PLACEHOLDER_%'
            AND excluded.model GLOB '*[^0-9]*'
            AND excluded.model NOT LIKE '% %'
        )
    )
    OR (usage_events.project IS NULL AND excluded.project IS NOT NULL)
    OR (
        usage_events.project NOT LIKE 'agy:%'
        AND excluded.project LIKE 'agy:%'
    )
    OR (
        (
            usage_events.project LIKE '%/.gemini/antigravity/worktrees/%'
            OR usage_events.project LIKE '%/.gemini/antigravity-cli/worktrees/%'
        )
        AND excluded.project IS NOT NULL
        AND excluded.project NOT LIKE '%/.gemini/antigravity/worktrees/%'
        AND excluded.project NOT LIKE '%/.gemini/antigravity-cli/worktrees/%'
    )
";

const UPSERT_WATERMARK_SQL: &str = "
INSERT INTO ls_sync_watermarks (
    cascade_id, trajectory_id, step_offset, last_modified_utc, updated_at_utc
) VALUES (?1, ?2, ?3, ?4, ?5)
ON CONFLICT(cascade_id) DO UPDATE SET
    step_offset = CASE
        WHEN ls_sync_watermarks.trajectory_id = excluded.trajectory_id
            THEN MAX(ls_sync_watermarks.step_offset, excluded.step_offset)
        ELSE excluded.step_offset
    END,
    trajectory_id = excluded.trajectory_id,
    last_modified_utc = MAX(ls_sync_watermarks.last_modified_utc, excluded.last_modified_utc),
    updated_at_utc = excluded.updated_at_utc
";

fn execute_upsert_usage_event(
    stmt: &mut Statement<'_>,
    event: &UsageEvent,
) -> rusqlite::Result<usize> {
    let timestamp_utc = normalize_utc_timestamp(&event.timestamp_utc)
        .unwrap_or_else(|| event.timestamp_utc.clone());
    let response_id = event.response_id.as_deref().and_then(sanitize_response_id);
    let conversation_id = event
        .conversation_id
        .as_deref()
        .and_then(sanitize_conversation_id);
    let root_conversation_id = event
        .root_conversation_id
        .as_deref()
        .and_then(sanitize_conversation_id);
    let parent_conversation_id = event
        .parent_conversation_id
        .as_deref()
        .and_then(sanitize_conversation_id);
    let model_display_name = event
        .model_display_name
        .as_deref()
        .and_then(sanitize_model_display_name);
    let model = canonicalize_usage_model_for_provider(&event.provider, &event.model);
    let project = event.project.as_deref().and_then(canonicalize_project_path);
    let ttft_ms = event.ttft_ms.map(u64_to_sqlite_i64);
    let cascade_step_index = event.cascade_step_index.map(i64::from);

    stmt.execute(params![
        timestamp_utc,
        &event.request_id,
        &event.provider,
        model,
        u64_to_sqlite_i64(event.input_tokens),
        u64_to_sqlite_i64(event.output_tokens),
        u64_to_sqlite_i64(event.cached_tokens),
        u64_to_sqlite_i64(event.reasoning_tokens),
        u64_to_sqlite_i64(event.latency_ms),
        &event.source,
        response_id,
        conversation_id,
        root_conversation_id,
        parent_conversation_id,
        u64_to_sqlite_i64(event.cache_write_tokens),
        ttft_ms,
        model_display_name,
        event.telemetry_source.as_str(),
        cascade_step_index,
        project,
    ])
}

fn execute_upsert_watermark(
    conn: &Connection,
    watermark: &LsSyncWatermark,
) -> rusqlite::Result<usize> {
    let last_modified_utc = normalize_utc_timestamp(&watermark.last_modified_utc)
        .unwrap_or_else(|| watermark.last_modified_utc.clone());
    let updated_at_utc = normalize_utc_timestamp(&watermark.updated_at_utc)
        .unwrap_or_else(|| watermark.updated_at_utc.clone());
    conn.execute(
        UPSERT_WATERMARK_SQL,
        params![
            &watermark.cascade_id,
            &watermark.trajectory_id,
            i64::from(watermark.step_offset),
            last_modified_utc,
            updated_at_utc,
        ],
    )
}

impl SqliteUsageSink {
    /// Upserts a batch of usage events and an optional LS sync watermark inside a single
    /// `BEGIN IMMEDIATE` transaction, returning the total number of event rows inserted or updated.
    pub fn record_batch_checked(
        &self,
        events: &[UsageEvent],
        watermark: Option<&LsSyncWatermark>,
    ) -> Result<usize, CoreError> {
        if events.is_empty() && watermark.is_none() {
            return Ok(0);
        }

        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if conn_guard.is_none() {
            *conn_guard = Some(self.open_rw_connection()?);
        }

        let tx_res: rusqlite::Result<usize> = {
            let conn = conn_guard
                .as_mut()
                .expect("connection initialized immediately above");
            (|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut affected = 0usize;
                if !events.is_empty() {
                    let mut stmt = tx.prepare(UPSERT_USAGE_EVENT_SQL)?;
                    for event in events {
                        affected =
                            affected.saturating_add(execute_upsert_usage_event(&mut stmt, event)?);
                    }
                }
                if let Some(wm) = watermark {
                    let _ = execute_upsert_watermark(&tx, wm)?;
                }
                tx.commit()?;
                Ok(affected)
            })()
        };

        let affected = match tx_res {
            Ok(count) => count,
            Err(err) => {
                if should_invalidate_connection(&err) {
                    *conn_guard = None;
                }
                return Err(self.db_error(err));
            }
        };

        if let Err(err) = self.tighten_sqlite_file_permissions(true) {
            *conn_guard = None;
            return Err(err);
        }

        Ok(affected)
    }

    pub fn record_checked(&self, event: &UsageEvent) -> Result<PathBuf, CoreError> {
        let _ = self.record_batch_checked(std::slice::from_ref(event), None)?;
        Ok(self.db_path.clone())
    }

    pub fn upsert_watermark(&self, watermark: &LsSyncWatermark) -> Result<(), CoreError> {
        let _ = self.record_batch_checked(&[], Some(watermark))?;
        Ok(())
    }

    /// Inserts or updates an `observed_models` row only when the `(provider, model)` entry is
    /// new or its `compaction_limit_tokens` value changed (NULL-safe `IS NOT` comparison).
    ///
    /// Returns `Ok(true)` if a row was inserted or updated, `Ok(false)` if unchanged (no-op).
    /// Rejects `compaction_limit_tokens == Some(0)` via SQLite CHECK constraint without
    /// invalidating the cached connection.
    pub fn upsert_observed_model(&self, observed: &ObservedModel) -> Result<bool, CoreError> {
        let updated_at = normalize_utc_timestamp(&observed.updated_at_utc)
            .unwrap_or_else(|| observed.updated_at_utc.clone());
        let model = canonicalize_usage_model_for_provider(&observed.provider, &observed.model);
        let compaction_limit = observed.compaction_limit_tokens.map(u64_to_sqlite_i64);

        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if conn_guard.is_none() {
            *conn_guard = Some(self.open_rw_connection()?);
        }

        let tx_res: rusqlite::Result<usize> = {
            let conn = conn_guard
                .as_mut()
                .expect("connection initialized immediately above");
            (|| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let affected = tx.execute(
                    UPSERT_OBSERVED_MODEL_SQL,
                    params![observed.provider, model, compaction_limit, updated_at,],
                )?;
                tx.commit()?;
                Ok(affected)
            })()
        };

        let affected = match tx_res {
            Ok(count) => count,
            Err(err) => {
                if should_invalidate_connection(&err) {
                    *conn_guard = None;
                }
                return Err(self.db_error(err));
            }
        };

        if let Err(err) = self.tighten_sqlite_file_permissions(true) {
            *conn_guard = None;
            return Err(err);
        }

        Ok(affected > 0)
    }
}
