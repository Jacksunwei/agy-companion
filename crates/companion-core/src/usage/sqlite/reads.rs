use std::collections::BTreeMap;
use std::time::Duration;

use chrono::DateTime;
use rusqlite::{Connection, OpenFlags, Row};

use super::{SQLITE_BUSY_TIMEOUT_MS, SqliteUsageSink, sqlite_i64_to_u64};
use crate::config::CoreError;
use crate::fs_safe;
use crate::usage::{
    LsSyncWatermark, ObservedModel, TelemetrySource, UsageEvent, UsageRange, UsageSummary,
    canonicalize_usage_model_for_provider, is_custom_provider_key,
};

const SELECT_USAGE_EVENTS_V2_COLS: &str = "timestamp_utc, request_id, provider, model, \
     input_tokens, output_tokens, cached_tokens, reasoning_tokens, \
     latency_ms, source, \
     response_id, conversation_id, root_conversation_id, parent_conversation_id, \
     cache_write_tokens, ttft_ms, model_display_name, telemetry_source, cascade_step_index";

const SELECT_USAGE_EVENTS_V4_COLS: &str = "timestamp_utc, request_id, provider, model, \
     input_tokens, output_tokens, cached_tokens, reasoning_tokens, \
     latency_ms, source, \
     response_id, conversation_id, root_conversation_id, parent_conversation_id, \
     cache_write_tokens, ttft_ms, model_display_name, telemetry_source, cascade_step_index, \
     project";

fn normalize_read_model(provider: &str, raw_model: String) -> String {
    if provider == "opencode-go" || is_custom_provider_key(provider) {
        canonicalize_usage_model_for_provider(provider, &raw_model)
    } else {
        raw_model
    }
}

fn is_newer_observed_utc(candidate: &str, current: &str) -> bool {
    match (
        DateTime::parse_from_rfc3339(candidate),
        DateTime::parse_from_rfc3339(current),
    ) {
        (Ok(c), Ok(cur)) => c > cur,
        _ => candidate > current,
    }
}

fn usage_event_from_v2_row(row: &Row<'_>) -> rusqlite::Result<UsageEvent> {
    let raw_telemetry_source: String = row.get(17)?;
    let telemetry_source =
        TelemetrySource::parse(&raw_telemetry_source).unwrap_or(TelemetrySource::Proxy);
    let ttft_ms = row.get::<_, Option<i64>>(15)?.map(sqlite_i64_to_u64);
    let cascade_step_index = row
        .get::<_, Option<i64>>(18)?
        .and_then(|v| u32::try_from(v).ok());
    let provider: String = row.get(2)?;
    let model = normalize_read_model(&provider, row.get(3)?);
    Ok(UsageEvent {
        timestamp_utc: row.get(0)?,
        request_id: row.get(1)?,
        provider,
        model,
        input_tokens: sqlite_i64_to_u64(row.get(4)?),
        output_tokens: sqlite_i64_to_u64(row.get(5)?),
        cached_tokens: sqlite_i64_to_u64(row.get(6)?),
        reasoning_tokens: sqlite_i64_to_u64(row.get(7)?),
        latency_ms: sqlite_i64_to_u64(row.get(8)?),
        source: row.get(9)?,
        response_id: row.get(10)?,
        conversation_id: row.get(11)?,
        root_conversation_id: row.get(12)?,
        parent_conversation_id: row.get(13)?,
        cache_write_tokens: sqlite_i64_to_u64(row.get(14)?),
        ttft_ms,
        model_display_name: row.get(16)?,
        telemetry_source,
        cascade_step_index,
        project: None,
    })
}

fn usage_event_from_v4_row(row: &Row<'_>) -> rusqlite::Result<UsageEvent> {
    let mut ev = usage_event_from_v2_row(row)?;
    ev.project = row.get(19)?;
    Ok(ev)
}

