use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};

use super::{
    CodexRateLimitObservation, CodexRateLimitWindow, CodexRateLimitsSnapshot, CodexSignInBinding,
};
use crate::config::CoreError;
use crate::fs_safe::{self, FsError, OpenRegularMode};
use crate::usage::sqlite::{db_error, validate_sqlite_paths};

const DB_NAME: &str = "codex-quota.db";
const SCHEMA_VERSION: u32 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);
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
        let query = || -> rusqlite::Result<Option<CodexRateLimitsSnapshot>> {
            let mut stmt = conn.prepare(
                "SELECT window, used_percent, resets_at, observed_at_ms
                 FROM quota_windows WHERE binding = ?1",
            )?;
            let mut rows = stmt.query([binding.0.as_slice()])?;
            let mut snapshot = CodexRateLimitsSnapshot::default();
            while let Some(row) = rows.next()? {
                let used_percent = row.get(1)?;
                let Ok(observed_at_ms) = u64::try_from(row.get::<_, i64>(3)?) else {
                    continue;
                };
                if !(0.0..=100.0).contains(&used_percent) {
                    continue;
                }
                let resets_at = row
                    .get::<_, Option<i64>>(2)?
                    .filter(|&value| value > 0)
                    .map(|value| value as u64);
                let window = CodexRateLimitWindow {
                    used_percent,
                    resets_at,
                    observed_at_ms,
                };
                match row.get(0)? {
                    FIVE_HOUR => snapshot.five_hour = Some(window),
                    WEEKLY => snapshot.weekly = Some(window),
                    _ => continue,
                }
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
            .join(DB_NAME);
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
        verify_identity(&self.db_path, &self.identity)?;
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
        if changed > 0 {
            // Eviction uses the same ordering so a delayed, superseded writer cannot bump newer
            // sign-ins by replaying a retired binding whose rows were already removed.
            tx.execute(PRUNE_BINDINGS, [RETAINED_BINDINGS])
                .map_err(err)?;
        }
        tx.commit().map_err(err)
    }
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
    // On platforms without stable file identity in std, the path guards and SQLite's own
    // handle/locking semantics are still enforced.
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
