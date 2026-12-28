use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, TransactionBehavior, params};

use super::migrations::FIX_OPENAI_REASONING_DOUBLE_COUNT_V1;
use super::{SQLITE_BUSY_TIMEOUT_MS, SQLITE_INIT_BUSY_RETRIES, SqliteUsageSink, is_busy_or_locked};
use crate::config::CoreError;
use crate::usage::USAGE_DB_SCHEMA_VERSION;

pub(super) const SCHEMA_V4_DDL: &str = "
CREATE TABLE IF NOT EXISTS usage_events (
    id                      INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp_utc           TEXT    NOT NULL,
    request_id              TEXT    NOT NULL UNIQUE,
    provider                TEXT    NOT NULL,
    model                   TEXT    NOT NULL,
    input_tokens            INTEGER NOT NULL CHECK (input_tokens >= 0),
    output_tokens           INTEGER NOT NULL CHECK (output_tokens >= 0),
    cached_tokens           INTEGER NOT NULL CHECK (cached_tokens >= 0),
    reasoning_tokens        INTEGER NOT NULL CHECK (reasoning_tokens >= 0),
    latency_ms              INTEGER NOT NULL CHECK (latency_ms >= 0),
    source                  TEXT    NOT NULL,
    response_id             TEXT,
    conversation_id         TEXT,
    root_conversation_id    TEXT,
    parent_conversation_id  TEXT,
    cache_write_tokens      INTEGER NOT NULL DEFAULT 0 CHECK (cache_write_tokens >= 0),
    ttft_ms                 INTEGER CHECK (ttft_ms IS NULL OR ttft_ms >= 0),
    model_display_name      TEXT,
    telemetry_source        TEXT    NOT NULL DEFAULT 'proxy'
                            CHECK (telemetry_source IN ('proxy', 'ls', 'reconciled')),
    cascade_step_index      INTEGER CHECK (cascade_step_index IS NULL OR cascade_step_index >= 0),
    project                 TEXT
);

CREATE INDEX IF NOT EXISTS idx_usage_events_timestamp_utc
    ON usage_events (timestamp_utc);

CREATE INDEX IF NOT EXISTS idx_usage_events_provider_model
    ON usage_events (provider, model);

CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_events_response_id
    ON usage_events (response_id)
    WHERE response_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_usage_events_conversation_ts
    ON usage_events (conversation_id, timestamp_utc DESC, id DESC)
    WHERE conversation_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_usage_events_root_conv_ts
    ON usage_events (root_conversation_id, timestamp_utc DESC, id DESC)
    WHERE root_conversation_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_usage_events_project_ts
    ON usage_events (project, timestamp_utc)
    WHERE project IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_usage_events_parent_conv
    ON usage_events (parent_conversation_id)
    WHERE parent_conversation_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS ls_sync_watermarks (
    cascade_id        TEXT    PRIMARY KEY,
    trajectory_id     TEXT    NOT NULL,
    step_offset       INTEGER NOT NULL CHECK (step_offset >= 0),
    last_modified_utc TEXT    NOT NULL,
    updated_at_utc    TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS observed_models (
    provider                TEXT    NOT NULL,
    model                   TEXT    NOT NULL,
    compaction_limit_tokens INTEGER CHECK (compaction_limit_tokens IS NULL OR compaction_limit_tokens > 0),
    updated_at_utc          TEXT    NOT NULL,
    PRIMARY KEY (provider, model)
);

CREATE TABLE IF NOT EXISTS usage_migrations (
    name            TEXT    PRIMARY KEY,
    applied_at_utc  TEXT    NOT NULL
);

PRAGMA user_version = 4;
";

const MIGRATE_V1_TO_V2_DDL: &str = "
ALTER TABLE usage_events ADD COLUMN response_id TEXT;
ALTER TABLE usage_events ADD COLUMN conversation_id TEXT;
ALTER TABLE usage_events ADD COLUMN root_conversation_id TEXT;
ALTER TABLE usage_events ADD COLUMN parent_conversation_id TEXT;
ALTER TABLE usage_events ADD COLUMN cache_write_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cache_write_tokens >= 0);
ALTER TABLE usage_events ADD COLUMN ttft_ms INTEGER CHECK (ttft_ms IS NULL OR ttft_ms >= 0);
ALTER TABLE usage_events ADD COLUMN model_display_name TEXT;
ALTER TABLE usage_events ADD COLUMN telemetry_source TEXT NOT NULL DEFAULT 'proxy' CHECK (telemetry_source IN ('proxy', 'ls', 'reconciled'));
ALTER TABLE usage_events ADD COLUMN cascade_step_index INTEGER CHECK (cascade_step_index IS NULL OR cascade_step_index >= 0);

CREATE UNIQUE INDEX IF NOT EXISTS idx_usage_events_response_id
    ON usage_events (response_id)
    WHERE response_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_usage_events_conversation_ts
    ON usage_events (conversation_id, timestamp_utc DESC, id DESC)
    WHERE conversation_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_usage_events_root_conv_ts
    ON usage_events (root_conversation_id, timestamp_utc DESC, id DESC)
    WHERE root_conversation_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS ls_sync_watermarks (
    cascade_id        TEXT    PRIMARY KEY,
    trajectory_id     TEXT    NOT NULL,
    step_offset       INTEGER NOT NULL CHECK (step_offset >= 0),
    last_modified_utc TEXT    NOT NULL,
    updated_at_utc    TEXT    NOT NULL
);

PRAGMA user_version = 2;
";

