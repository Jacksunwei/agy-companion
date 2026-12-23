use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use super::{
    OLLAMA_QUOTA_DB_FILENAME, OllamaBalanceSnapshot, OllamaIncludedUsdBalance,
    OllamaLegacyQuotaWindow, OllamaQuotaRecord,
};
use crate::config::CoreError;
use crate::fs_safe::{self, FsError, OpenRegularMode};
use crate::usage::sqlite::{db_error, validate_sqlite_paths};

const SCHEMA_VERSION: u32 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);
const MAX_ERROR_CHARS: usize = 256;

const SCHEMA: &str = "
    CREATE TABLE ollama_quota (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        included_balance_usd REAL CHECK (included_balance_usd IS NULL OR included_balance_usd >= 0),
        included_allowance_usd REAL CHECK (included_allowance_usd IS NULL OR included_allowance_usd >= 0),
        included_period_from TEXT,
        included_period_until TEXT,
        purchased_balance_usd REAL CHECK (purchased_balance_usd IS NULL OR purchased_balance_usd >= 0),
        session_remaining_percent REAL CHECK (session_remaining_percent IS NULL OR session_remaining_percent BETWEEN 0 AND 100),
        session_resets_at TEXT,
        weekly_remaining_percent REAL CHECK (weekly_remaining_percent IS NULL OR weekly_remaining_percent BETWEEN 0 AND 100),
        weekly_resets_at TEXT,
        plan_tier TEXT,
        fetched_at_ms INTEGER CHECK (fetched_at_ms IS NULL OR fetched_at_ms >= 0),
        next_allowed_poll_at_ms INTEGER NOT NULL CHECK (next_allowed_poll_at_ms >= 0),
        last_error TEXT,
        last_attempt_at_ms INTEGER CHECK (last_attempt_at_ms IS NULL OR last_attempt_at_ms >= 0)
    ) STRICT, WITHOUT ROWID;";

const UPSERT_SUCCESS: &str = "
    INSERT INTO ollama_quota (
        id,
        included_balance_usd,
        included_allowance_usd,
        included_period_from,
        included_period_until,
        purchased_balance_usd,
        session_remaining_percent,
        session_resets_at,
        weekly_remaining_percent,
        weekly_resets_at,
        plan_tier,
        fetched_at_ms,
        next_allowed_poll_at_ms,
        last_error,
        last_attempt_at_ms
    )
    VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?11)
    ON CONFLICT (id) DO UPDATE SET
        included_balance_usd = excluded.included_balance_usd,
        included_allowance_usd = excluded.included_allowance_usd,
        included_period_from = excluded.included_period_from,
        included_period_until = excluded.included_period_until,
        purchased_balance_usd = excluded.purchased_balance_usd,
        session_remaining_percent = excluded.session_remaining_percent,
        session_resets_at = excluded.session_resets_at,
        weekly_remaining_percent = excluded.weekly_remaining_percent,
        weekly_resets_at = excluded.weekly_resets_at,
        plan_tier = excluded.plan_tier,
        fetched_at_ms = excluded.fetched_at_ms,
        next_allowed_poll_at_ms = excluded.next_allowed_poll_at_ms,
        last_error = NULL,
        last_attempt_at_ms = excluded.last_attempt_at_ms
    WHERE excluded.fetched_at_ms >= COALESCE(ollama_quota.fetched_at_ms, 0)";

const UPSERT_ERROR_COOLDOWN: &str = "
    INSERT INTO ollama_quota (
        id,
        next_allowed_poll_at_ms,
        last_error,
        last_attempt_at_ms
    )
    VALUES (1, ?1, ?2, ?3)
    ON CONFLICT (id) DO UPDATE SET
        next_allowed_poll_at_ms = MAX(ollama_quota.next_allowed_poll_at_ms, excluded.next_allowed_poll_at_ms),
        last_error = excluded.last_error,
        last_attempt_at_ms = excluded.last_attempt_at_ms";

/// A disposable `0600` SQLite cache beside `usage.db` for Ollama Cloud balance/quota state and
/// persisted poll cooldowns. Reading never creates the directory or database.
#[derive(Debug, Clone)]
pub struct OllamaQuotaStore {
    usage_dir: PathBuf,
    db_path: PathBuf,
}

