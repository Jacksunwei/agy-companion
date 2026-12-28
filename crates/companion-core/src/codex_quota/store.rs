use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, TransactionBehavior, params};

use super::{
    CodexRateLimitObservation, CodexRateLimitWindow, CodexRateLimitsSnapshot, CodexSignInBinding,
};
use crate::config::CoreError;
use crate::fs_safe;
use crate::sqlite_guard;
use crate::usage::sqlite::db_error;

const DB_NAME: &str = "codex-quota.db";
const SCHEMA_VERSION: u32 = 1;
const RETAINED_BINDINGS: u32 = 32;
const FIVE_HOUR: i64 = 0;
const WEEKLY: i64 = 1;

const SCHEMA: &str = "
    CREATE TABLE writer_generation (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        generation INTEGER NOT NULL
    ) STRICT;
    INSERT INTO writer_generation (id, generation) VALUES (1, 0);
    CREATE TABLE quota_windows (
        binding BLOB NOT NULL CHECK (length(binding) = 16),
        window INTEGER NOT NULL CHECK (window IN (0, 1)),
        generation INTEGER NOT NULL,
        dispatch_seq INTEGER NOT NULL,
        used_percent REAL NOT NULL CHECK (used_percent BETWEEN 0 AND 100),
        resets_at INTEGER CHECK (resets_at > 0),
        observed_at_ms INTEGER NOT NULL CHECK (observed_at_ms >= 0),
        PRIMARY KEY (binding, window)
    ) STRICT, WITHOUT ROWID;";

const UPSERT_WINDOW: &str = "
    INSERT INTO quota_windows
        (binding, window, generation, dispatch_seq, used_percent, resets_at, observed_at_ms)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT (binding, window) DO UPDATE SET
        generation = excluded.generation,
        dispatch_seq = excluded.dispatch_seq,
        used_percent = excluded.used_percent,
        resets_at = excluded.resets_at,
        observed_at_ms = excluded.observed_at_ms
    WHERE (excluded.generation, excluded.dispatch_seq)
        > (quota_windows.generation, quota_windows.dispatch_seq)";

const UPSERT_PROBE_WINDOW: &str = "
    INSERT INTO quota_windows
        (binding, window, generation, dispatch_seq, used_percent, resets_at, observed_at_ms)
    VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6)
    ON CONFLICT (binding, window) DO UPDATE SET
        generation = CASE
            WHEN excluded.generation > quota_windows.generation THEN excluded.generation
            ELSE quota_windows.generation
        END,
        dispatch_seq = CASE
            WHEN excluded.generation > quota_windows.generation THEN 0
            ELSE quota_windows.dispatch_seq
        END,
        used_percent = excluded.used_percent,
        resets_at = excluded.resets_at,
        observed_at_ms = excluded.observed_at_ms
    WHERE excluded.observed_at_ms >= quota_windows.observed_at_ms";

const PRUNE_BINDINGS: &str = "
    DELETE FROM quota_windows WHERE binding IN (
        SELECT binding FROM (
            SELECT binding, generation, dispatch_seq,
                row_number() OVER (
                    PARTITION BY binding ORDER BY generation DESC, dispatch_seq DESC
                ) AS latest
            FROM quota_windows
        ) WHERE latest = 1
        ORDER BY generation DESC, dispatch_seq DESC, binding
        LIMIT -1 OFFSET ?1
    )";

const PRUNE_BINDINGS_KEEPING: &str = "
    DELETE FROM quota_windows WHERE binding != ?1 AND binding IN (
        SELECT binding FROM (
            SELECT binding, generation, dispatch_seq,
                row_number() OVER (
                    PARTITION BY binding ORDER BY generation DESC, dispatch_seq DESC
                ) AS latest
            FROM quota_windows
            WHERE binding != ?1
        ) WHERE latest = 1
        ORDER BY generation DESC, dispatch_seq DESC, binding
        LIMIT -1 OFFSET ?2
    )";

const DELETE_STALE_FIVE_HOUR: &str = "
    DELETE FROM quota_windows
    WHERE binding = ?1 AND window = 0
        AND (generation, dispatch_seq) < (?2, ?3)";

const DELETE_STALE_PROBE_FIVE_HOUR: &str = "
    DELETE FROM quota_windows
    WHERE binding = ?1 AND window = 0
        AND observed_at_ms <= ?2";

