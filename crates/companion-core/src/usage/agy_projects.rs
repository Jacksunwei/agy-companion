use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use super::{MAX_PROJECT_PATH_LEN, format_agy_project_key};
use crate::fs_safe::{self, DirChainStatus, SymlinkPolicy};

pub const ANTIGRAVITY_APP_DATA_DIR_ENV: &str = "ANTIGRAVITY_APP_DATA_DIR";
pub const AGY_SUMMARIES_DB_FILENAME: &str = "conversation_summaries.db";
pub const MAX_AGY_PROJECT_JSON_BYTES: u64 = 1024 * 1024;
const MAX_AGY_PROJECT_FILES: usize = 2048;

#[cfg(feature = "sqlite")]
const AGY_SUMMARIES_BUSY_TIMEOUT_MS: u64 = 250;
#[cfg(feature = "sqlite")]
const AGY_SUMMARIES_QUERY_CHUNK_SIZE: usize = 200;
#[cfg(feature = "sqlite")]
const MAX_AGY_SUMMARIES_CACHE_ROWS: usize = 10_000;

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
            .join(AGY_SUMMARIES_DB_FILENAME),
    )
}

fn normalized_dedup_key(path: &Path) -> String {
    let norm = fs_safe::normalize_path(path);
    #[cfg(windows)]
    {
        norm.to_string_lossy().to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        norm.to_string_lossy().into_owned()
    }
}

fn push_unique_db_path(out: &mut Vec<PathBuf>, seen: &mut HashSet<String>, path: PathBuf) {
    let norm = fs_safe::normalize_path(&path);
    let key = normalized_dedup_key(&norm);
    if seen.insert(key) {
        out.push(norm);
    }
}

fn is_safe_app_data_dir(dir: &Path, home_dir: Option<&Path>) -> bool {
    if !dir.is_absolute() || fs_safe::validate_path(dir).is_err() {
        return false;
    }
    let norm_dir = fs_safe::normalize_path(dir);
    if fs_safe::inspect_existing_dir(&norm_dir).is_err() {
        return false;
    }
    if let Some(home) = home_dir
        && fs_safe::validate_path(home).is_ok()
    {
        let gemini_root = fs_safe::normalize_path(&home.join(".gemini"));
        if let Ok(rel) = norm_dir.strip_prefix(&gemini_root) {
            let mut segs: Vec<String> = Vec::new();
            for comp in rel.components() {
                match comp {
                    Component::Normal(s) => {
                        let Some(text) = s.to_str() else {
                            return false;
                        };
                        segs.push(text.to_owned());
                    }
                    _ => return false,
                }
            }
            let seg_refs: Vec<&str> = segs.iter().map(String::as_str).collect();
            return matches!(
                fs_safe::inspect_gemini_dir_chain(home, &seg_refs),
                Ok(DirChainStatus::SafeDir | DirChainStatus::Missing)
            );
        }
    }
    true
}

/// Pure, testable multi-source `conversation_summaries.db` resolver ordered by precedence:
/// 1. `$ANTIGRAVITY_APP_DATA_DIR/conversation_summaries.db` (absolute, C5 non-symlink dir)
/// 2. `~/.gemini/antigravity-cli/conversation_summaries.db` (C5 symlink chain validated)
/// 3. `~/.gemini/antigravity/conversation_summaries.db` (C5 symlink chain validated)
pub fn default_agy_summaries_dbs_from(
    app_data_dir: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Some(raw_dir) = app_data_dir {
        let lossy = raw_dir.to_string_lossy();
        let trimmed = lossy.trim();
        if !trimmed.is_empty() {
            let candidate_dir = PathBuf::from(trimmed);
            if is_safe_app_data_dir(&candidate_dir, home_dir) {
                push_unique_db_path(
                    &mut out,
                    &mut seen,
                    candidate_dir.join(AGY_SUMMARIES_DB_FILENAME),
                );
            }
        }
    }

    if let Some(home) = home_dir
        && fs_safe::validate_path(home).is_ok()
    {
        for subdir in ["antigravity-cli", "antigravity"] {
            if matches!(
                fs_safe::inspect_gemini_dir_chain(home, &[subdir]),
                Ok(DirChainStatus::SafeDir | DirChainStatus::Missing)
            ) {
                push_unique_db_path(
                    &mut out,
                    &mut seen,
                    home.join(".gemini")
                        .join(subdir)
                        .join(AGY_SUMMARIES_DB_FILENAME),
                );
            }
        }
    }

    out
}