impl OllamaQuotaStore {
    pub fn new(usage_dir: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let usage_dir = usage_dir.into();
        fs_safe::inspect_existing_dir(&usage_dir)?;
        let db_path = usage_dir.join(OLLAMA_QUOTA_DB_FILENAME);
        Ok(Self { usage_dir, db_path })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn read(&self) -> Result<Option<OllamaQuotaRecord>, CoreError> {
        if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
            return Ok(None);
        }
        let Some(identity) = validate_sqlite_paths(&self.db_path)? else {
            return Ok(None);
        };
        let conn = self.open(&identity, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if schema_version(&self.db_path, &conn)? == 0 {
            return Ok(None);
        }
        let query = || -> rusqlite::Result<Option<OllamaQuotaRecord>> {
            conn.query_row(
                "SELECT
                    included_balance_usd,
                    included_allowance_usd,
                    included_period_from,
                    included_period_until,
                    purchased_balance_usd,
                    session_remaining_percent,
                    session_resets_at,
                    weekly_remaining_percent,
                    weekly_resets_at,
                    plan_tier,
                    fetched_at_ms,
                    next_allowed_poll_at_ms,
                    last_error,
                    last_attempt_at_ms
                 FROM ollama_quota
                 WHERE id = 1",
                [],
                |row| {
                    let included_balance: Option<f64> = row.get(0)?;
                    let included_allowance: Option<f64> = row.get(1)?;
                    let included_period_from: Option<String> = row.get(2)?;
                    let included_period_until: Option<String> = row.get(3)?;
                    let purchased_balance_usd: Option<f64> = row
                        .get::<_, Option<f64>>(4)?
                        .filter(|v| v.is_finite() && *v >= 0.0);
                    let session_pct: Option<f64> = row
                        .get::<_, Option<f64>>(5)?
                        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
                    let session_resets_at: Option<String> = row.get(6)?;
                    let weekly_pct: Option<f64> = row
                        .get::<_, Option<f64>>(7)?
                        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
                    let weekly_resets_at: Option<String> = row.get(8)?;
                    let plan_tier: Option<String> = row.get(9)?;
                    let fetched_at_ms = row
                        .get::<_, Option<i64>>(10)?
                        .and_then(|v| u64::try_from(v).ok());
                    let next_allowed_poll_at_ms =
                        u64::try_from(row.get::<_, i64>(11)?).unwrap_or(0);
                    let last_error: Option<String> = row.get(12)?;
                    let last_attempt_at_ms = row
                        .get::<_, Option<i64>>(13)?
                        .and_then(|v| u64::try_from(v).ok());

                    let included = match (included_balance, included_allowance) {
                        (Some(balance_usd), Some(allowance_usd))
                            if balance_usd.is_finite()
                                && balance_usd >= 0.0
                                && allowance_usd.is_finite()
                                && allowance_usd >= 0.0 =>
                        {
                            Some(OllamaIncludedUsdBalance {
                                balance_usd,
                                allowance_usd,
                                period_from: included_period_from,
                                period_until: included_period_until,
                            })
                        }
                        _ => None,
                    };
                    let session = session_pct.map(|remaining_percent| OllamaLegacyQuotaWindow {
                        remaining_percent,
                        resets_at: session_resets_at,
                    });
                    let weekly = weekly_pct.map(|remaining_percent| OllamaLegacyQuotaWindow {
                        remaining_percent,
                        resets_at: weekly_resets_at,
                    });

                    let has_snapshot = fetched_at_ms.is_some()
                        || included.is_some()
                        || purchased_balance_usd.is_some()
                        || session.is_some()
                        || weekly.is_some()
                        || plan_tier.is_some();
                    let snapshot = has_snapshot.then_some(OllamaBalanceSnapshot {
                        included,
                        purchased_balance_usd,
                        session,
                        weekly,
                        plan_tier,
                    });

                    Ok(OllamaQuotaRecord {
                        snapshot,
                        fetched_at_ms,
                        next_allowed_poll_at_ms,
                        last_error,
                        last_attempt_at_ms,
                    })
                },
            )
            .optional()
        };
        query().map_err(|err| db_error(&self.db_path, err))
    }

    pub fn record_success(
        &self,
        snapshot: &OllamaBalanceSnapshot,
        fetched_at_ms: u64,
        next_allowed_poll_at_ms: u64,
    ) -> Result<(), CoreError> {
        validate_snapshot(&self.db_path, snapshot)?;
        let fetched_at_i64 = i64::try_from(fetched_at_ms)
            .map_err(|_| db_error(&self.db_path, "fetched_at_ms out of i64 range"))?;
        let next_poll_i64 = i64::try_from(next_allowed_poll_at_ms)
            .map_err(|_| db_error(&self.db_path, "next_allowed_poll_at_ms out of i64 range"))?;

        let (mut conn, _identity) = self.open_or_init_rw()?;
        let err = |err| db_error(&self.db_path, err);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        ensure_schema(&self.db_path, &tx)?;

        tx.execute(
            UPSERT_SUCCESS,
            params![
                snapshot.included.as_ref().map(|i| i.balance_usd),
                snapshot.included.as_ref().map(|i| i.allowance_usd),
                snapshot
                    .included
                    .as_ref()
                    .and_then(|i| i.period_from.as_deref()),
                snapshot
                    .included
                    .as_ref()
                    .and_then(|i| i.period_until.as_deref()),
                snapshot.purchased_balance_usd,
                snapshot.session.as_ref().map(|s| s.remaining_percent),
                snapshot
                    .session
                    .as_ref()
                    .and_then(|s| s.resets_at.as_deref()),
                snapshot.weekly.as_ref().map(|w| w.remaining_percent),
                snapshot
                    .weekly
                    .as_ref()
                    .and_then(|w| w.resets_at.as_deref()),
                snapshot.plan_tier.as_deref(),
                fetched_at_i64,
                next_poll_i64,
            ],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub fn record_error_cooldown(
        &self,
        attempt_at_ms: u64,
        next_allowed_poll_at_ms: u64,
        error: &str,
    ) -> Result<(), CoreError> {
        let attempt_at_i64 = i64::try_from(attempt_at_ms)
            .map_err(|_| db_error(&self.db_path, "attempt_at_ms out of i64 range"))?;
        let next_poll_i64 = i64::try_from(next_allowed_poll_at_ms)
            .map_err(|_| db_error(&self.db_path, "next_allowed_poll_at_ms out of i64 range"))?;
        let sanitized_error = sanitize_error_message(error);

        let (mut conn, _identity) = self.open_or_init_rw()?;
        let err = |err| db_error(&self.db_path, err);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        ensure_schema(&self.db_path, &tx)?;

        tx.execute(
            UPSERT_ERROR_COOLDOWN,
            params![next_poll_i64, sanitized_error, attempt_at_i64],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub fn clear(&self) -> Result<(), CoreError> {
        if fs_safe::inspect_existing_dir(&self.usage_dir)?.is_none() {
            return Ok(());
        }
        if validate_sqlite_paths(&self.db_path)?.is_none() {
            return Ok(());
        }
        let (mut conn, _identity) = self.open_or_init_rw()?;
        let err = |err| db_error(&self.db_path, err);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(err)?;
        if schema_version(&self.db_path, &tx)? == 0 {
            return Ok(());
        }
        tx.execute("DELETE FROM ollama_quota WHERE id = 1", [])
            .map_err(err)?;
        tx.commit().map_err(err)
    }

    fn open_or_init_rw(&self) -> Result<(Connection, Metadata), CoreError> {
        fs_safe::ensure_dir_no_symlink(&self.usage_dir, 0o700)?;
        validate_sqlite_paths(&self.db_path)?;
        let (_, identity) = fs_safe::open_verified_regular_file_0600(
            &self.db_path,
            OpenRegularMode::ReadWriteCreate,
        )?;
        // Keep SQLite's default rollback journal: read-only opens don't need to create WAL/SHM.
        let conn = self.open(&identity, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        Ok((conn, identity))
    }

    fn open(&self, expected: &Metadata, access: OpenFlags) -> Result<Connection, CoreError> {
        // SQLite NOFOLLOW includes ancestors on Unix. Resolve only the guarded directory so
        // standard aliases such as macOS /var work without accepting a symlinked database leaf.
        #[cfg(unix)]
        let path = self
            .usage_dir
            .canonicalize()
            .map_err(|source| FsError::Io {
                path: self.usage_dir.clone(),
                source,
            })?
            .join(OLLAMA_QUOTA_DB_FILENAME);
        #[cfg(not(unix))]
        let path = self.db_path.clone();

        if path != self.db_path {
            verify_identity(&path, expected)?;
        }
        // No CREATE or URI flags: SQLite only opens an already guarded literal path.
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
}

fn ensure_schema(path: &Path, tx: &rusqlite::Transaction<'_>) -> Result<(), CoreError> {
    if schema_version(path, tx)? == 0 {
        let err = |err| db_error(path, err);
        tx.execute_batch(SCHEMA).map_err(err)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(err)?;
    }
    Ok(())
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

fn schema_version(path: &Path, conn: &Connection) -> Result<u32, CoreError> {
    let version = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|err| db_error(path, err))?;
    if version > SCHEMA_VERSION {
        return Err(db_error(
            path,
            format!("unsupported ollama quota database version {version}"),
        ));
    }
    Ok(version)
}

fn validate_snapshot(path: &Path, snapshot: &OllamaBalanceSnapshot) -> Result<(), CoreError> {
    if let Some(ref included) = snapshot.included {
        if !included.balance_usd.is_finite() || included.balance_usd < 0.0 {
            return Err(db_error(path, "invalid included.balance_usd"));
        }
        if !included.allowance_usd.is_finite() || included.allowance_usd < 0.0 {
            return Err(db_error(path, "invalid included.allowance_usd"));
        }
    }
    if let Some(purchased) = snapshot.purchased_balance_usd
        && (!purchased.is_finite() || purchased < 0.0)
    {
        return Err(db_error(path, "invalid purchased_balance_usd"));
    }
    if let Some(ref session) = snapshot.session
        && (!session.remaining_percent.is_finite()
            || !(0.0..=100.0).contains(&session.remaining_percent))
    {
        return Err(db_error(path, "invalid session.remaining_percent"));
    }
    if let Some(ref weekly) = snapshot.weekly
        && (!weekly.remaining_percent.is_finite()
            || !(0.0..=100.0).contains(&weekly.remaining_percent))
    {
        return Err(db_error(path, "invalid weekly.remaining_percent"));
    }
    Ok(())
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