/// A disposable cache beside `usage.db`. Reading never creates the directory or database.
#[derive(Debug)]
pub struct CodexQuotaStore {
    usage_dir: PathBuf,
    db_path: PathBuf,
}

impl CodexQuotaStore {
    pub fn new(usage_dir: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let usage_dir = usage_dir.into();
        fs_safe::inspect_existing_dir(&usage_dir)?;
        let db_path = usage_dir.join(DB_NAME);
        Ok(Self { usage_dir, db_path })
    }

    pub fn read(
        &self,
        binding: CodexSignInBinding,
    ) -> Result<Option<CodexRateLimitsSnapshot>, CoreError> {
        let Some(conn) = sqlite_guard::open_ro_if_exists(&self.usage_dir, &self.db_path, DB_NAME)?
        else {
            return Ok(None);
        };
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(None);
        }
        let query = || -> rusqlite::Result<Option<CodexRateLimitsSnapshot>> {
            let mut stmt = conn.prepare(
                "SELECT window, generation, dispatch_seq, used_percent, resets_at, observed_at_ms
                 FROM quota_windows WHERE binding = ?1",
            )?;
            let mut rows = stmt.query([binding.0.as_slice()])?;
            let mut snapshot = CodexRateLimitsSnapshot::default();
            let mut five_hour_order: Option<(i64, i64)> = None;
            let mut weekly_order: Option<(i64, i64)> = None;
            while let Some(row) = rows.next()? {
                let kind: i64 = row.get(0)?;
                let order = (row.get::<_, i64>(1)?, row.get::<_, i64>(2)?);
                let used_percent = row.get(3)?;
                let Ok(observed_at_ms) = u64::try_from(row.get::<_, i64>(5)?) else {
                    continue;
                };
                if !(0.0..=100.0).contains(&used_percent) {
                    continue;
                }
                let resets_at = row
                    .get::<_, Option<i64>>(4)?
                    .filter(|&value| value > 0)
                    .map(|value| value as u64);
                let window = CodexRateLimitWindow {
                    used_percent,
                    resets_at,
                    observed_at_ms,
                };
                match kind {
                    FIVE_HOUR => {
                        snapshot.five_hour = Some(window);
                        five_hour_order = Some(order);
                    }
                    WEEKLY => {
                        snapshot.weekly = Some(window);
                        weekly_order = Some(order);
                    }
                    _ => continue,
                }
            }
            if let (Some(five_hour), Some(weekly), Some(fh_ord), Some(wk_ord)) = (
                snapshot.five_hour,
                snapshot.weekly,
                five_hour_order,
                weekly_order,
            ) && fh_ord < wk_ord
                && five_hour.observed_at_ms < weekly.observed_at_ms
            {
                snapshot.five_hour = None;
            }
            Ok((snapshot.five_hour.is_some() || snapshot.weekly.is_some()).then_some(snapshot))
        };
        query().map_err(|err| db_error(&self.db_path, err))
    }

    /// Call once after taking ownership of the listener, not when its first response arrives.
    pub fn start_writer(&self) -> Result<CodexQuotaWriter, CoreError> {
        let (mut conn, identity) = self.open_or_init_rw()?;
        let err = |err| db_error(&self.db_path, err);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        if schema_version(&self.db_path, &tx)? == 0 {
            tx.execute_batch(SCHEMA).map_err(err)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(err)?;
        }
        let generation = tx
            .query_row(
                "UPDATE writer_generation SET generation = generation + 1 WHERE id = 1
             RETURNING generation",
                [],
                |row| row.get(0),
            )
            .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(CodexQuotaWriter {
            usage_dir: self.usage_dir.clone(),
            db_path: self.db_path.clone(),
            generation,
            identity,
            conn: Mutex::new(conn),
        })
    }

    /// Persist a one-shot probe observation (e.g., UI Test Connection) without incrementing
    /// `writer_generation`, so a running proxy's `CodexQuotaWriter` is never fenced out.
    pub fn record_probe(
        &self,
        binding: CodexSignInBinding,
        limits: &CodexRateLimitsSnapshot,
    ) -> Result<(), CoreError> {
        let windows = valid_windows(limits);
        if windows.is_empty() {
            return Ok(());
        }
        let (mut conn, _identity) = self.open_or_init_rw()?;
        let err = |err| db_error(&self.db_path, err);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        if schema_version(&self.db_path, &tx)? == 0 {
            tx.execute_batch(SCHEMA).map_err(err)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .map_err(err)?;
        }
        let current_generation: i64 = tx
            .query_row(
                "SELECT generation FROM writer_generation WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .map_err(err)?;
        let weekly_observed_at_ms = windows
            .iter()
            .find(|(kind, ..)| *kind == WEEKLY)
            .map(|(_, _, _, observed_at_ms)| *observed_at_ms);
        let mut changed = 0;
        for (kind, used_percent, resets_at, observed_at_ms) in windows {
            changed += tx
                .execute(
                    UPSERT_PROBE_WINDOW,
                    params![
                        binding.0.as_slice(),
                        kind,
                        current_generation,
                        used_percent,
                        resets_at,
                        observed_at_ms
                    ],
                )
                .map_err(err)?;
        }
        if limits.five_hour.is_none()
            && let Some(observed_at_ms) = weekly_observed_at_ms
        {
            tx.execute(
                DELETE_STALE_PROBE_FIVE_HOUR,
                params![binding.0.as_slice(), observed_at_ms],
            )
            .map_err(err)?;
        }
        if changed > 0 {
            tx.execute(
                PRUNE_BINDINGS_KEEPING,
                params![binding.0.as_slice(), RETAINED_BINDINGS.saturating_sub(1)],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    fn open_or_init_rw(&self) -> Result<(Connection, Metadata), CoreError> {
        sqlite_guard::open_or_init_rw(&self.usage_dir, &self.db_path, DB_NAME)
    }
}

/// A listener's durable ordering generation. Only a newer observation for the *same* binding
/// and window can supersede one; another profile's listener must not fence this writer.
pub struct CodexQuotaWriter {
    usage_dir: PathBuf,
    db_path: PathBuf,
    generation: i64,
    identity: Metadata,
    conn: Mutex<Connection>,
}

impl CodexQuotaWriter {
    pub fn record(&self, observation: &CodexRateLimitObservation) -> Result<(), CoreError> {
        let CodexRateLimitObservation {
            binding,
            dispatch_seq,
            limits,
        } = observation;
        let windows = valid_windows(limits);
        if windows.is_empty() {
            return Ok(());
        }
        let dispatch_seq = i64::try_from(*dispatch_seq)
            .map_err(|_| db_error(&self.db_path, "invalid quota dispatch sequence"))?;
        let err = |err| db_error(&self.db_path, err);
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| db_error(&self.db_path, "quota writer poisoned"))?;
        fs_safe::inspect_existing_dir(&self.usage_dir)?;
        sqlite_guard::verify_identity(&self.db_path, &self.identity)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        let mut changed = 0;
        for (kind, used_percent, resets_at, observed_at_ms) in windows {
            changed += tx
                .execute(
                    UPSERT_WINDOW,
                    params![
                        binding.0.as_slice(),
                        kind,
                        self.generation,
                        dispatch_seq,
                        used_percent,
                        resets_at,
                        observed_at_ms
                    ],
                )
                .map_err(err)?;
        }
        if limits.weekly.is_some() && limits.five_hour.is_none() {
            tx.execute(
                DELETE_STALE_FIVE_HOUR,
                params![binding.0.as_slice(), self.generation, dispatch_seq],
            )
            .map_err(err)?;
        }
        if changed > 0 {
            // Eviction uses the same ordering so a delayed, superseded writer cannot bump newer
            // sign-ins by replaying a retired binding whose rows were already removed.
            tx.execute(PRUNE_BINDINGS, [RETAINED_BINDINGS])
                .map_err(err)?;
        }
        tx.commit().map_err(err)
    }
}

fn schema_version(path: &Path, conn: &Connection) -> Result<u32, CoreError> {
    let version = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|err| db_error(path, err))?;
    if version > SCHEMA_VERSION {
        return Err(db_error(
            path,
            format!("unsupported quota database version {version}"),
        ));
    }
    Ok(version)
}

fn valid_windows(limits: &CodexRateLimitsSnapshot) -> Vec<(i64, f64, Option<i64>, i64)> {
    [(FIVE_HOUR, limits.five_hour), (WEEKLY, limits.weekly)]
        .into_iter()
        .filter_map(|(kind, window)| {
            window
                .filter(|window| (0.0..=100.0).contains(&window.used_percent))
                .and_then(|window| {
                    Some((
                        kind,
                        window.used_percent,
                        window
                            .resets_at
                            .filter(|&value| value > 0)
                            .and_then(|value| i64::try_from(value).ok()),
                        i64::try_from(window.observed_at_ms).ok()?,
                    ))
                })
        })
        .collect()
}
