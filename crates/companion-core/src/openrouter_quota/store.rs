use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};

use super::{
    OPENROUTER_QUOTA_DB_FILENAME, OPENROUTER_QUOTA_DB_SCHEMA_VERSION, OpenRouterCallCostRecord,
    OpenRouterCallCostTotals, OpenRouterKeyStatusRecord, OpenRouterModelPriceRecord,
};
use crate::config::CoreError;
use crate::fs_safe::{self, FsError, OpenRegularMode};
use crate::usage::normalize_utc_timestamp;
use crate::usage::sqlite::{db_error, validate_sqlite_paths};

const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);
const SQLITE_INIT_BUSY_RETRIES: u32 = 16;
const MAX_ERROR_CHARS: usize = 256;

const SCHEMA_V1_DDL: &str = "
CREATE TABLE IF NOT EXISTS openrouter_key_status (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    label TEXT,
    limit_usd REAL CHECK (limit_usd IS NULL OR limit_usd >= 0),
    limit_remaining_usd REAL CHECK (limit_remaining_usd IS NULL OR limit_remaining_usd >= 0),
    limit_reset TEXT,
    include_byok_in_limit INTEGER NOT NULL CHECK (include_byok_in_limit IN (0, 1)),
    usage_usd REAL NOT NULL CHECK (usage_usd >= 0),
    usage_daily_usd REAL NOT NULL CHECK (usage_daily_usd >= 0),
    usage_weekly_usd REAL NOT NULL CHECK (usage_weekly_usd >= 0),
    usage_monthly_usd REAL NOT NULL CHECK (usage_monthly_usd >= 0),
    byok_usage_usd REAL NOT NULL CHECK (byok_usage_usd >= 0),
    byok_usage_daily_usd REAL NOT NULL CHECK (byok_usage_daily_usd >= 0),
    byok_usage_weekly_usd REAL NOT NULL CHECK (byok_usage_weekly_usd >= 0),
    byok_usage_monthly_usd REAL NOT NULL CHECK (byok_usage_monthly_usd >= 0),
    is_free_tier INTEGER NOT NULL CHECK (is_free_tier IN (0, 1)),
    rate_limit_requests INTEGER CHECK (rate_limit_requests IS NULL OR rate_limit_requests >= 0),
    rate_limit_interval TEXT,
    free_model_daily_requests INTEGER CHECK (free_model_daily_requests IS NULL OR free_model_daily_requests >= 0),
    fetched_at_ms INTEGER NOT NULL CHECK (fetched_at_ms >= 0),
    next_allowed_poll_at_ms INTEGER NOT NULL CHECK (next_allowed_poll_at_ms >= 0),
    last_error TEXT
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS openrouter_model_prices (
    model_id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    context_length INTEGER CHECK (context_length IS NULL OR context_length >= 0),
    max_output_tokens INTEGER CHECK (max_output_tokens IS NULL OR max_output_tokens >= 0),
    prompt_usd_per_token REAL CHECK (prompt_usd_per_token IS NULL OR prompt_usd_per_token >= 0),
    completion_usd_per_token REAL CHECK (completion_usd_per_token IS NULL OR completion_usd_per_token >= 0),
    cache_read_usd_per_token REAL CHECK (cache_read_usd_per_token IS NULL OR cache_read_usd_per_token >= 0),
    cache_write_usd_per_token REAL CHECK (cache_write_usd_per_token IS NULL OR cache_write_usd_per_token >= 0),
    request_usd REAL CHECK (request_usd IS NULL OR request_usd >= 0),
    image_usd REAL CHECK (image_usd IS NULL OR image_usd >= 0),
    supports_reasoning INTEGER NOT NULL CHECK (supports_reasoning IN (0, 1)),
    supports_vision INTEGER NOT NULL CHECK (supports_vision IN (0, 1)),
    supports_tools INTEGER NOT NULL CHECK (supports_tools IN (0, 1)),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT, WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS openrouter_call_costs (
    response_id TEXT PRIMARY KEY,
    timestamp_utc TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_tokens INTEGER NOT NULL CHECK (prompt_tokens >= 0),
    completion_tokens INTEGER NOT NULL CHECK (completion_tokens >= 0),
    cached_tokens INTEGER NOT NULL CHECK (cached_tokens >= 0),
    cache_write_tokens INTEGER NOT NULL CHECK (cache_write_tokens >= 0),
    reasoning_tokens INTEGER NOT NULL CHECK (reasoning_tokens >= 0),
    cost_usd REAL CHECK (cost_usd IS NULL OR cost_usd >= 0),
    upstream_inference_cost_usd REAL CHECK (upstream_inference_cost_usd IS NULL OR upstream_inference_cost_usd >= 0),
    is_byok INTEGER NOT NULL CHECK (is_byok IN (0, 1))
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS idx_openrouter_call_costs_ts
    ON openrouter_call_costs (timestamp_utc);
";

const UPSERT_KEY_STATUS_SQL: &str = "
INSERT INTO openrouter_key_status (
    id, label, limit_usd, limit_remaining_usd, limit_reset, include_byok_in_limit,
    usage_usd, usage_daily_usd, usage_weekly_usd, usage_monthly_usd,
    byok_usage_usd, byok_usage_daily_usd, byok_usage_weekly_usd, byok_usage_monthly_usd,
    is_free_tier, rate_limit_requests, rate_limit_interval, free_model_daily_requests,
    fetched_at_ms, next_allowed_poll_at_ms, last_error
)
VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
ON CONFLICT (id) DO UPDATE SET
    label = excluded.label,
    limit_usd = excluded.limit_usd,
    limit_remaining_usd = excluded.limit_remaining_usd,
    limit_reset = excluded.limit_reset,
    include_byok_in_limit = excluded.include_byok_in_limit,
    usage_usd = excluded.usage_usd,
    usage_daily_usd = excluded.usage_daily_usd,
    usage_weekly_usd = excluded.usage_weekly_usd,
    usage_monthly_usd = excluded.usage_monthly_usd,
    byok_usage_usd = excluded.byok_usage_usd,
    byok_usage_daily_usd = excluded.byok_usage_daily_usd,
    byok_usage_weekly_usd = excluded.byok_usage_weekly_usd,
    byok_usage_monthly_usd = excluded.byok_usage_monthly_usd,
    is_free_tier = excluded.is_free_tier,
    rate_limit_requests = excluded.rate_limit_requests,
    rate_limit_interval = excluded.rate_limit_interval,
    free_model_daily_requests = excluded.free_model_daily_requests,
    fetched_at_ms = excluded.fetched_at_ms,
    next_allowed_poll_at_ms = excluded.next_allowed_poll_at_ms,
    last_error = excluded.last_error
WHERE excluded.fetched_at_ms >= openrouter_key_status.fetched_at_ms
";

const UPSERT_POLL_ERROR_SQL: &str = "
INSERT INTO openrouter_key_status (
    id, include_byok_in_limit,
    usage_usd, usage_daily_usd, usage_weekly_usd, usage_monthly_usd,
    byok_usage_usd, byok_usage_daily_usd, byok_usage_weekly_usd, byok_usage_monthly_usd,
    is_free_tier, fetched_at_ms, next_allowed_poll_at_ms, last_error
)
VALUES (1, 0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0, 0, ?1, ?2)
ON CONFLICT (id) DO UPDATE SET
    next_allowed_poll_at_ms = MAX(openrouter_key_status.next_allowed_poll_at_ms, excluded.next_allowed_poll_at_ms),
    last_error = excluded.last_error
";

const UPSERT_MODEL_PRICE_SQL: &str = "
INSERT INTO openrouter_model_prices (
    model_id, display_name, context_length, max_output_tokens,
    prompt_usd_per_token, completion_usd_per_token,
    cache_read_usd_per_token, cache_write_usd_per_token,
    request_usd, image_usd,
    supports_reasoning, supports_vision, supports_tools, updated_at_ms
)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
ON CONFLICT (model_id) DO UPDATE SET
    display_name = excluded.display_name,
    context_length = excluded.context_length,
    max_output_tokens = excluded.max_output_tokens,
    prompt_usd_per_token = excluded.prompt_usd_per_token,
    completion_usd_per_token = excluded.completion_usd_per_token,
    cache_read_usd_per_token = excluded.cache_read_usd_per_token,
    cache_write_usd_per_token = excluded.cache_write_usd_per_token,
    request_usd = excluded.request_usd,
    image_usd = excluded.image_usd,
    supports_reasoning = excluded.supports_reasoning,
    supports_vision = excluded.supports_vision,
    supports_tools = excluded.supports_tools,
    updated_at_ms = excluded.updated_at_ms
";

const INSERT_CALL_COST_SQL: &str = "
INSERT INTO openrouter_call_costs (
    response_id, timestamp_utc, model,
    prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens, reasoning_tokens,
    cost_usd, upstream_inference_cost_usd, is_byok
)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
ON CONFLICT (response_id) DO UPDATE SET
    timestamp_utc = excluded.timestamp_utc,
    model = excluded.model,
    prompt_tokens = excluded.prompt_tokens,
    completion_tokens = excluded.completion_tokens,
    cached_tokens = excluded.cached_tokens,
    cache_write_tokens = excluded.cache_write_tokens,
    reasoning_tokens = excluded.reasoning_tokens,
    cost_usd = excluded.cost_usd,
    upstream_inference_cost_usd = excluded.upstream_inference_cost_usd,
    is_byok = excluded.is_byok
";

/// Sibling `0600` SQLite store (`openrouter-quota.db`) beside `usage.db` (`v4`) holding:
/// 1. `openrouter_key_status` (`/api/v1/key` snapshots + poll cooldowns)
/// 2. `openrouter_model_prices` (`/api/v1/models` per-token rates + capabilities)
/// 3. `openrouter_call_costs` (exact per-call USD spend keyed by `response_id`)
///
/// Reads are strictly lazy and never create `usage_dir` or `openrouter-quota.db`.
#[derive(Debug, Clone)]
pub struct OpenRouterQuotaStore {
    usage_dir: PathBuf,
    db_path: PathBuf,
}

impl OpenRouterQuotaStore {
    pub fn new(usage_dir: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let usage_dir = usage_dir.into();
        fs_safe::inspect_existing_dir(&usage_dir)?;
        let db_path = usage_dir.join(OPENROUTER_QUOTA_DB_FILENAME);
        Ok(Self { usage_dir, db_path })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn upsert_key_status(&self, record: &OpenRouterKeyStatusRecord) -> Result<(), CoreError> {
        let fetched_at_i64 = u64_to_i64(&self.db_path, record.fetched_at_ms, "fetched_at_ms")?;
        let next_poll_i64 = u64_to_i64(
            &self.db_path,
            record.next_allowed_poll_at_ms,
            "next_allowed_poll_at_ms",
        )?;
        let rate_limit_requests = record
            .rate_limit_requests
            .map(|v| u64_to_i64(&self.db_path, v, "rate_limit_requests"))
            .transpose()?;
        let free_daily = record
            .free_model_daily_requests
            .map(|v| u64_to_i64(&self.db_path, v, "free_model_daily_requests"))
            .transpose()?;
        let sanitized_error = record.last_error.as_deref().map(sanitize_error_message);

        let mut conn = self.open_or_init_rw()?;
        let err = |e| db_error(&self.db_path, e);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        ensure_schema(&self.db_path, &tx)?;
        tx.execute(
            UPSERT_KEY_STATUS_SQL,
            params![
                record.label.as_deref(),
                sanitize_opt_f64(record.limit_usd),
                sanitize_opt_f64(record.limit_remaining_usd),
                record.limit_reset.as_deref(),
                i64::from(record.include_byok_in_limit),
                sanitize_f64(record.usage_usd),
                sanitize_f64(record.usage_daily_usd),
                sanitize_f64(record.usage_weekly_usd),
                sanitize_f64(record.usage_monthly_usd),
                sanitize_f64(record.byok_usage_usd),
                sanitize_f64(record.byok_usage_daily_usd),
                sanitize_f64(record.byok_usage_weekly_usd),
                sanitize_f64(record.byok_usage_monthly_usd),
                i64::from(record.is_free_tier),
                rate_limit_requests,
                record.rate_limit_interval.as_deref(),
                free_daily,
                fetched_at_i64,
                next_poll_i64,
                sanitized_error.as_deref(),
            ],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(())
    }

    pub fn load_key_status(&self) -> Result<Option<OpenRouterKeyStatusRecord>, CoreError> {
        let Some(conn) = self.open_ro_if_exists()? else {
            return Ok(None);
        };
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(None);
        }
        let result = conn
            .query_row(
                "SELECT
                    label, limit_usd, limit_remaining_usd, limit_reset, include_byok_in_limit,
                    usage_usd, usage_daily_usd, usage_weekly_usd, usage_monthly_usd,
                    byok_usage_usd, byok_usage_daily_usd, byok_usage_weekly_usd, byok_usage_monthly_usd,
                    is_free_tier, rate_limit_requests, rate_limit_interval, free_model_daily_requests,
                    fetched_at_ms, next_allowed_poll_at_ms, last_error
                 FROM openrouter_key_status
                 WHERE id = 1",
                [],
                |row| {
                    Ok(OpenRouterKeyStatusRecord {
                        label: row.get(0)?,
                        limit_usd: sanitize_opt_f64(row.get(1)?),
                        limit_remaining_usd: sanitize_opt_f64(row.get(2)?),
                        limit_reset: row.get(3)?,
                        include_byok_in_limit: row.get::<_, i64>(4)? != 0,
                        usage_usd: sanitize_f64(row.get(5)?),
                        usage_daily_usd: sanitize_f64(row.get(6)?),
                        usage_weekly_usd: sanitize_f64(row.get(7)?),
                        usage_monthly_usd: sanitize_f64(row.get(8)?),
                        byok_usage_usd: sanitize_f64(row.get(9)?),
                        byok_usage_daily_usd: sanitize_f64(row.get(10)?),
                        byok_usage_weekly_usd: sanitize_f64(row.get(11)?),
                        byok_usage_monthly_usd: sanitize_f64(row.get(12)?),
                        is_free_tier: row.get::<_, i64>(13)? != 0,
                        rate_limit_requests: row
                            .get::<_, Option<i64>>(14)?
                            .and_then(|v| u64::try_from(v).ok()),
                        rate_limit_interval: row.get(15)?,
                        free_model_daily_requests: row
                            .get::<_, Option<i64>>(16)?
                            .and_then(|v| u64::try_from(v).ok()),
                        fetched_at_ms: u64::try_from(row.get::<_, i64>(17)?).unwrap_or(0),
                        next_allowed_poll_at_ms: u64::try_from(row.get::<_, i64>(18)?).unwrap_or(0),
                        last_error: row.get(19)?,
                    })
                },
            )
            .optional()
            .map_err(|e| db_error(&self.db_path, e))?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(result)
    }

    pub fn record_poll_error(
        &self,
        next_allowed_poll_at_ms: u64,
        error: &str,
    ) -> Result<(), CoreError> {
        let next_poll_i64 = u64_to_i64(
            &self.db_path,
            next_allowed_poll_at_ms,
            "next_allowed_poll_at_ms",
        )?;
        let sanitized_error = sanitize_error_message(error);

        let mut conn = self.open_or_init_rw()?;
        let err = |e| db_error(&self.db_path, e);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        ensure_schema(&self.db_path, &tx)?;
        tx.execute(
            UPSERT_POLL_ERROR_SQL,
            params![next_poll_i64, sanitized_error],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(())
    }

    pub fn clear_key_status(&self) -> Result<(), CoreError> {
        let Some(ro_conn) = self.open_ro_if_exists()? else {
            return Ok(());
        };
        let ro_version = schema_version(&self.db_path, &ro_conn)?;
        drop(ro_conn);
        if ro_version == 0 {
            self.tighten_sqlite_permissions()?;
            return Ok(());
        }
        let mut conn = self.open_or_init_rw()?;
        let err = |e| db_error(&self.db_path, e);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        if schema_version(&self.db_path, &tx)? == 0 {
            drop(tx);
            drop(conn);
            self.tighten_sqlite_permissions()?;
            return Ok(());
        }
        tx.execute("DELETE FROM openrouter_key_status WHERE id = 1", [])
            .map_err(err)?;
        tx.commit().map_err(err)?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(())
    }

    pub fn upsert_model_prices(
        &self,
        prices: &[OpenRouterModelPriceRecord],
    ) -> Result<(), CoreError> {
        if prices.is_empty() {
            return Ok(());
        }
        let mut conn = self.open_or_init_rw()?;
        let err = |e| db_error(&self.db_path, e);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        ensure_schema(&self.db_path, &tx)?;
        {
            let mut stmt = tx.prepare(UPSERT_MODEL_PRICE_SQL).map_err(err)?;
            for item in prices {
                if item.model_id.trim().is_empty() {
                    continue;
                }
                let context_length = item
                    .context_length
                    .map(|v| u64_to_i64(&self.db_path, v, "context_length"))
                    .transpose()?;
                let max_output_tokens = item
                    .max_output_tokens
                    .map(|v| u64_to_i64(&self.db_path, v, "max_output_tokens"))
                    .transpose()?;
                let updated_at_ms = u64_to_i64(&self.db_path, item.updated_at_ms, "updated_at_ms")?;
                stmt.execute(params![
                    item.model_id,
                    item.display_name,
                    context_length,
                    max_output_tokens,
                    sanitize_opt_f64(item.prompt_usd_per_token),
                    sanitize_opt_f64(item.completion_usd_per_token),
                    sanitize_opt_f64(item.cache_read_usd_per_token),
                    sanitize_opt_f64(item.cache_write_usd_per_token),
                    sanitize_opt_f64(item.request_usd),
                    sanitize_opt_f64(item.image_usd),
                    i64::from(item.supports_reasoning),
                    i64::from(item.supports_vision),
                    i64::from(item.supports_tools),
                    updated_at_ms,
                ])
                .map_err(err)?;
            }
        }
        tx.commit().map_err(err)?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(())
    }

    pub fn load_model_price(
        &self,
        model_id: &str,
    ) -> Result<Option<OpenRouterModelPriceRecord>, CoreError> {
        let Some(conn) = self.open_ro_if_exists()? else {
            return Ok(None);
        };
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(None);
        }
        let result = conn
            .query_row(
                "SELECT
                    model_id, display_name, context_length, max_output_tokens,
                    prompt_usd_per_token, completion_usd_per_token,
                    cache_read_usd_per_token, cache_write_usd_per_token,
                    request_usd, image_usd,
                    supports_reasoning, supports_vision, supports_tools, updated_at_ms
                 FROM openrouter_model_prices
                 WHERE model_id = ?1",
                params![model_id],
                model_price_from_row,
            )
            .optional()
            .map_err(|e| db_error(&self.db_path, e))?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(result)
    }

    pub fn load_all_model_prices(&self) -> Result<Vec<OpenRouterModelPriceRecord>, CoreError> {
        let Some(conn) = self.open_ro_if_exists()? else {
            return Ok(Vec::new());
        };
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(Vec::new());
        }
        let result = {
            let mut stmt = conn
                .prepare(
                    "SELECT
                        model_id, display_name, context_length, max_output_tokens,
                        prompt_usd_per_token, completion_usd_per_token,
                        cache_read_usd_per_token, cache_write_usd_per_token,
                        request_usd, image_usd,
                        supports_reasoning, supports_vision, supports_tools, updated_at_ms
                     FROM openrouter_model_prices
                     ORDER BY model_id ASC",
                )
                .map_err(|e| db_error(&self.db_path, e))?;
            let rows = stmt
                .query_map([], model_price_from_row)
                .map_err(|e| db_error(&self.db_path, e))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| db_error(&self.db_path, e))?
        };
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(result)
    }

    pub fn insert_call_cost(&self, record: &OpenRouterCallCostRecord) -> Result<(), CoreError> {
        if record.response_id.trim().is_empty() {
            return Err(db_error(&self.db_path, "response_id must not be empty"));
        }
        let timestamp_utc = normalize_utc_timestamp(&record.timestamp_utc)
            .ok_or_else(|| db_error(&self.db_path, "invalid timestamp_utc (expected RFC 3339)"))?;
        let prompt_tokens = u64_to_i64(&self.db_path, record.prompt_tokens, "prompt_tokens")?;
        let completion_tokens =
            u64_to_i64(&self.db_path, record.completion_tokens, "completion_tokens")?;
        let cached_tokens = u64_to_i64(&self.db_path, record.cached_tokens, "cached_tokens")?;
        let cache_write_tokens = u64_to_i64(
            &self.db_path,
            record.cache_write_tokens,
            "cache_write_tokens",
        )?;
        let reasoning_tokens =
            u64_to_i64(&self.db_path, record.reasoning_tokens, "reasoning_tokens")?;

        let mut conn = self.open_or_init_rw()?;
        let err = |e| db_error(&self.db_path, e);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        ensure_schema(&self.db_path, &tx)?;
        tx.execute(
            INSERT_CALL_COST_SQL,
            params![
                record.response_id,
                timestamp_utc,
                record.model,
                prompt_tokens,
                completion_tokens,
                cached_tokens,
                cache_write_tokens,
                reasoning_tokens,
                sanitize_opt_f64(record.cost_usd),
                sanitize_opt_f64(record.upstream_inference_cost_usd),
                i64::from(record.is_byok),
            ],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(())
    }

    pub fn load_call_cost_by_response_id(
        &self,
        response_id: &str,
    ) -> Result<Option<OpenRouterCallCostRecord>, CoreError> {
        let Some(conn) = self.open_ro_if_exists()? else {
            return Ok(None);
        };
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(None);
        }
        let result = conn
            .query_row(
                "SELECT
                    response_id, timestamp_utc, model,
                    prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens, reasoning_tokens,
                    cost_usd, upstream_inference_cost_usd, is_byok
                 FROM openrouter_call_costs
                 WHERE response_id = ?1",
                params![response_id],
                call_cost_from_row,
            )
            .optional()
            .map_err(|e| db_error(&self.db_path, e))?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(result)
    }

    pub fn load_call_costs_since(
        &self,
        since_utc: &str,
    ) -> Result<Vec<OpenRouterCallCostRecord>, CoreError> {
        let normalized_since = normalize_utc_timestamp(since_utc)
            .ok_or_else(|| db_error(&self.db_path, "invalid since_utc (expected RFC 3339)"))?;
        let Some(conn) = self.open_ro_if_exists()? else {
            return Ok(Vec::new());
        };
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(Vec::new());
        }
        let result = {
            let mut stmt = conn
                .prepare(
                    "SELECT
                        response_id, timestamp_utc, model,
                        prompt_tokens, completion_tokens, cached_tokens, cache_write_tokens, reasoning_tokens,
                        cost_usd, upstream_inference_cost_usd, is_byok
                     FROM openrouter_call_costs
                     WHERE timestamp_utc >= ?1
                     ORDER BY timestamp_utc ASC, response_id ASC",
                )
                .map_err(|e| db_error(&self.db_path, e))?;
            let rows = stmt
                .query_map(params![normalized_since], call_cost_from_row)
                .map_err(|e| db_error(&self.db_path, e))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| db_error(&self.db_path, e))?
        };
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(result)
    }

    pub fn sum_call_costs_since(
        &self,
        since_utc: &str,
    ) -> Result<OpenRouterCallCostTotals, CoreError> {
        let normalized_since = normalize_utc_timestamp(since_utc)
            .ok_or_else(|| db_error(&self.db_path, "invalid since_utc (expected RFC 3339)"))?;
        let Some(conn) = self.open_ro_if_exists()? else {
            return Ok(OpenRouterCallCostTotals::default());
        };
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(OpenRouterCallCostTotals::default());
        }
        let totals = conn
            .query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(COALESCE(cost_usd, 0.0)), 0.0),
                    COALESCE(SUM(CASE WHEN is_byok = 1 THEN COALESCE(upstream_inference_cost_usd, 0.0) ELSE 0.0 END), 0.0),
                    COALESCE(SUM(is_byok), 0)
                 FROM openrouter_call_costs
                 WHERE timestamp_utc >= ?1",
                params![normalized_since],
                |row| {
                    Ok(OpenRouterCallCostTotals {
                        calls: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
                        cost_usd: sanitize_f64(row.get(1)?),
                        byok_upstream_inference_cost_usd: sanitize_f64(row.get(2)?),
                        byok_calls: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                    })
                },
            )
            .map_err(|e| db_error(&self.db_path, e))?;
        drop(conn);
        self.tighten_sqlite_permissions()?;
        Ok(totals)
    }

    fn open_ro_if_exists(&self) -> Result<Option<Connection>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
            return Ok(None);
        }
        let Some(identity) = validate_sqlite_paths(&self.db_path)? else {
            return Ok(None);
        };
        let conn = self.open(&identity, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Some(conn))
    }

    fn open_or_init_rw(&self) -> Result<Connection, CoreError> {
        fs_safe::ensure_dir_no_symlink(&self.usage_dir, 0o700)?;
        validate_sqlite_paths(&self.db_path)?;
        let (_, identity) = fs_safe::open_verified_regular_file_0600(
            &self.db_path,
            OpenRegularMode::ReadWriteCreate,
        )?;
        let conn = self.open(&identity, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        // Validate user_version BEFORE executing mutating WAL PRAGMA so future-version DBs fail closed without mutation.
        let _ = schema_version(&self.db_path, &conn)?;
        configure_wal_with_busy_retry(&self.db_path, &conn)?;
        Ok(conn)
    }

    fn open(&self, expected: &Metadata, access: OpenFlags) -> Result<Connection, CoreError> {
        #[cfg(unix)]
        let path = self
            .usage_dir
            .canonicalize()
            .map_err(|source| FsError::Io {
                path: self.usage_dir.clone(),
                source,
            })?
            .join(OPENROUTER_QUOTA_DB_FILENAME);
        #[cfg(not(unix))]
        let path = self.db_path.clone();

        if path != self.db_path {
            verify_identity(&path, expected)?;
        }
        let flags = access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let conn = Connection::open_with_flags(&path, flags)
            .map_err(|err| db_error(&self.db_path, err))?;
        verify_identity(&self.db_path, expected)?;
        if path != self.db_path {
            verify_identity(&path, expected)?;
        }
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|err| db_error(&self.db_path, err))?;
        Ok(conn)
    }

    fn tighten_sqlite_permissions(&self) -> Result<(), CoreError> {
        let paths = [
            self.db_path.clone(),
            fs_safe::append_os_suffix(&self.db_path, "-wal"),
            fs_safe::append_os_suffix(&self.db_path, "-shm"),
            fs_safe::append_os_suffix(&self.db_path, "-journal"),
        ];
        fs_safe::tighten_regular_file_mode_0600(&paths[0])?;
        for sidecar in &paths[1..] {
            match fs_safe::tighten_regular_file_mode_0600(sidecar) {
                Ok(()) | Err(FsError::ConcurrentModification { .. }) => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }
}

fn model_price_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OpenRouterModelPriceRecord> {
    Ok(OpenRouterModelPriceRecord {
        model_id: row.get(0)?,
        display_name: row.get(1)?,
        context_length: row
            .get::<_, Option<i64>>(2)?
            .and_then(|v| u64::try_from(v).ok()),
        max_output_tokens: row
            .get::<_, Option<i64>>(3)?
            .and_then(|v| u64::try_from(v).ok()),
        prompt_usd_per_token: sanitize_opt_f64(row.get(4)?),
        completion_usd_per_token: sanitize_opt_f64(row.get(5)?),
        cache_read_usd_per_token: sanitize_opt_f64(row.get(6)?),
        cache_write_usd_per_token: sanitize_opt_f64(row.get(7)?),
        request_usd: sanitize_opt_f64(row.get(8)?),
        image_usd: sanitize_opt_f64(row.get(9)?),
        supports_reasoning: row.get::<_, i64>(10)? != 0,
        supports_vision: row.get::<_, i64>(11)? != 0,
        supports_tools: row.get::<_, i64>(12)? != 0,
        updated_at_ms: u64::try_from(row.get::<_, i64>(13)?).unwrap_or(0),
    })
}

fn call_cost_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OpenRouterCallCostRecord> {
    Ok(OpenRouterCallCostRecord {
        response_id: row.get(0)?,
        timestamp_utc: row.get(1)?,
        model: row.get(2)?,
        prompt_tokens: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
        completion_tokens: u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
        cached_tokens: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
        cache_write_tokens: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
        reasoning_tokens: u64::try_from(row.get::<_, i64>(7)?).unwrap_or(0),
        cost_usd: sanitize_opt_f64(row.get(8)?),
        upstream_inference_cost_usd: sanitize_opt_f64(row.get(9)?),
        is_byok: row.get::<_, i64>(10)? != 0,
    })
}

fn configure_wal_with_busy_retry(path: &Path, conn: &Connection) -> Result<(), CoreError> {
    let mut last_busy = None;
    for attempt in 0..SQLITE_INIT_BUSY_RETRIES {
        match conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;",
        ) {
            Ok(()) => return Ok(()),
            Err(err)
                if matches!(
                    err.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                ) =>
            {
                last_busy = Some(err);
                std::thread::sleep(Duration::from_millis(5 * u64::from(attempt + 1)));
            }
            Err(err) => return Err(db_error(path, err)),
        }
    }
    Err(db_error(
        path,
        last_busy.expect("SQLITE_INIT_BUSY_RETRIES > 0 guarantees a busy error"),
    ))
}