impl SqliteUsageSink {
    fn query_all_from_connection_v1(
        &self,
        conn: &Connection,
    ) -> Result<Vec<UsageEvent>, CoreError> {
        let mut stmt = conn
            .prepare(
                "SELECT timestamp_utc, request_id, provider, model, \
                 input_tokens, output_tokens, cached_tokens, reasoning_tokens, \
                 latency_ms, source \
                 FROM usage_events \
                 ORDER BY id ASC",
            )
            .map_err(|err| self.db_error(err))?;

        let rows = stmt
            .query_map([], |row| {
                let provider: String = row.get(2)?;
                let model = normalize_read_model(&provider, row.get(3)?);
                Ok(UsageEvent {
                    timestamp_utc: row.get(0)?,
                    request_id: row.get(1)?,
                    provider,
                    model,
                    input_tokens: sqlite_i64_to_u64(row.get(4)?),
                    output_tokens: sqlite_i64_to_u64(row.get(5)?),
                    cached_tokens: sqlite_i64_to_u64(row.get(6)?),
                    reasoning_tokens: sqlite_i64_to_u64(row.get(7)?),
                    latency_ms: sqlite_i64_to_u64(row.get(8)?),
                    source: row.get(9)?,
                    response_id: None,
                    conversation_id: None,
                    root_conversation_id: None,
                    parent_conversation_id: None,
                    cache_write_tokens: 0,
                    ttft_ms: None,
                    model_display_name: None,
                    telemetry_source: TelemetrySource::Proxy,
                    cascade_step_index: None,
                    project: None,
                })
            })
            .map_err(|err| self.db_error(err))?;

        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(|err| self.db_error(err))?);
        }
        Ok(events)
    }

    fn query_all_from_connection_v2(
        &self,
        conn: &Connection,
    ) -> Result<Vec<UsageEvent>, CoreError> {
        let sql = format!("SELECT {SELECT_USAGE_EVENTS_V2_COLS} FROM usage_events ORDER BY id ASC");
        let mut stmt = conn.prepare(&sql).map_err(|err| self.db_error(err))?;
        let rows = stmt
            .query_map([], usage_event_from_v2_row)
            .map_err(|err| self.db_error(err))?;

        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(|err| self.db_error(err))?);
        }
        Ok(events)
    }

    fn query_all_from_connection(&self, conn: &Connection) -> Result<Vec<UsageEvent>, CoreError> {
        let sql = format!("SELECT {SELECT_USAGE_EVENTS_V4_COLS} FROM usage_events ORDER BY id ASC");
        let mut stmt = conn.prepare(&sql).map_err(|err| self.db_error(err))?;
        let rows = stmt
            .query_map([], usage_event_from_v4_row)
            .map_err(|err| self.db_error(err))?;

        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(|err| self.db_error(err))?);
        }
        Ok(events)
    }

    fn query_observed_models_from_connection(
        &self,
        conn: &Connection,
    ) -> Result<Vec<ObservedModel>, CoreError> {
        let mut stmt = conn
            .prepare(
                "SELECT provider, model, compaction_limit_tokens, updated_at_utc \
                 FROM observed_models \
                 ORDER BY provider ASC, model ASC",
            )
            .map_err(|err| self.db_error(err))?;
        let rows = stmt
            .query_map([], |row| {
                let raw_limit: Option<i64> = row.get(2)?;
                Ok(ObservedModel {
                    provider: row.get(0)?,
                    model: row.get(1)?,
                    compaction_limit_tokens: raw_limit.and_then(|v| u64::try_from(v).ok()),
                    updated_at_utc: row.get(3)?,
                })
            })
            .map_err(|err| self.db_error(err))?;

        let mut folded: BTreeMap<(String, String), ObservedModel> = BTreeMap::new();
        for row in rows {
            let mut item = row.map_err(|err| self.db_error(err))?;
            item.model = normalize_read_model(&item.provider, item.model);
            let key = (item.provider.clone(), item.model.clone());
            match folded.get_mut(&key) {
                Some(existing) => {
                    if is_newer_observed_utc(&item.updated_at_utc, &existing.updated_at_utc) {
                        existing.updated_at_utc = item.updated_at_utc;
                        existing.compaction_limit_tokens = item
                            .compaction_limit_tokens
                            .or(existing.compaction_limit_tokens);
                    } else {
                        existing.compaction_limit_tokens = existing
                            .compaction_limit_tokens
                            .or(item.compaction_limit_tokens);
                    }
                }
                None => {
                    folded.insert(key, item);
                }
            }
        }
        Ok(folded.into_values().collect())
    }

    fn query_watermarks_from_connection(
        &self,
        conn: &Connection,
    ) -> Result<Vec<LsSyncWatermark>, CoreError> {
        let mut stmt = conn
            .prepare(
                "SELECT cascade_id, trajectory_id, step_offset, last_modified_utc, updated_at_utc \
                 FROM ls_sync_watermarks \
                 ORDER BY cascade_id ASC",
            )
            .map_err(|err| self.db_error(err))?;
        let rows = stmt
            .query_map([], |row| {
                let raw_offset: i64 = row.get(2)?;
                Ok(LsSyncWatermark {
                    cascade_id: row.get(0)?,
                    trajectory_id: row.get(1)?,
                    step_offset: u32::try_from(raw_offset).unwrap_or(0),
                    last_modified_utc: row.get(3)?,
                    updated_at_utc: row.get(4)?,
                })
            })
            .map_err(|err| self.db_error(err))?;

        let mut watermarks = Vec::new();
        for row in rows {
            watermarks.push(row.map_err(|err| self.db_error(err))?);
        }
        Ok(watermarks)
    }

    pub fn load_all_watermarks(&self) -> Result<Vec<LsSyncWatermark>, CoreError> {
        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(ref conn) = *conn_guard {
            return match self.query_watermarks_from_connection(conn) {
                Ok(watermarks) => Ok(watermarks),
                Err(err) => {
                    *conn_guard = None;
                    Err(err)
                }
            };
        }

        if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
            return Ok(Vec::new());
        }
        let Some(_) = self.validate_sqlite_paths()? else {
            return Ok(Vec::new());
        };

        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn =
            Connection::open_with_flags(&self.db_path, flags).map_err(|err| self.db_error(err))?;
        conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
            .map_err(|err| self.db_error(err))?;

        let version = self.read_user_version_with_busy_retry(&conn)?;
        self.check_schema_version(version)?;
        if version < 2 {
            return Ok(Vec::new());
        }
        let watermarks = self.query_watermarks_from_connection(&conn)?;
        drop(conn);
        self.tighten_sqlite_file_permissions(true)?;
        Ok(watermarks)
    }

    /// Loads all persisted `observed_models` rows ordered by `(provider ASC, model ASC)`.
    ///
    /// Lazy read-only: returns `Ok(Vec::new())` without creating files when `usage_dir` or
    /// `usage.db` does not exist or when `PRAGMA user_version < 3`. Fails closed on
    /// `user_version > USAGE_DB_SCHEMA_VERSION`, negative `user_version`, or symlink/FIFO paths.
    pub fn load_all_observed_models(&self) -> Result<Vec<ObservedModel>, CoreError> {
        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(ref conn) = *conn_guard {
            return match self.query_observed_models_from_connection(conn) {
                Ok(models) => Ok(models),
                Err(err) => {
                    *conn_guard = None;
                    Err(err)
                }
            };
        }

        if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
            return Ok(Vec::new());
        }
        let Some(_) = self.validate_sqlite_paths()? else {
            return Ok(Vec::new());
        };

        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn =
            Connection::open_with_flags(&self.db_path, flags).map_err(|err| self.db_error(err))?;
        conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
            .map_err(|err| self.db_error(err))?;

        let version = self.read_user_version_with_busy_retry(&conn)?;
        self.check_schema_version(version)?;
        if version < 3 {
            return Ok(Vec::new());
        }
        let models = self.query_observed_models_from_connection(&conn)?;
        drop(conn);
        self.tighten_sqlite_file_permissions(true)?;
        Ok(models)
    }

    pub fn read_all_events(&self) -> Result<Vec<UsageEvent>, CoreError> {
        let mut conn_guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(ref conn) = *conn_guard {
            return match self.query_all_from_connection(conn) {
                Ok(events) => Ok(events),
                Err(err) => {
                    *conn_guard = None;
                    Err(err)
                }
            };
        }

        if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
            return Ok(Vec::new());
        }
        let Some(_) = self.validate_sqlite_paths()? else {
            return Ok(Vec::new());
        };

        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn =
            Connection::open_with_flags(&self.db_path, flags).map_err(|err| self.db_error(err))?;
        conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
            .map_err(|err| self.db_error(err))?;

        let version = self.read_user_version_with_busy_retry(&conn)?;
        self.check_schema_version(version)?;
        let events = if version == 0 {
            Vec::new()
        } else if version == 1 {
            self.query_all_from_connection_v1(&conn)?
        } else if version < 4 {
            self.query_all_from_connection_v2(&conn)?
        } else {
            self.query_all_from_connection(&conn)?
        };
        drop(conn);
        self.tighten_sqlite_file_permissions(true)?;
        Ok(events)
    }

    pub fn query_usage_summary(&self, range: UsageRange) -> Result<UsageSummary, CoreError> {
        crate::usage::query::query_usage_summary(&self.usage_dir, range)
    }
}
