use std::fs::Metadata;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use crate::config::CoreError;
use crate::fs_safe::{self, FsError, OpenRegularMode};
use crate::usage::sqlite::{db_error, validate_sqlite_paths};

pub const QUOTA_SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(5_000);
const MAX_ERROR_CHARS: usize = 256;

/// Verifies that `path` (and its ephemeral SQLite sidecars with bounded retry) still points
/// to a regular non-symlink file with the same `(dev, ino)` identity on Unix.
pub fn verify_identity(path: &Path, expected: &Metadata) -> Result<(), CoreError> {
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

/// Opens an already-guarded SQLite file with `SQLITE_OPEN_NOFOLLOW | SQLITE_OPEN_NO_MUTEX`,
/// re-verifying `(dev, ino)` before and after open and setting `busy_timeout = 5_000ms`.
/// No `SQLITE_OPEN_CREATE` or `SQLITE_OPEN_URI` flags are ever passed.
pub fn open_guarded(
    usage_dir: &Path,
    db_path: &Path,
    db_filename: &str,
    expected: &Metadata,
    access: OpenFlags,
) -> Result<Connection, CoreError> {
    // SQLite NOFOLLOW includes ancestors on Unix. Resolve only the guarded directory so
    // standard aliases such as macOS /var work without accepting a symlinked database leaf.
    #[cfg(unix)]
    let path = usage_dir
        .canonicalize()
        .map_err(|source| FsError::Io {
            path: usage_dir.to_path_buf(),
            source,
        })?
        .join(db_filename);
    #[cfg(not(unix))]
    let (path, _) = (db_path.to_path_buf(), (usage_dir, db_filename));

    if path != db_path {
        verify_identity(&path, expected)?;
    }
    let flags = access | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let conn = Connection::open_with_flags(&path, flags).map_err(|err| db_error(db_path, err))?;
    verify_identity(db_path, expected)?;
    if path != db_path {
        verify_identity(&path, expected)?;
    }
    conn.busy_timeout(QUOTA_SQLITE_BUSY_TIMEOUT)
        .map_err(|err| db_error(db_path, err))?;
    Ok(conn)
}

/// Lazily opens an existing quota DB read-only. Never creates `usage_dir` or the DB file.
pub fn open_ro_if_exists(
    usage_dir: &Path,
    db_path: &Path,
    db_filename: &str,
) -> Result<Option<Connection>, CoreError> {
    if fs_safe::inspect_existing_dir(usage_dir)?.is_none() {
        return Ok(None);
    }
    let Some(identity) = validate_sqlite_paths(db_path)? else {
        return Ok(None);
    };
    let conn = open_guarded(
        usage_dir,
        db_path,
        db_filename,
        &identity,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    Ok(Some(conn))
}

/// Ensures `usage_dir` (`0700`, non-symlink) and `db_path` (`0600`, non-symlink regular file),
/// then opens a guarded read-write SQLite connection returning `(conn, identity)`.
pub fn open_or_init_rw(
    usage_dir: &Path,
    db_path: &Path,
    db_filename: &str,
) -> Result<(Connection, Metadata), CoreError> {
    fs_safe::ensure_dir_no_symlink(usage_dir, 0o700)?;
    validate_sqlite_paths(db_path)?;
    let (_, identity) =
        fs_safe::open_verified_regular_file_0600(db_path, OpenRegularMode::ReadWriteCreate)?;
    let conn = open_guarded(
        usage_dir,
        db_path,
        db_filename,
        &identity,
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )?;
    Ok((conn, identity))
}

/// Sanitizes an error string before persisting into a quota DB (`<= 256` chars, no control chars).
pub fn sanitize_error_message(raw: &str) -> String {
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