/// Returns the ordered, deduplicated list of `conversation_summaries.db` paths for
/// `$ANTIGRAVITY_APP_DATA_DIR`, `~/.gemini/antigravity-cli/`, and `~/.gemini/antigravity/`,
/// rejecting unsafe symlinks per Charter `C5`.
///
/// Only invoke from production CLI/sidecar entrypoints — never inside default query helpers
/// or tests, so tests remain 100% hermetic.
pub fn default_agy_summaries_dbs() -> Vec<PathBuf> {
    let app_data_dir = std::env::var_os(ANTIGRAVITY_APP_DATA_DIR_ENV);
    let home_dir = fs_safe::default_home_dir();
    default_agy_summaries_dbs_from(app_data_dir.as_deref(), home_dir.as_deref())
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
fn open_readonly_summaries_db(summaries_db: &Path) -> Option<rusqlite::Connection> {
    use std::time::Duration;

    use rusqlite::{Connection, OpenFlags};

    if summaries_db
        .parent()
        .is_some_and(|parent| fs_safe::inspect_existing_dir(parent).is_err())
    {
        return None;
    }

    let Ok(Some(_)) = super::sqlite::validate_sqlite_paths(summaries_db) else {
        return None;
    };

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(summaries_db, flags) else {
        return None;
    };
    if conn
        .busy_timeout(Duration::from_millis(AGY_SUMMARIES_BUSY_TIMEOUT_MS))
        .is_err()
    {
        return None;
    }
    if conn.execute_batch("PRAGMA query_only = ON;").is_err() {
        return None;
    }
    Some(conn)
}

#[cfg(feature = "sqlite")]
pub fn load_conversation_agy_projects(
    summaries_db: &Path,
    conversation_ids: &[String],
) -> HashMap<String, String> {
    use rusqlite::params_from_iter;

    if conversation_ids.is_empty() {
        return HashMap::new();
    }

    let Some(conn) = open_readonly_summaries_db(summaries_db) else {
        return HashMap::new();
    };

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

/// Queries multiple `conversation_summaries.db` files in priority order, preserving the
/// first authoritative `agy:<project_id>` resolved for each conversation ID and skipping
/// later databases once all IDs are resolved.
#[cfg(feature = "sqlite")]
pub fn load_conversation_agy_projects_from_dbs(
    summaries_dbs: &[PathBuf],
    conversation_ids: &[String],
) -> HashMap<String, String> {
    if summaries_dbs.is_empty() || conversation_ids.is_empty() {
        return HashMap::new();
    }

    let mut resolved = HashMap::new();
    let mut remaining: Vec<String> = Vec::with_capacity(conversation_ids.len());
    let mut seen = HashSet::with_capacity(conversation_ids.len());
    for cid in conversation_ids {
        if seen.insert(cid.as_str()) {
            remaining.push(cid.clone());
        }
    }

    for db_path in summaries_dbs {
        if remaining.is_empty() {
            break;
        }
        let partial = load_conversation_agy_projects(db_path, &remaining);
        if partial.is_empty() {
            continue;
        }
        for (cid, agy_key) in partial {
            resolved.entry(cid).or_insert(agy_key);
        }
        remaining.retain(|cid| !resolved.contains_key(cid));
    }

    resolved
}

/// Queries all `(conversation_id, project_id)` mappings across `summaries_dbs` in priority
/// order (earlier DBs take precedence), strictly bounded and read-only (`C1`/`C5`).
#[cfg(feature = "sqlite")]
pub fn load_all_conversation_agy_projects_from_dbs(
    summaries_dbs: &[PathBuf],
) -> HashMap<String, String> {
    let mut resolved = HashMap::new();
    for db_path in summaries_dbs {
        let Some(conn) = open_readonly_summaries_db(db_path) else {
            continue;
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT conversation_id, project_id \
             FROM conversation_summaries \
             WHERE project_id != '' \
             LIMIT ?1",
        ) else {
            continue;
        };
        let limit = i64::try_from(MAX_AGY_SUMMARIES_CACHE_ROWS).unwrap_or(10_000);
        let Ok(rows) = stmt.query_map([limit], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) else {
            continue;
        };
        for row in rows {
            let Ok((cid, raw_project_id)) = row else {
                continue;
            };
            if let Some(agy_key) = format_agy_project_key(&raw_project_id) {
                resolved.entry(cid).or_insert(agy_key);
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

    #[test]
    fn default_agy_summaries_dbs_orders_dedups_and_enforces_c5_symlinks() {
        let tmp = tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let cli_dir = home.join(".gemini").join("antigravity-cli");
        let desk_dir = home.join(".gemini").join("antigravity");
        let custom_dir = tmp.path().join("custom-app-data");
        fs::create_dir_all(&cli_dir).expect("mkdir cli");
        fs::create_dir_all(&desk_dir).expect("mkdir desk");
        fs::create_dir_all(&custom_dir).expect("mkdir custom");

        // 1. Default order without env override: antigravity-cli -> antigravity.
        assert_eq!(
            default_agy_summaries_dbs_from(None, Some(&home)),
            vec![
                cli_dir.join(AGY_SUMMARIES_DB_FILENAME),
                desk_dir.join(AGY_SUMMARIES_DB_FILENAME),
            ]
        );

        // 2. Relative or whitespace-only ANTIGRAVITY_APP_DATA_DIR is ignored; valid absolute prepended.
        assert_eq!(
            default_agy_summaries_dbs_from(Some(OsStr::new("relative/dir")), Some(&home)),
            vec![
                cli_dir.join(AGY_SUMMARIES_DB_FILENAME),
                desk_dir.join(AGY_SUMMARIES_DB_FILENAME),
            ]
        );
        assert_eq!(
            default_agy_summaries_dbs_from(Some(custom_dir.as_os_str()), Some(&home)),
            vec![
                custom_dir.join(AGY_SUMMARIES_DB_FILENAME),
                cli_dir.join(AGY_SUMMARIES_DB_FILENAME),
                desk_dir.join(AGY_SUMMARIES_DB_FILENAME),
            ]
        );

        // 3. Deduplicates when ANTIGRAVITY_APP_DATA_DIR equals ~/.gemini/antigravity-cli.
        assert_eq!(
            default_agy_summaries_dbs_from(Some(cli_dir.as_os_str()), Some(&home)),
            vec![
                cli_dir.join(AGY_SUMMARIES_DB_FILENAME),
                desk_dir.join(AGY_SUMMARIES_DB_FILENAME),
            ]
        );

        // 4. Rejects symlinked ANTIGRAVITY_APP_DATA_DIR and symlinked subdirs beneath ~/.gemini (C5).
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let sym_custom = tmp.path().join("sym-custom");
            symlink(&custom_dir, &sym_custom).expect("sym custom");
            assert_eq!(
                default_agy_summaries_dbs_from(Some(sym_custom.as_os_str()), Some(&home)),
                vec![
                    cli_dir.join(AGY_SUMMARIES_DB_FILENAME),
                    desk_dir.join(AGY_SUMMARIES_DB_FILENAME),
                ]
            );

            let home_sym_sub = tmp.path().join("home-sym-sub");
            fs::create_dir_all(home_sym_sub.join(".gemini").join("antigravity"))
                .expect("mkdir desk2");
            symlink(
                &custom_dir,
                home_sym_sub.join(".gemini").join("antigravity-cli"),
            )
            .expect("sym antigravity-cli");
            assert_eq!(
                default_agy_summaries_dbs_from(None, Some(&home_sym_sub)),
                vec![
                    home_sym_sub
                        .join(".gemini")
                        .join("antigravity")
                        .join(AGY_SUMMARIES_DB_FILENAME)
                ]
            );

            // Relocated real ~/.gemini symlink IS allowed by C5 while keeping subdirs non-symlink.
            let relocated = tmp.path().join("relocated-gemini");
            fs::create_dir_all(relocated.join("antigravity-cli")).expect("mkdir reloc cli");
            let home_reloc = tmp.path().join("home-reloc");
            fs::create_dir_all(&home_reloc).expect("mkdir home reloc");
            symlink(&relocated, home_reloc.join(".gemini")).expect("sym .gemini");
            assert_eq!(
                default_agy_summaries_dbs_from(None, Some(&home_reloc)),
                vec![
                    home_reloc
                        .join(".gemini")
                        .join("antigravity-cli")
                        .join(AGY_SUMMARIES_DB_FILENAME),
                    home_reloc
                        .join(".gemini")
                        .join("antigravity")
                        .join(AGY_SUMMARIES_DB_FILENAME),
                ]
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn load_conversation_agy_projects_from_dbs_preserves_precedence_and_reads_all() {
        use rusqlite::Connection;

        let tmp = tempdir().expect("tempdir");
        let db1 = tmp.path().join("cli.db");
        let db2 = tmp.path().join("desk.db");

        let c1 = Connection::open(&db1).expect("open db1");
        c1.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, project_id TEXT NOT NULL);
             INSERT INTO conversation_summaries VALUES ('c_both', 'proj-cli'), ('c_cli', 'proj-cli-only');",
        )
        .expect("seed db1");
        let c2 = Connection::open(&db2).expect("open db2");
        c2.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, project_id TEXT NOT NULL);
             INSERT INTO conversation_summaries VALUES ('c_both', 'proj-desk'), ('c_desk', 'proj-desk-only');",
        )
        .expect("seed db2");

        let dbs = vec![tmp.path().join("missing.db"), db1, db2];
        let ids = vec![
            "c_both".to_string(),
            "c_cli".to_string(),
            "c_desk".to_string(),
        ];
        let partial = load_conversation_agy_projects_from_dbs(&dbs, &ids);
        assert_eq!(
            partial.get("c_both").map(String::as_str),
            Some("agy:proj-cli")
        );
        assert_eq!(
            partial.get("c_cli").map(String::as_str),
            Some("agy:proj-cli-only")
        );
        assert_eq!(
            partial.get("c_desk").map(String::as_str),
            Some("agy:proj-desk-only")
        );

        let all = load_all_conversation_agy_projects_from_dbs(&dbs);
        assert_eq!(all, partial);
    }
}