const MIGRATE_V2_TO_V3_DDL: &str = "
CREATE TABLE IF NOT EXISTS observed_models (
    provider                TEXT    NOT NULL,
    model                   TEXT    NOT NULL,
    compaction_limit_tokens INTEGER CHECK (compaction_limit_tokens IS NULL OR compaction_limit_tokens > 0),
    updated_at_utc          TEXT    NOT NULL,
    PRIMARY KEY (provider, model)
);

PRAGMA user_version = 3;
";

const MIGRATE_V3_TO_V4_DDL: &str = "
ALTER TABLE usage_events ADD COLUMN project TEXT;

CREATE INDEX IF NOT EXISTS idx_usage_events_project_ts
    ON usage_events (project, timestamp_utc)
    WHERE project IS NOT NULL;

PRAGMA user_version = 4;
";

const SCHEMA_MIGRATIONS: &[(u32, &str)] = &[
    (1, MIGRATE_V1_TO_V2_DDL),
    (2, MIGRATE_V2_TO_V3_DDL),
    (3, MIGRATE_V3_TO_V4_DDL),
];

/// Index backing the recursive session-tree walk in `usage/session.rs`
/// (`JOIN tree t ON e.parent_conversation_id = t.cid`, once per tree level).
///
/// Mirrors the statement inside [`SCHEMA_V4_DDL`] and is re-applied on every read-write
/// open, because databases already at `USAGE_DB_SCHEMA_VERSION` run no migration step.
/// `USAGE_DB_SCHEMA_VERSION` deliberately stays at 4: `check_schema_version` rejects
/// versions *newer* than the build understands, so a bump would make every older plugin
/// or sidecar refuse to open the user's log — an index is not worth that.
const INDEX_USAGE_EVENTS_PARENT_CONV_DDL: &str = "
CREATE INDEX IF NOT EXISTS idx_usage_events_parent_conv
    ON usage_events (parent_conversation_id)
    WHERE parent_conversation_id IS NOT NULL;
";

/// Tracking table for one-time idempotent data migrations (such as
/// `fix_openai_reasoning_double_count_v1`) applied on existing DBs without bumping
/// `USAGE_DB_SCHEMA_VERSION`.
const USAGE_MIGRATIONS_TABLE_DDL: &str = "
CREATE TABLE IF NOT EXISTS usage_migrations (
    name            TEXT    PRIMARY KEY,
    applied_at_utc  TEXT    NOT NULL
);
";

impl SqliteUsageSink {
    pub(super) fn configure_and_migrate(&self, conn: &mut Connection) -> Result<(), CoreError> {
        conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
            .map_err(|err| self.db_error(err))?;

        // Validate schema version BEFORE executing any mutating PRAGMA (such as
        // `PRAGMA journal_mode = WAL`) so unsupported future or negative
        // user_version databases are rejected fail-closed with zero on-disk mutation.
        let pre_version = self.read_user_version_with_busy_retry(conn)?;
        self.check_schema_version(pre_version)?;

        // Two concurrent cold-start connections upgrading an empty DB into WAL mode
        // can receive an immediate SQLITE_BUSY deadlock-avoidance error from SQLite;
        // retry briefly so multi-instance writers initialize cleanly.
        let mut last_busy = None;
        for attempt in 0..SQLITE_INIT_BUSY_RETRIES {
            match conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA temp_store = MEMORY;",
            ) {
                Ok(()) => {
                    last_busy = None;
                    break;
                }
                Err(err) if is_busy_or_locked(&err) => {
                    last_busy = Some(err);
                    std::thread::sleep(Duration::from_millis(5 * u64::from(attempt + 1)));
                }
                Err(err) => return Err(self.db_error(err)),
            }
        }
        if let Some(err) = last_busy {
            return Err(self.db_error(err));
        }

        let version = self.read_user_version(conn)?;
        self.check_schema_version(version)?;
        if version < USAGE_DB_SCHEMA_VERSION {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|err| self.db_error(err))?;
            let mut tx_version = self.read_user_version(&tx)?;
            self.check_schema_version(tx_version)?;
            if tx_version == 0 {
                tx.execute_batch(SCHEMA_V4_DDL)
                    .map_err(|err| self.db_error(err))?;
                let now_utc = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
                tx.execute(
                    "INSERT OR IGNORE INTO usage_migrations (name, applied_at_utc) VALUES (?1, ?2)",
                    params![FIX_OPENAI_REASONING_DOUBLE_COUNT_V1, now_utc],
                )
                .map_err(|err| self.db_error(err))?;
            } else {
                while tx_version < USAGE_DB_SCHEMA_VERSION {
                    let Some((_, ddl)) = SCHEMA_MIGRATIONS
                        .iter()
                        .find(|(from_ver, _)| *from_ver == tx_version)
                    else {
                        return Err(self.db_error(format!(
                            "missing migration step for schema version {tx_version}"
                        )));
                    };
                    tx.execute_batch(ddl).map_err(|err| self.db_error(err))?;
                    let next_version = self.read_user_version(&tx)?;
                    self.check_schema_version(next_version)?;
                    if next_version <= tx_version {
                        return Err(self.db_error(format!(
                            "migration from schema version {tx_version} did not advance user_version (got {next_version})"
                        )));
                    }
                    tx_version = next_version;
                }
            }
            tx.commit().map_err(|err| self.db_error(err))?;
        }

        // Also reached by databases already at `USAGE_DB_SCHEMA_VERSION`, which run no
        // migration step above and therefore never see the DDL in `SCHEMA_V4_DDL`.
        conn.execute_batch(INDEX_USAGE_EVENTS_PARENT_CONV_DDL)
            .map_err(|err| self.db_error(err))?;
        conn.execute_batch(USAGE_MIGRATIONS_TABLE_DDL)
            .map_err(|err| self.db_error(err))?;

        Ok(())
    }
}
