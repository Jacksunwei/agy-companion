use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{MAX_PROJECT_PATH_LEN, format_agy_project_key};
use crate::fs_safe::{self, SymlinkPolicy};

pub const MAX_AGY_PROJECT_JSON_BYTES: u64 = 1024 * 1024;
const MAX_AGY_PROJECT_FILES: usize = 2048;

#[cfg(feature = "sqlite")]
const AGY_SUMMARIES_BUSY_TIMEOUT_MS: u64 = 250;
#[cfg(feature = "sqlite")]
const AGY_SUMMARIES_QUERY_CHUNK_SIZE: usize = 200;

/// Strict minimal allowlist DTO for Antigravity `~/.gemini/config/projects/<id>.json` files (S2).
#[derive(Debug, Default, Deserialize)]
struct AgyProjectFile {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// Returns the default Antigravity project registry directory (`~/.gemini/config/projects`).
///
/// Only invoke from production CLI/sidecar entrypoints — never inside default query helpers
/// or tests, so tests remain 100% hermetic.
pub fn default_agy_projects_dir() -> Option<PathBuf> {
    Some(
        fs_safe::default_home_dir()?
            .join(".gemini")
            .join("config")
            .join("projects"),
    )
}

/// Returns the default Antigravity conversation summaries SQLite database path
/// (`~/.gemini/antigravity/conversation_summaries.db`).
///
/// Only invoke from production CLI/sidecar entrypoints — never inside default query helpers
/// or tests, so tests remain 100% hermetic.
pub fn default_agy_summaries_db() -> Option<PathBuf> {
    Some(
        fs_safe::default_home_dir()?
            .join(".gemini")
            .join("antigravity")
            .join("conversation_summaries.db"),
    )
}

fn sanitize_project_display_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_PROJECT_PATH_LEN)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Reads `*.json` files in `projects_dir` via bounded regular-file I/O with symlink rejection (S6),
/// deserializes only `{ id, name }` (S2), and returns a map of `agy:<id> -> display_name`.
///
/// Fails open (returns an empty map or skips unreadable/malformed entries) if `projects_dir`
/// is missing, unreadable, or a symlink.
pub fn load_agy_project_names(projects_dir: &Path) -> HashMap<String, String> {
    let Ok(Some(_)) = fs_safe::inspect_existing_dir(projects_dir) else {
        return HashMap::new();
    };
    let Ok(entries) = fs::read_dir(projects_dir) else {
        return HashMap::new();
    };

    let mut names = HashMap::new();
    for entry in entries.take(MAX_AGY_PROJECT_FILES) {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let is_json = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }

        let Ok(Some((contents, _))) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_AGY_PROJECT_JSON_BYTES,
            SymlinkPolicy::Reject,
        ) else {
            continue;
        };

        let Ok(parsed) = serde_json::from_str::<AgyProjectFile>(&contents) else {
            continue;
        };
        let Some(key) = parsed.id.as_deref().and_then(format_agy_project_key) else {
            continue;
        };
        let Some(display_name) = parsed
            .name
            .as_deref()
            .and_then(sanitize_project_display_name)
        else {
            continue;
        };
        names.insert(key, display_name);
    }

    names
}