fn ensure_schema(path: &Path, tx: &rusqlite::Transaction<'_>) -> Result<(), CoreError> {
    if schema_version(path, tx)? == 0 {
        let err = |e| db_error(path, e);
        tx.execute_batch(SCHEMA_V1_DDL).map_err(err)?;
        tx.pragma_update(None, "user_version", OPENROUTER_QUOTA_DB_SCHEMA_VERSION)
            .map_err(err)?;
    }
    Ok(())
}

fn schema_version(path: &Path, conn: &Connection) -> Result<u32, CoreError> {
    let raw: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|err| db_error(path, err))?;
    let version = u32::try_from(raw).map_err(|_| {
        db_error(
            path,
            format!("invalid negative or out-of-range user_version {raw}"),
        )
    })?;
    if version > OPENROUTER_QUOTA_DB_SCHEMA_VERSION {
        return Err(db_error(
            path,
            format!(
                "unsupported openrouter quota database version {version} (supported: {OPENROUTER_QUOTA_DB_SCHEMA_VERSION})"
            ),
        ));
    }
    Ok(version)
}

fn verify_identity(path: &Path, expected: &Metadata) -> Result<(), CoreError> {
    let Some(actual) = validate_sqlite_paths(path)? else {
        return Err(FsError::ConcurrentModification {
            path: path.to_path_buf(),
        }
        .into());
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
            return Err(FsError::ConcurrentModification {
                path: path.to_path_buf(),
            }
            .into());
        }
    }
    #[cfg(not(unix))]
    let _ = (expected, actual);
    Ok(())
}

fn u64_to_i64(path: &Path, value: u64, field: &str) -> Result<i64, CoreError> {
    i64::try_from(value).map_err(|_| db_error(path, format!("{field} out of i64 range")))
}

fn sanitize_f64(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn sanitize_opt_f64(value: Option<f64>) -> Option<f64> {
    value.and_then(|v| {
        if v.is_finite() && v >= 0.0 {
            Some(if v == 0.0 { 0.0 } else { v })
        } else {
            None
        }
    })
}

fn sanitize_error_message(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter_map(|c| {
            if matches!(c, '\r' | '\n' | '\t') {
                Some(' ')
            } else if c.is_control() {
                None
            } else {
                Some(c)
            }
        })
        .collect();
    cleaned.trim().chars().take(MAX_ERROR_CHARS).collect()
}
