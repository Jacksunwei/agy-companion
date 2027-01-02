mod maintenance;
mod migrations;
mod normalize;
mod reads;
mod schema;
mod writes;

#[cfg(test)]
mod tests;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};

use super::{USAGE_DB_FILENAME, USAGE_DB_SCHEMA_VERSION, UsageEvent, UsageSink};
use crate::config::CoreError;
use crate::fs_safe::{self, FsError, OpenRegularMode};

pub(super) const SQLITE_BUSY_TIMEOUT_MS: u64 = 5_000;
const SQLITE_INIT_BUSY_RETRIES: u32 = 16;
const SIDECAR_TIGHTEN_MAX_ATTEMPTS: usize = 6;
const SIDECAR_TIGHTEN_RETRY_DELAY: Duration = Duration::from_millis(5);

fn is_transient_sidecar_io_error_with_platform(source: &std::io::Error, is_windows: bool) -> bool {
    source.kind() == std::io::ErrorKind::NotFound
        || (is_windows && matches!(source.raw_os_error(), Some(5 | 32)))
}

fn validate_sidecar_with_retry_inner<F, S>(
    path: &Path,
    mut inspect_fn: F,
    mut sleep_fn: S,
    is_windows: bool,
) -> Result<(), CoreError>
where
    F: FnMut(&Path, Option<u64>) -> Result<Option<fs::Metadata>, FsError>,
    S: FnMut(Duration),
{
    for attempt in 1..=SIDECAR_TIGHTEN_MAX_ATTEMPTS {
        match inspect_fn(path, None) {
            Ok(_) => return Ok(()),
            Err(FsError::ConcurrentModification { .. })
                if attempt < SIDECAR_TIGHTEN_MAX_ATTEMPTS =>
            {
                sleep_fn(SIDECAR_TIGHTEN_RETRY_DELAY * u32::try_from(attempt).unwrap_or(1));
            }
            Err(FsError::Io { ref source, .. })
                if is_transient_sidecar_io_error_with_platform(source, is_windows)
                    && attempt < SIDECAR_TIGHTEN_MAX_ATTEMPTS =>
            {
                sleep_fn(SIDECAR_TIGHTEN_RETRY_DELAY * u32::try_from(attempt).unwrap_or(1));
            }
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!("SIDECAR_TIGHTEN_MAX_ATTEMPTS >= 1 always returns inside loop")
}

fn validate_sidecar_with_retry<F, S>(
    path: &Path,
    inspect_fn: F,
    sleep_fn: S,
) -> Result<(), CoreError>
where
    F: FnMut(&Path, Option<u64>) -> Result<Option<fs::Metadata>, FsError>,
    S: FnMut(Duration),
{
    validate_sidecar_with_retry_inner(path, inspect_fn, sleep_fn, cfg!(windows))
}

pub struct SqliteUsageSink {
    usage_dir: PathBuf,
    db_path: PathBuf,
    conn: Mutex<Option<Connection>>,
}

impl fmt::Debug for SqliteUsageSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteUsageSink")
            .field("usage_dir", &self.usage_dir)
            .field("db_path", &self.db_path)
            .finish_non_exhaustive()
    }
}

fn u64_to_sqlite_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub(super) fn sqlite_i64_to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

pub(crate) fn db_error(db_path: &Path, err: impl fmt::Display) -> CoreError {
    CoreError::UsageDatabase {
        path: db_path.to_path_buf(),
        reason: err.to_string(),
    }
}

pub(super) fn sqlite_related_paths(db_path: &Path) -> [PathBuf; 4] {
    [
        db_path.to_path_buf(),
        fs_safe::append_os_suffix(db_path, "-wal"),
        fs_safe::append_os_suffix(db_path, "-shm"),
        fs_safe::append_os_suffix(db_path, "-journal"),
    ]
}

pub(crate) fn validate_sqlite_paths(db_path: &Path) -> Result<Option<fs::Metadata>, CoreError> {
    let paths = sqlite_related_paths(db_path);
    // Keep the main `.db` file strict 1-shot fail-closed; retry only ephemeral sidecars
    // (`-wal`, `-shm`, `-journal`) on ConcurrentModification or transient NotFound
    // (plus Win32 ERROR_ACCESS_DENIED / ERROR_SHARING_VIOLATION on Windows DELETE_PENDING).
    let db_meta = fs_safe::inspect_regular_file_if_exists(&paths[0], None)?;
    for sidecar in &paths[1..] {
        validate_sidecar_with_retry(
            sidecar,
            fs_safe::inspect_regular_file_if_exists,
            std::thread::sleep,
        )?;
    }
    Ok(db_meta)
}

pub(super) fn check_schema_version(db_path: &Path, version: u32) -> Result<(), CoreError> {
    if version > USAGE_DB_SCHEMA_VERSION {
        return Err(CoreError::UsageDatabase {
            path: db_path.to_path_buf(),
            reason: format!(
                "unsupported usage database schema version {version} (supported: {USAGE_DB_SCHEMA_VERSION})"
            ),
        });
    }
    Ok(())
}

pub(super) fn read_user_version_with_busy_retry(
    db_path: &Path,
    conn: &Connection,
) -> Result<u32, CoreError> {
    let mut last_busy = None;
    for attempt in 0..SQLITE_INIT_BUSY_RETRIES {
        match conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0)) {
            Ok(raw) => {
                return u32::try_from(raw).map_err(|_| {
                    db_error(
                        db_path,
                        format!("invalid negative or out-of-range user_version {raw}"),
                    )
                });
            }
            Err(err) if is_busy_or_locked(&err) => {
                last_busy = Some(err);
                std::thread::sleep(Duration::from_millis(5 * u64::from(attempt + 1)));
            }
            Err(err) => return Err(db_error(db_path, err)),
        }
    }
    Err(db_error(
        db_path,
        last_busy.expect("SQLITE_INIT_BUSY_RETRIES > 0 guarantees a busy error"),
    ))
}