/// Queries Antigravity's `conversation_summaries.db` strictly read-only (WAL-safe, no `immutable=1`,
/// `PRAGMA query_only = ON`, short 250ms `busy_timeout`) to map `conversation_id -> agy:<project_id>`
/// for the requested `conversation_ids`.
///
/// Validates paths via `fs_safe` (rejecting symlinks/FIFOs) and fails open (returns empty or partial
/// map) if the database is missing, locked, or corrupt.
#[cfg(feature = "sqlite")]
pub fn load_conversation_agy_projects(
    summaries_db: &Path,
    conversation_ids: &[String],
) -> HashMap<String, String> {
    use std::time::Duration;

    use rusqlite::{Connection, OpenFlags, params_from_iter};

    if conversation_ids.is_empty() {
        return HashMap::new();
    }

    let Ok(Some(_)) = super::sqlite::validate_sqlite_paths(summaries_db) else {
        return HashMap::new();
    };

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(summaries_db, flags) else {
        return HashMap::new();
    };
    if conn
        .busy_timeout(Duration::from_millis(AGY_SUMMARIES_BUSY_TIMEOUT_MS))
        .is_err()
    {
        return HashMap::new();
    }
    if conn.execute_batch("PRAGMA query_only = ON;").is_err() {
        return HashMap::new();
    }

    let mut resolved = HashMap::new();
    for chunk in conversation_ids.chunks(AGY_SUMMARIES_QUERY_CHUNK_SIZE) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT conversation_id, project_id \
             FROM conversation_summaries \
             WHERE project_id != '' AND conversation_id IN ({placeholders})"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            break;
        };
        let Ok(rows) = stmt.query_map(params_from_iter(chunk.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) else {
            break;
        };
        for row in rows {
            let Ok((cid, raw_project_id)) = row else {
                continue;
            };
            if let Some(agy_key) = format_agy_project_key(&raw_project_id) {
                resolved.insert(cid, agy_key);
            }
        }
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn load_agy_project_names_reads_valid_jsons_and_skips_bad_or_symlinked_files() {
        let tmp = tempdir().expect("tempdir");
        let projects_dir = tmp.path().join("projects");
        fs::create_dir_all(&projects_dir).expect("mkdir");

        // Valid local, cloud (with slash), and built-in sentinel project files.
        fs::write(
            projects_dir.join("proj-acme-web.json"),
            r#"{"id":"proj-acme-web","name":"acme-web","extra":{"ignored":true}}"#,
        )
        .expect("write local");
        fs::write(
            projects_dir.join("proj-acme-cloud.json"),
            r#"{"id":"proj-acme-cloud","name":"acme-org/cloud-app","sidecar":{"sidecarId":"s1"}}"#,
        )
        .expect("write cloud");
        fs::write(
            projects_dir.join("outside-of-project.json"),
            r#"{"id":"outside-of-project","name":"Outside of Project"}"#,
        )
        .expect("write sentinel");

        // Invalid / malformed / non-JSON files must be skipped cleanly.
        fs::write(projects_dir.join("malformed.json"), "{not-json").expect("write malformed");
        fs::write(
            projects_dir.join("empty-name.json"),
            r#"{"id":"proj-empty","name":"   "}"#,
        )
        .expect("write empty name");
        fs::write(
            projects_dir.join("bad-id.json"),
            r#"{"id":"../escape","name":"bad"}"#,
        )
        .expect("write bad id");
        fs::write(
            projects_dir.join("notes.txt"),
            r#"{"id":"proj-ignored","name":"Ignored"}"#,
        )
        .expect("write non-json");

        // Symlinked JSON file must be rejected (S6).
        #[cfg(unix)]
        {
            let outside = tmp.path().join("outside.json");
            fs::write(&outside, r#"{"id":"proj-sym","name":"Symlinked"}"#).expect("write outside");
            std::os::unix::fs::symlink(&outside, projects_dir.join("proj-sym.json"))
                .expect("symlink");
        }

        let map = load_agy_project_names(&projects_dir);
        assert_eq!(
            map.get("agy:proj-acme-web").map(String::as_str),
            Some("acme-web")
        );
        assert_eq!(
            map.get("agy:proj-acme-cloud").map(String::as_str),
            Some("acme-org/cloud-app")
        );
        assert_eq!(
            map.get("agy:outside-of-project").map(String::as_str),
            Some("Outside of Project")
        );
        assert!(!map.contains_key("agy:proj-empty"));
        assert!(!map.contains_key("agy:proj-ignored"));
        assert!(!map.contains_key("agy:proj-sym"));
        assert_eq!(map.len(), 3);

        // Missing directory fails open to empty map.
        let missing = tmp.path().join("does-not-exist");
        assert!(load_agy_project_names(&missing).is_empty());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn load_conversation_agy_projects_reads_wal_db_read_only_and_fails_open() {
        use rusqlite::Connection;

        let tmp = tempdir().expect("tempdir");
        let db_path = tmp.path().join("conversation_summaries.db");

        // Create a WAL-mode SQLite DB matching Antigravity's conversation_summaries schema.
        let writer = Connection::open(&db_path).expect("open writer");
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE conversation_summaries (
                     conversation_id TEXT PRIMARY KEY,
                     project_id TEXT NOT NULL DEFAULT ''
                 );
                 INSERT INTO conversation_summaries (conversation_id, project_id) VALUES
                     ('conv_web_01', 'proj-acme-web'),
                     ('conv_cloud_01', 'proj-acme-cloud'),
                     ('conv_empty_01', ''),
                     ('conv_bad_01', '../bad-id');",
            )
            .expect("seed wal db");

        // Keep `writer` open to prove read-only WAL access works concurrently without blocking.
        let ids = vec![
            "conv_web_01".to_string(),
            "conv_cloud_01".to_string(),
            "conv_empty_01".to_string(),
            "conv_bad_01".to_string(),
            "conv_missing_01".to_string(),
        ];
        let map = load_conversation_agy_projects(&db_path, &ids);
        assert_eq!(
            map.get("conv_web_01").map(String::as_str),
            Some("agy:proj-acme-web")
        );
        assert_eq!(
            map.get("conv_cloud_01").map(String::as_str),
            Some("agy:proj-acme-cloud")
        );
        assert!(!map.contains_key("conv_empty_01"));
        assert!(!map.contains_key("conv_bad_01"));
        assert!(!map.contains_key("conv_missing_01"));
        drop(writer);

        // Empty input returns empty map.
        assert!(load_conversation_agy_projects(&db_path, &[]).is_empty());

        // Missing DB fails open.
        assert!(load_conversation_agy_projects(&tmp.path().join("missing.db"), &ids).is_empty());

        // Corrupt DB fails open.
        let corrupt = tmp.path().join("corrupt.db");
        fs::write(&corrupt, b"not a sqlite file").expect("write corrupt");
        assert!(load_conversation_agy_projects(&corrupt, &ids).is_empty());

        // Symlinked DB is rejected (S6).
        #[cfg(unix)]
        {
            let sym_db = tmp.path().join("symlink.db");
            std::os::unix::fs::symlink(&db_path, &sym_db).expect("symlink db");
            assert!(load_conversation_agy_projects(&sym_db, &ids).is_empty());
        }
    }
}