fn is_busy_or_locked(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn should_invalidate_connection(err: &rusqlite::Error) -> bool {
    !matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::ConstraintViolation)
    )
}

fn tighten_sidecar_with_retry<F, S>(
    path: &Path,
    mut tighten_fn: F,
    mut sleep_fn: S,
    tolerate_exhausted_concurrent_mod: bool,
) -> Result<(), CoreError>
where
    F: FnMut(&Path) -> Result<(), FsError>,
    S: FnMut(Duration),
{
    for attempt in 1..=SIDECAR_TIGHTEN_MAX_ATTEMPTS {
        match tighten_fn(path) {
            Ok(()) => return Ok(()),
            Err(FsError::ConcurrentModification { .. })
                if attempt < SIDECAR_TIGHTEN_MAX_ATTEMPTS =>
            {
                sleep_fn(SIDECAR_TIGHTEN_RETRY_DELAY);
            }
            Err(FsError::ConcurrentModification { .. }) if tolerate_exhausted_concurrent_mod => {
                tracing::debug!(
                    path = %path.display(),
                    attempts = SIDECAR_TIGHTEN_MAX_ATTEMPTS,
                    "ephemeral SQLite sidecar rotated concurrently during post-commit permission tighten"
                );
                return Ok(());
            }
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!("SIDECAR_TIGHTEN_MAX_ATTEMPTS >= 1 always returns inside loop")
}

impl SqliteUsageSink {
    pub fn new(usage_dir: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let usage_dir = usage_dir.into();
        fs_safe::validate_path(&usage_dir)?;
        // Reject symlink usage directories eagerly while preserving lazy NotDirectory rejection
        // until first record/read operation.
        match fs_safe::inspect_existing_dir(&usage_dir) {
            Ok(_) | Err(FsError::NotDirectory { .. }) => {}
            Err(err) => return Err(err.into()),
        }
        let db_path = usage_dir.join(USAGE_DB_FILENAME);
        Ok(Self {
            usage_dir,
            db_path,
            conn: Mutex::new(None),
        })
    }

    pub fn usage_dir(&self) -> &Path {
        &self.usage_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn db_error(&self, err: impl fmt::Display) -> CoreError {
        db_error(&self.db_path, err)
    }

    fn sqlite_related_paths(&self) -> [PathBuf; 4] {
        sqlite_related_paths(&self.db_path)
    }

    fn validate_sqlite_paths(&self) -> Result<Option<fs::Metadata>, CoreError> {
        validate_sqlite_paths(&self.db_path)
    }

    fn tighten_sqlite_file_permissions(&self, post_commit: bool) -> Result<(), CoreError> {
        let paths = self.sqlite_related_paths();
        // Keep `usage.db` (`paths[0]`) strict 1-shot fail-closed on any error.
        fs_safe::tighten_regular_file_mode_0600(&paths[0])?;
        // Ephemeral sidecars (`-wal`, `-shm`, `-journal`) can be unlinked/recreated by SQLite
        // across concurrent connections; retry ONLY on ConcurrentModification,
        // still failing closed immediately on SymlinkRejected / NotRegularFile / IO errors.
        for sidecar in &paths[1..] {
            tighten_sidecar_with_retry(
                sidecar,
                fs_safe::tighten_regular_file_mode_0600,
                std::thread::sleep,
                post_commit,
            )?;
        }
        Ok(())
    }

    fn check_schema_version(&self, version: u32) -> Result<(), CoreError> {
        check_schema_version(&self.db_path, version)
    }

    fn read_user_version(&self, conn: &Connection) -> Result<u32, CoreError> {
        let raw: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|err| self.db_error(err))?;
        u32::try_from(raw).map_err(|_| {
            self.db_error(format!(
                "invalid negative or out-of-range user_version {raw}"
            ))
        })
    }

    fn read_user_version_with_busy_retry(&self, conn: &Connection) -> Result<u32, CoreError> {
        read_user_version_with_busy_retry(&self.db_path, conn)
    }

    fn open_rw_connection(&self) -> Result<Connection, CoreError> {
        self.open_rw_connection_with_normalize_count()
            .map(|(conn, _)| conn)
    }

    fn open_rw_connection_with_normalize_count(&self) -> Result<(Connection, usize), CoreError> {
        fs_safe::ensure_dir_no_symlink(&self.usage_dir, 0o700)?;
        let _ = self.validate_sqlite_paths()?;
        let _ = fs_safe::open_verified_regular_file_0600(
            &self.db_path,
            OpenRegularMode::ReadWriteCreate,
        )?;

        // Explicitly omit SQLITE_OPEN_CREATE and SQLITE_OPEN_URI so SQLite only
        // opens the pre-verified regular file path verbatim.
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut conn =
            Connection::open_with_flags(&self.db_path, flags).map_err(|err| self.db_error(err))?;
        self.configure_and_migrate(&mut conn)?;
        let updated = self.normalize_historical_rows_on_connection(&mut conn)?;
        self.apply_usage_migrations_on_connection(&mut conn)?;
        self.tighten_sqlite_file_permissions(false)?;
        Ok((conn, updated))
    }
}

impl UsageSink for SqliteUsageSink {
    fn record(&self, event: UsageEvent) {
        if let Err(err) = self.record_checked(&event) {
            tracing::warn!(error = %err, "failed to record usage event to SQLite sink");
        }
    }
}
