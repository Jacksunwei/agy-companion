use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, OpenFlags, params};
use tempfile::TempDir;

use super::schema::SCHEMA_V4_DDL;
use super::*;
use crate::config::CoreError;
use crate::fs_safe::FsError;
use crate::usage::{
    LsSyncWatermark, ObservedModel, TelemetrySource, USAGE_DB_FILENAME, USAGE_DB_SCHEMA_VERSION,
    UsageEvent, UsageRange, UsageSink,
};

fn sample_event(timestamp_utc: &str, request_id: &str) -> UsageEvent {
    UsageEvent {
        timestamp_utc: timestamp_utc.to_string(),
        request_id: request_id.to_string(),
        provider: "gemini".to_string(),
        model: "gemini-4-hydrogen".to_string(),
        input_tokens: 1200,
        output_tokens: 350,
        cached_tokens: 900,
        reasoning_tokens: 120,
        latency_ms: 842,
        source: "proxy".to_string(),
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
    }
}

fn read_all_sqlite_raw_bytes(usage_dir: &Path) -> Vec<u8> {
    let mut combined = Vec::new();
    for name in [
        "usage.db",
        "usage.db-wal",
        "usage.db-shm",
        "usage.db-journal",
    ] {
        let path = usage_dir.join(name);
        if path.is_file() {
            combined.extend_from_slice(&fs::read(&path).expect("read sqlite file bytes"));
        }
    }
    combined
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn sqlite_sink_round_trips_all_ten_fields_without_body_or_secret_content() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");
    assert_eq!(sink.usage_dir(), tmp.path());
    assert_eq!(sink.db_path(), tmp.path().join(USAGE_DB_FILENAME));
    // Lazy init: construction must not create usage.db.
    assert!(!sink.db_path().exists());

    let e1 = sample_event("2026-11-22T22:00:00Z", "req-1");
    let e2 = sample_event("2026-11-22T22:05:00Z", "req-2");
    sink.record(e1.clone());
    sink.record(e2.clone());

    assert!(sink.db_path().is_file());
    let events = sink.read_all_events().expect("read events");
    assert_eq!(events, vec![e1, e2]);

    let raw_bytes = read_all_sqlite_raw_bytes(tmp.path());
    assert!(!raw_bytes.is_empty());
    assert!(!contains_bytes(&raw_bytes, b"AIza"));
    assert!(!contains_bytes(&raw_bytes, b"prompt"));
    assert!(!contains_bytes(&raw_bytes, b"systemPrompt"));
    assert!(!contains_bytes(&raw_bytes, b"api_key"));

    // Verify PRAGMA user_version, WAL mode, and v3 schema columns directly.
    let conn = Connection::open(sink.db_path()).expect("open db");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(version, USAGE_DB_SCHEMA_VERSION);
    assert_eq!(version, 4);
    let journal_mode: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

    let mut observed_stmt = conn
        .prepare("PRAGMA table_info(observed_models)")
        .expect("observed_models table_info");
    let observed_cols: Vec<String> = observed_stmt
        .query_map([], |row| row.get(1))
        .expect("query observed_models columns")
        .map(|r| r.expect("col name"))
        .collect();
    assert_eq!(
        observed_cols,
        vec![
            "provider",
            "model",
            "compaction_limit_tokens",
            "updated_at_utc",
        ]
    );

    let mut stmt = conn
        .prepare("PRAGMA table_info(usage_events)")
        .expect("table_info");
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get(1))
        .expect("query columns")
        .map(|r| r.expect("col name"))
        .collect();
    assert_eq!(
        columns,
        vec![
            "id",
            "timestamp_utc",
            "request_id",
            "provider",
            "model",
            "input_tokens",
            "output_tokens",
            "cached_tokens",
            "reasoning_tokens",
            "latency_ms",
            "source",
            "response_id",
            "conversation_id",
            "root_conversation_id",
            "parent_conversation_id",
            "cache_write_tokens",
            "ttft_ms",
            "model_display_name",
            "telemetry_source",
            "cascade_step_index",
            "project",
        ]
    );
}

#[test]
fn sqlite_sink_enforces_0600_and_concurrent_thread_safe_writes() {
    let tmp = TempDir::new().expect("temp dir");
    let usage_subdir = tmp.path().join("nested").join("usage");
    let sink = Arc::new(SqliteUsageSink::new(&usage_subdir).expect("sink init"));
    let dyn_sink: Arc<dyn UsageSink> = sink.clone();

    let mut handles = Vec::new();
    for t in 0..8 {
        let s = dyn_sink.clone();
        handles.push(std::thread::spawn(move || {
            for i in 0..10 {
                let event = sample_event("2025-11-22T22:10:00Z", &format!("t{t}-i{i}"));
                s.record(event);
            }
        }));
    }
    for handle in handles {
        handle.join().expect("thread join");
    }

    let events = sink.read_all_events().expect("read 80 events");
    assert_eq!(events.len(), 80);
    let ids: HashSet<&str> = events.iter().map(|e| e.request_id.as_str()).collect();
    assert_eq!(ids.len(), 80);

    // Multi-instance concurrent writers against the same usage_dir.
    let multi_dir = tmp.path().join("multi_instance");
    let mut multi_handles = Vec::new();
    for w in 0..4 {
        let dir = multi_dir.clone();
        multi_handles.push(std::thread::spawn(move || {
            let writer = SqliteUsageSink::new(&dir).expect("writer init");
            for i in 0..10 {
                writer
                    .record_checked(&sample_event("2026-11-22T22:20:00Z", &format!("w{w}-i{i}")))
                    .expect("multi-instance record");
            }
        }));
    }
    for handle in multi_handles {
        handle.join().expect("multi writer join");
    }
    let reader = SqliteUsageSink::new(&multi_dir).expect("reader init");
    let multi_events = reader.read_all_events().expect("read multi events");
    assert_eq!(multi_events.len(), 40);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir_mode = fs::metadata(&usage_subdir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        // Verify 4-file symmetry: an existing loose-mode usage.db-journal is also tightened to 0600.
        let journal_path = usage_subdir.join("usage.db-journal");
        fs::write(&journal_path, b"").expect("create journal sidecar");
        fs::set_permissions(&journal_path, fs::Permissions::from_mode(0o644))
            .expect("set 0644 on journal");
        sink.record_checked(&sample_event("2025-11-22T22:15:00Z", "journal-tighten"))
            .expect("record tightens sidecar permissions");
        for name in [
            "usage.db",
            "usage.db-wal",
            "usage.db-shm",
            "usage.db-journal",
        ] {
            let path = usage_subdir.join(name);
            if path.exists() {
                let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "expected 0600 on {name}, got {mode:o}");
            }
        }
    }
}

#[test]
fn read_all_events_on_missing_db_does_not_create_files() {
    let tmp = TempDir::new().expect("temp dir");
    let missing_dir = tmp.path().join("nonexistent_usage");
    let sink = SqliteUsageSink::new(&missing_dir).expect("sink init");
    assert_eq!(
        sink.read_all_events().expect("read missing dir"),
        Vec::new()
    );
    assert!(!missing_dir.exists());

    let empty_dir = tmp.path().join("empty_usage");
    fs::create_dir(&empty_dir).expect("mkdir empty_usage");
    let empty_sink = SqliteUsageSink::new(&empty_dir).expect("empty sink init");
    assert_eq!(
        empty_sink.read_all_events().expect("read empty dir"),
        Vec::new()
    );
    assert!(!empty_dir.join(USAGE_DB_FILENAME).exists());
}

#[test]
fn sqlite_sink_rejects_future_schema_version_fail_closed() {
    for (raw_version, expected_err_substr) in [
        (5_i64, "schema version 5"),
        (-1_i64, "invalid negative or out-of-range user_version -1"),
    ] {
        let tmp = TempDir::new().expect("temp dir");
        let db_path = tmp.path().join(USAGE_DB_FILENAME);
        {
            let conn = Connection::open(&db_path).expect("create unsupported db");
            conn.execute_batch(
                "PRAGMA journal_mode = DELETE;
                 CREATE TABLE future_schema_data (id INTEGER PRIMARY KEY, note TEXT NOT NULL);
                 INSERT INTO future_schema_data (note) VALUES ('preserve-me');",
            )
            .expect("seed future schema db");
            conn.pragma_update(None, "user_version", raw_version)
                .expect("set unsupported user_version");
        }

        let before_bytes = fs::read(&db_path).expect("read db bytes before");
        assert!(
            before_bytes.len() >= 20 && &before_bytes[18..20] == b"\x01\x01",
            "expected DELETE-mode SQLite header bytes [1, 1] for user_version={raw_version}"
        );

        let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");
        let write_err = sink
            .record_checked(&sample_event("2026-11-22T22:00:00Z", "future-write"))
            .expect_err("unsupported schema version must fail write");
        assert!(
            matches!(write_err, CoreError::UsageDatabase { .. }),
            "expected UsageDatabase error, got {write_err:?}"
        );
        assert!(
            write_err.to_string().contains(expected_err_substr),
            "unexpected error text for user_version={raw_version}: {write_err}"
        );

        let read_err = sink
            .read_all_events()
            .expect_err("unsupported schema version must fail read");
        assert!(
            matches!(read_err, CoreError::UsageDatabase { .. }),
            "expected UsageDatabase error on read, got {read_err:?}"
        );

        let observed_err = sink
            .load_all_observed_models()
            .expect_err("unsupported schema version must fail observed_models read");
        assert!(
            matches!(observed_err, CoreError::UsageDatabase { .. }),
            "expected UsageDatabase error on observed_models read, got {observed_err:?}"
        );

        let after_bytes = fs::read(&db_path).expect("read db bytes after");
        assert_eq!(
            after_bytes, before_bytes,
            "unsupported user_version={raw_version} database must remain byte-for-byte unchanged"
        );
        assert_eq!(&after_bytes[18..20], b"\x01\x01");
        assert!(
            !tmp.path().join("usage.db-wal").exists(),
            "no -wal sidecar should be created for unsupported user_version={raw_version}"
        );
        assert!(
            !tmp.path().join("usage.db-shm").exists(),
            "no -shm sidecar should be created for unsupported user_version={raw_version}"
        );

        let verify_conn = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open db read-only for verification");
        let after_jm: String = verify_conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("read after journal_mode");
        assert_eq!(after_jm.to_ascii_lowercase(), "delete");
    }
}

#[test]
fn sqlite_sink_clamps_u64_max_handles_extreme_timestamps_and_duplicate_request_id() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    let max_event = UsageEvent {
        timestamp_utc: "9999-12-31T23:59:59Z".to_string(),
        request_id: "max-u64".to_string(),
        provider: "gemini".to_string(),
        model: "gemini-4-hydrogen".to_string(),
        input_tokens: u64::MAX,
        output_tokens: u64::MAX,
        cached_tokens: u64::MAX,
        reasoning_tokens: u64::MAX,
        latency_ms: u64::MAX,
        source: "proxy".to_string(),
        response_id: None,
        conversation_id: None,
        root_conversation_id: None,
        parent_conversation_id: None,
        cache_write_tokens: u64::MAX,
        ttft_ms: Some(u64::MAX),
        model_display_name: None,
        telemetry_source: TelemetrySource::Proxy,
        cascade_step_index: Some(42),
        project: None,
    };
    sink.record_checked(&max_event)
        .expect("u64::MAX clamped safely");

    for (ts, req_id) in [
        ("0000-01-01T00:00:00+05:00", "year-underflow"),
        ("1969-12-31T23:59:59Z", "pre-epoch"),
        ("../../etc/passwd", "weird-ts"),
    ] {
        let path = sink
            .record_checked(&sample_event(ts, req_id))
            .expect("extreme timestamp stored as opaque text");
        assert_eq!(path, tmp.path().join(USAGE_DB_FILENAME));
    }

    // Duplicate request_id is absorbed idempotently via ON CONFLICT(request_id) DO NOTHING.
    let dup_changes = sink
        .record_batch_checked(&[sample_event("2026-11-22T22:00:00Z", "max-u64")], None)
        .expect("duplicate request_id absorbed cleanly");
    assert_eq!(dup_changes, 0);
    sink.record(sample_event("2026-11-22T22:00:00Z", "max-u64"));

    // Healthy connection remains usable after an absorbed duplicate.
    sink.record_checked(&sample_event("2026-11-22T22:01:00Z", "after-dup"))
        .expect("subsequent unique write succeeds");

    let events = sink.read_all_events().expect("read events");
    assert_eq!(events.len(), 5);
    assert_eq!(events[0].input_tokens, i64::MAX as u64);
    assert_eq!(events[0].output_tokens, i64::MAX as u64);
    assert_eq!(events[0].cached_tokens, i64::MAX as u64);
    assert_eq!(events[0].reasoning_tokens, i64::MAX as u64);
    assert_eq!(events[0].latency_ms, i64::MAX as u64);
    assert_eq!(events[0].cache_write_tokens, i64::MAX as u64);
    assert_eq!(events[0].ttft_ms, Some(i64::MAX as u64));
    assert_eq!(events[0].cascade_step_index, Some(42));
    assert_eq!(events[4].request_id, "after-dup");
}

#[test]
fn sqlite_sink_handles_io_failure_without_panicking() {
    assert!(matches!(
        SqliteUsageSink::new("../escape"),
        Err(CoreError::Fs(FsError::ParentDirTraversal))
    ));

    let tmp = TempDir::new().expect("temp dir");
    let blocker_file = tmp.path().join("not-a-dir");
    fs::write(&blocker_file, "occupied").expect("write blocker");

    let sink = SqliteUsageSink::new(&blocker_file).expect("valid path");
    let event = sample_event("2026-11-22T22:15:00Z", "io-err");
    assert!(sink.record_checked(&event).is_err());

    // UsageSink::record must never panic on I/O errors
    sink.record(event);
}

#[test]
fn sqlite_sink_leaves_legacy_jsonl_files_untouched() {
    let tmp = TempDir::new().expect("temp dir");
    let legacy_path = tmp.path().join("2026-10.jsonl");
    let legacy_content = "{\"legacy\":true}\n";
    fs::write(&legacy_path, legacy_content).expect("write legacy jsonl");

    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");
    sink.record_checked(&sample_event("2026-11-23T08:00:00Z", "coexist-1"))
        .expect("sqlite write succeeds alongside legacy jsonl");

    assert_eq!(
        fs::read_to_string(&legacy_path).expect("read legacy"),
        legacy_content
    );
    let events = sink.read_all_events().expect("read events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].request_id, "coexist-1");
}

#[test]
fn sqlite_sink_invalidates_cached_connection_on_readonly_error_and_recovers() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    sink.record_checked(&sample_event("2026-11-23T08:00:00Z", "before-err"))
        .expect("initial write");

    // Force a SQLITE_READONLY error on the cached connection to exercise invalidation.
    {
        let guard = sink.conn.lock().expect("lock conn");
        let conn = guard.as_ref().expect("cached conn present");
        conn.pragma_update(None, "query_only", true)
            .expect("set query_only");
    }

    let err = sink
        .record_checked(&sample_event("2026-11-23T08:01:00Z", "during-err"))
        .expect_err("readonly connection must fail");
    assert!(matches!(err, CoreError::UsageDatabase { .. }));
    assert!(
        sink.conn.lock().expect("lock conn").is_none(),
        "cached connection must be invalidated after fatal/readonly SQLite error"
    );

    // Next write must reopen, re-validate paths, and succeed cleanly.
    sink.record_checked(&sample_event("2026-11-23T08:02:00Z", "after-recover"))
        .expect("recovery write succeeds");
    let events = sink.read_all_events().expect("read recovered events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].request_id, "before-err");
    assert_eq!(events[1].request_id, "after-recover");

    // Force a query error on the cached connection and verify read_all_events
    // invalidates the broken handle so a subsequent read recovers cleanly.
    {
        let mut guard = sink.conn.lock().expect("lock conn");
        *guard = Some(Connection::open_in_memory().expect("open empty in-memory db"));
    }
    let read_err = sink
        .read_all_events()
        .expect_err("query against broken cached connection must fail");
    assert!(matches!(read_err, CoreError::UsageDatabase { .. }));
    assert!(
        sink.conn.lock().expect("lock conn").is_none(),
        "cached connection must be invalidated after read_all_events error"
    );
    let recovered_events = sink
        .read_all_events()
        .expect("read recovers against on-disk usage.db after invalidation");
    assert_eq!(recovered_events.len(), 2);
}

#[cfg(unix)]
#[test]
fn sqlite_sink_rejects_symlink_db_and_sidecars_without_modifying_victim() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    for file_name in [
        "usage.db",
        "usage.db-wal",
        "usage.db-shm",
        "usage.db-journal",
    ] {
        let tmp = TempDir::new().expect("temp dir");
        let usage_dir = tmp.path().join("usage");
        fs::create_dir(&usage_dir).expect("mkdir usage");

        let victim = tmp.path().join("victim.txt");
        fs::write(&victim, "DO_NOT_TOUCH\n").expect("write victim");
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).expect("chmod 0644");

        let link_path = usage_dir.join(file_name);
        symlink(&victim, &link_path).expect("symlink sqlite file");

        let sink = SqliteUsageSink::new(&usage_dir).expect("sink init");
        let write_err = sink
            .record_checked(&sample_event("2026-11-23T08:00:00Z", "sym-db"))
            .expect_err("symlinked sqlite file must fail write");
        assert!(
            matches!(write_err, CoreError::Fs(FsError::SymlinkRejected { .. })),
            "expected SymlinkRejected for symlinked {file_name}, got {write_err:?}"
        );

        let read_err = sink
            .read_all_events()
            .expect_err("symlinked sqlite file must fail read");
        assert!(
            matches!(read_err, CoreError::Fs(FsError::SymlinkRejected { .. })),
            "expected SymlinkRejected on read for symlinked {file_name}, got {read_err:?}"
        );

        assert_eq!(
            fs::read_to_string(&victim).expect("read victim"),
            "DO_NOT_TOUCH\n",
            "victim file contents must remain untouched for {file_name}"
        );
        let mode = fs::metadata(&victim)
            .expect("victim meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o644,
            "victim file permissions must remain 0644 for {file_name}"
        );
    }
}

#[cfg(unix)]
#[test]
fn sqlite_sink_rejects_symlink_usage_dir_and_fifos_without_blocking() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().expect("temp dir");

    // 1. Symlinked usage_dir must be rejected both on construction and on post-construction swap.
    let target_dir = tmp.path().join("target_dir");
    fs::create_dir(&target_dir).expect("mkdir target_dir");
    let sym_usage_dir = tmp.path().join("sym_usage");
    symlink(&target_dir, &sym_usage_dir).expect("symlink usage_dir");

    assert!(matches!(
        SqliteUsageSink::new(&sym_usage_dir),
        Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
    ));

    let swapped_dir = tmp.path().join("swapped_usage");
    let swapped_sink = SqliteUsageSink::new(&swapped_dir).expect("missing usage_dir allowed");
    symlink(&target_dir, &swapped_dir).expect("swap usage_dir to symlink");
    let swap_err = swapped_sink
        .record_checked(&sample_event("2026-11-23T08:00:00Z", "swapped-dir"))
        .expect_err("post-construction symlinked usage_dir must fail");
    assert!(matches!(
        swap_err,
        CoreError::Fs(FsError::SymlinkRejected { .. })
    ));
    assert!(matches!(
        swapped_sink.read_all_events(),
        Err(CoreError::Fs(FsError::SymlinkRejected { .. }))
    ));
    assert!(
        fs::read_dir(&target_dir)
            .expect("read target_dir")
            .next()
            .is_none(),
        "target_dir must remain completely empty"
    );

    // 2. FIFO at usage.db and usage.db-wal must fail fast (< 1s) without blocking.
    for fifo_name in ["usage.db", "usage.db-wal"] {
        let fifo_usage_dir = tmp.path().join(format!("fifo_{fifo_name}"));
        fs::create_dir(&fifo_usage_dir).expect("mkdir fifo_usage");
        let fifo_path = fifo_usage_dir.join(fifo_name);
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo failed for {fifo_name}");

        let fifo_sink = SqliteUsageSink::new(&fifo_usage_dir).expect("sink init");
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let res = fifo_sink.record_checked(&sample_event("2026-11-23T08:00:00Z", "fifo-req"));
            let _ = tx.send(res);
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("record_checked hung on FIFO");
        handle.join().expect("thread join");
        let err = res.expect_err("FIFO sqlite path must fail");
        assert!(
            matches!(err, CoreError::Fs(FsError::NotRegularFile { .. })),
            "expected NotRegularFile for FIFO {fifo_name}, got {err:?}"
        );
    }
}

#[test]
fn sqlite_v1_to_v2_in_place_migration_preserves_rows_and_adds_v2_schema() {
    let tmp = TempDir::new().expect("temp dir");
    let db_path = tmp.path().join(USAGE_DB_FILENAME);

    // Seed an authentic schema v1 database on disk.
    {
        let conn = Connection::open(&db_path).expect("open v1 db");
        conn.execute_batch(
            "CREATE TABLE usage_events (
                id               INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp_utc    TEXT    NOT NULL,
                request_id       TEXT    NOT NULL UNIQUE,
                provider         TEXT    NOT NULL,
                model            TEXT    NOT NULL,
                input_tokens     INTEGER NOT NULL CHECK (input_tokens >= 0),
                output_tokens    INTEGER NOT NULL CHECK (output_tokens >= 0),
                cached_tokens    INTEGER NOT NULL CHECK (cached_tokens >= 0),
                reasoning_tokens INTEGER NOT NULL CHECK (reasoning_tokens >= 0),
                latency_ms       INTEGER NOT NULL CHECK (latency_ms >= 0),
                source           TEXT    NOT NULL
            );
            CREATE INDEX idx_usage_events_timestamp_utc ON usage_events (timestamp_utc);
            CREATE INDEX idx_usage_events_provider_model ON usage_events (provider, model);
            INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source
            ) VALUES (
                '2026-11-20T10:00:00Z', 'legacy-v1-req', 'gemini', 'gemini-4-carbon',
                500, 120, 300, 40, 250, 'proxy'
            );
            PRAGMA user_version = 1;",
        )
        .expect("seed v1 schema");
    }

    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    // Read-only access against an unmigrated v1 DB works cleanly without writing.
    let before_events = sink.read_all_events().expect("read v1 events");
    assert_eq!(before_events.len(), 1);
    assert_eq!(before_events[0].request_id, "legacy-v1-req");
    assert_eq!(before_events[0].telemetry_source, TelemetrySource::Proxy);
    assert_eq!(before_events[0].cache_write_tokens, 0);
    assert_eq!(before_events[0].response_id, None);
    assert!(
        sink.load_all_watermarks()
            .expect("watermarks on v1")
            .is_empty()
    );
    assert!(
        sink.load_all_observed_models()
            .expect("observed_models on v1")
            .is_empty()
    );

    // First write triggers atomic v1 -> v2 -> v3 sequential migration in-place.
    let mut v2_ev = sample_event("2026-11-21T12:00:00.500Z", "ls:conv_abc123:1:0");
    v2_ev.response_id = Some("resp-v2-001".to_string());
    v2_ev.conversation_id = Some("conv_abc123".to_string());
    v2_ev.root_conversation_id = Some("conv_abc123".to_string());
    v2_ev.cache_write_tokens = 64;
    v2_ev.ttft_ms = Some(180);
    v2_ev.model_display_name = Some("Gemini 4 Hydrogen".to_string());
    v2_ev.telemetry_source = TelemetrySource::Ls;
    v2_ev.cascade_step_index = Some(1);
    sink.record_checked(&v2_ev).expect("migrate and write v3");

    let conn = Connection::open(&db_path).expect("open migrated db");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("user_version");
    assert_eq!(version, 4);

    let all = sink.read_all_events().expect("read migrated events");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].request_id, "legacy-v1-req");
    assert_eq!(all[0].input_tokens, 500);
    assert_eq!(all[0].telemetry_source, TelemetrySource::Proxy);
    assert_eq!(all[0].cache_write_tokens, 0);
    assert_eq!(all[0].response_id, None);

    assert_eq!(all[1].request_id, "ls:conv_abc123:1:0");
    assert_eq!(all[1].timestamp_utc, "2026-11-21T12:00:00Z");
    assert_eq!(all[1].response_id.as_deref(), Some("resp-v2-001"));
    assert_eq!(all[1].conversation_id.as_deref(), Some("conv_abc123"));
    assert_eq!(all[1].cache_write_tokens, 64);
    assert_eq!(all[1].ttft_ms, Some(180));
    assert_eq!(
        all[1].model_display_name.as_deref(),
        Some("Gemini 4 Hydrogen")
    );
    assert_eq!(all[1].telemetry_source, TelemetrySource::Ls);
    assert_eq!(all[1].cascade_step_index, Some(1));
}

#[test]
fn sqlite_multi_clause_reconciliation_handles_all_four_cases_and_side_question_immunity() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    // Case 1: SIDE_QUESTION clone must NEVER overwrite original LS conversation_id/root/parent
    let mut orig_ls = sample_event("2026-11-22T10:00:00Z", "ls:a25ce165:10:0");
    orig_ls.provider = "antigravity".to_string();
    orig_ls.source = "builtin".to_string();
    orig_ls.response_id = Some("AJ8Ia-sideq-1".to_string());
    orig_ls.conversation_id = Some("a25ce165".to_string());
    orig_ls.root_conversation_id = Some("a25ce165".to_string());
    orig_ls.parent_conversation_id = None;
    orig_ls.ttft_ms = None; // Exercise WHERE branch even when ttft_ms was initially NULL
    orig_ls.model_display_name = Some("Gemini 3.8 Pro".to_string());
    orig_ls.telemetry_source = TelemetrySource::Ls;
    orig_ls.cascade_step_index = Some(10);

    let mut side_q = orig_ls.clone();
    side_q.request_id = "ls:4fd3c59a:10:0".to_string();
    side_q.conversation_id = Some("4fd3c59a".to_string());
    side_q.root_conversation_id = Some("4fd3c59a".to_string());
    side_q.parent_conversation_id = Some("a25ce165".to_string());
    side_q.ttft_ms = Some(410);
    side_q.cascade_step_index = Some(99);

    sink.record_checked(&orig_ls).expect("insert orig_ls");
    sink.record_checked(&side_q).expect("side_question upsert");

    // Second SIDE_QUESTION after ttft_ms & model_display_name are populated must be a 0-row no-op.
    let mut side_q2 = side_q.clone();
    side_q2.request_id = "ls:9999aaaa:10:0".to_string();
    side_q2.conversation_id = Some("9999aaaa".to_string());
    let changes_noop = sink
        .record_batch_checked(&[side_q2], None)
        .expect("side_question noop");
    assert_eq!(changes_noop, 0);

    let events_c1 = sink.read_all_events().expect("read c1");
    assert_eq!(events_c1.len(), 1);
    assert_eq!(events_c1[0].conversation_id.as_deref(), Some("a25ce165"));
    assert_eq!(
        events_c1[0].root_conversation_id.as_deref(),
        Some("a25ce165")
    );
    assert_eq!(events_c1[0].parent_conversation_id, None);
    assert_eq!(events_c1[0].cascade_step_index, Some(10));
    assert_eq!(events_c1[0].telemetry_source, TelemetrySource::Ls);

    // Case 2A (Proxy first -> LS second) vs Case 2B (LS first -> Proxy second): commutative!
    let make_proxy_and_ls = |resp_id: &str, conv: &str| {
        let mut proxy_ev = sample_event("2026-11-22T11:00:00Z", &format!("proxy:{resp_id}"));
        proxy_ev.provider = "gemini".to_string();
        proxy_ev.source = "proxy".to_string();
        proxy_ev.latency_ms = 2796;
        proxy_ev.response_id = Some(resp_id.to_string());
        proxy_ev.conversation_id = None;
        proxy_ev.cache_write_tokens = 10;
        proxy_ev.telemetry_source = TelemetrySource::Proxy;

        let mut ls_ev = sample_event("2026-11-22T11:00:01Z", &format!("ls:{conv}:4:0"));
        ls_ev.provider = "antigravity".to_string();
        ls_ev.source = "builtin".to_string();
        ls_ev.latency_ms = 2900;
        ls_ev.response_id = Some(resp_id.to_string());
        ls_ev.conversation_id = Some(conv.to_string());
        ls_ev.root_conversation_id = Some("root_conv_001".to_string());
        ls_ev.parent_conversation_id = Some("root_conv_001".to_string());
        ls_ev.cache_write_tokens = 250;
        ls_ev.ttft_ms = Some(410);
        ls_ev.model_display_name = Some("Gemini 4 Hydrogen".to_string());
        ls_ev.telemetry_source = TelemetrySource::Ls;
        ls_ev.cascade_step_index = Some(4);
        (proxy_ev, ls_ev)
    };

    let (p_2a, ls_2a) = make_proxy_and_ls("G4EIa-comm-2a", "sub_conv_2a");
    sink.record_checked(&p_2a).expect("2a proxy");
    sink.record_checked(&ls_2a).expect("2a ls");

    let (p_2b, ls_2b) = make_proxy_and_ls("G4EIa-comm-2b", "sub_conv_2b");
    sink.record_checked(&ls_2b).expect("2b ls");
    sink.record_checked(&p_2b).expect("2b proxy");

    // Case 2C (Proxy->LS) vs Case 2D (LS->Proxy): CloudCode builtin teed by proxy
    // (`from_antigravity_builtin`) reconciled with LS attribution must preserve
    // `source = "builtin"` and `provider = "antigravity"` commutatively in both orders,
    // even if a legacy LS event carries `vertex_claude`.
    let make_builtin_proxy_and_vertex_ls = |resp_id: &str, conv: &str| {
        let builtin_usage = super::super::GeminiUsageMetadata {
            prompt_token_count: 1500,
            candidates_token_count: 420,
            cached_content_token_count: 800,
            thoughts_token_count: 90,
        };
        let mut proxy_builtin =
            UsageEvent::from_antigravity_builtin("claude-sonnet-4-6", &builtin_usage, 1850)
                .with_response_id(Some(resp_id.to_string()));
        proxy_builtin.timestamp_utc = "2026-11-22T11:30:00Z".to_string();
        proxy_builtin.request_id = format!("proxy:builtin-{resp_id}");

        let mut ls_vertex = sample_event("2026-11-22T11:30:01Z", &format!("ls:{conv}:6:0"));
        ls_vertex.provider = "vertex_claude".to_string();
        ls_vertex.source = "builtin".to_string();
        ls_vertex.model = "claude-sonnet-4-6".to_string();
        ls_vertex.latency_ms = 2100;
        ls_vertex.response_id = Some(resp_id.to_string());
        ls_vertex.conversation_id = Some(conv.to_string());
        ls_vertex.root_conversation_id = Some("root_conv_vertex".to_string());
        ls_vertex.parent_conversation_id = Some("root_conv_vertex".to_string());
        ls_vertex.cache_write_tokens = 320;
        ls_vertex.ttft_ms = Some(290);
        ls_vertex.model_display_name = Some("Claude Sonnet 4.6".to_string());
        ls_vertex.telemetry_source = TelemetrySource::Ls;
        ls_vertex.cascade_step_index = Some(6);
        (proxy_builtin, ls_vertex)
    };

    let (bp_2c, bls_2c) = make_builtin_proxy_and_vertex_ls("V4CL-builtin-2c", "sub_conv_2c");
    sink.record_checked(&bp_2c).expect("2c builtin proxy");
    sink.record_checked(&bls_2c).expect("2c vertex ls");

    let (bp_2d, bls_2d) = make_builtin_proxy_and_vertex_ls("V4CL-builtin-2d", "sub_conv_2d");
    sink.record_checked(&bls_2d).expect("2d vertex ls");
    sink.record_checked(&bp_2d).expect("2d builtin proxy");

    // Case 2E / 2F: Unresolved or fallback model IDs upgrade commutatively to specific IDs
    // without regressing SIDE_QUESTION immunity.
    let mut builtin_fallback_first = sample_event("2026-11-22T11:40:00Z", "proxy:fb-1");
    builtin_fallback_first.provider = "antigravity".to_string();
    builtin_fallback_first.source = "builtin".to_string();
    builtin_fallback_first.model = "antigravity-builtin".to_string();
    builtin_fallback_first.response_id = Some("resp-upgrade-1".to_string());
    builtin_fallback_first.telemetry_source = TelemetrySource::Proxy;

    let mut ls_specific_second = sample_event("2026-11-22T11:40:01Z", "ls:c_upg_1:1:0");
    ls_specific_second.provider = "antigravity".to_string();
    ls_specific_second.source = "builtin".to_string();
    ls_specific_second.model = "gemini-4-hydrogen".to_string();
    ls_specific_second.response_id = Some("resp-upgrade-1".to_string());
    ls_specific_second.conversation_id = Some("conv_upg_1".to_string());
    ls_specific_second.model_display_name = Some("Gemini 4 Hydrogen".to_string());
    ls_specific_second.telemetry_source = TelemetrySource::Ls;

    let mut ls_display_first = sample_event("2026-11-22T11:41:00Z", "ls:c_upg_2:1:0");
    ls_display_first.provider = "antigravity".to_string();
    ls_display_first.source = "builtin".to_string();
    ls_display_first.model = "Gemini 5 Nova (High)".to_string();
    ls_display_first.response_id = Some("resp-upgrade-2".to_string());
    ls_display_first.conversation_id = Some("conv_upg_2".to_string());
    ls_display_first.model_display_name = Some("Gemini 5 Nova (High)".to_string());
    ls_display_first.telemetry_source = TelemetrySource::Ls;

    let mut proxy_specific_second = sample_event("2026-11-22T11:41:01Z", "proxy:spec-2");
    proxy_specific_second.provider = "antigravity".to_string();
    proxy_specific_second.source = "builtin".to_string();
    proxy_specific_second.model = "gemini-5-nova-medium".to_string();
    proxy_specific_second.response_id = Some("resp-upgrade-2".to_string());
    proxy_specific_second.telemetry_source = TelemetrySource::Proxy;

    sink.record_batch_checked(
        &[
            builtin_fallback_first,
            ls_specific_second,
            ls_display_first,
            proxy_specific_second,
        ],
        None,
    )
    .expect("model upgrade reconciliation");

    // Case 3: NULL / empty response_id events never collide
    let mut null_a = sample_event("2026-11-22T12:00:00Z", "proxy:null-a");
    null_a.response_id = Some("   ".to_string());
    let mut null_b = sample_event("2026-11-22T12:00:01Z", "ls:conv_null:1:0");
    null_b.response_id = None;
    null_b.telemetry_source = TelemetrySource::Ls;
    sink.record_batch_checked(&[null_a, null_b], None)
        .expect("null response_id batch");

    let all = sink.read_all_events().expect("read all");
    assert_eq!(all.len(), 9);
    let r_upg1 = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("resp-upgrade-1"))
        .expect("resp-upgrade-1");
    assert_eq!(r_upg1.model, "gemini-4-hydrogen");
    assert_eq!(r_upg1.telemetry_source, TelemetrySource::Reconciled);
    let r_upg2 = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("resp-upgrade-2"))
        .expect("resp-upgrade-2");
    assert_eq!(r_upg2.model, "gemini-5-nova");
    assert_eq!(r_upg2.telemetry_source, TelemetrySource::Reconciled);

    let r2a = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("G4EIa-comm-2a"))
        .expect("2a row");
    let r2b = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("G4EIa-comm-2b"))
        .expect("2b row");

    for (row, expected_conv) in [(r2a, "sub_conv_2a"), (r2b, "sub_conv_2b")] {
        assert_eq!(row.telemetry_source, TelemetrySource::Reconciled);
        assert_eq!(row.source, "proxy");
        assert_eq!(row.provider, "gemini");
        assert_eq!(row.latency_ms, 2796);
        assert_eq!(row.conversation_id.as_deref(), Some(expected_conv));
        assert_eq!(row.root_conversation_id.as_deref(), Some("root_conv_001"));
        assert_eq!(row.parent_conversation_id.as_deref(), Some("root_conv_001"));
        assert_eq!(row.cascade_step_index, Some(4));
        assert_eq!(row.ttft_ms, Some(410));
        assert_eq!(row.model_display_name.as_deref(), Some("Gemini 4 Hydrogen"));
        assert_eq!(row.cache_write_tokens, 250);
    }

    let r2c = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("V4CL-builtin-2c"))
        .expect("2c builtin row");
    let r2d = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("V4CL-builtin-2d"))
        .expect("2d builtin row");

    for (row, expected_conv) in [(r2c, "sub_conv_2c"), (r2d, "sub_conv_2d")] {
        assert_eq!(row.telemetry_source, TelemetrySource::Reconciled);
        assert_eq!(row.source, "builtin");
        assert_eq!(row.provider, "antigravity");
        assert_eq!(row.latency_ms, 1850);
        assert_eq!(row.conversation_id.as_deref(), Some(expected_conv));
        assert_eq!(
            row.root_conversation_id.as_deref(),
            Some("root_conv_vertex")
        );
        assert_eq!(
            row.parent_conversation_id.as_deref(),
            Some("root_conv_vertex")
        );
        assert_eq!(row.cascade_step_index, Some(6));
        assert_eq!(row.ttft_ms, Some(290));
        assert_eq!(row.model_display_name.as_deref(), Some("Claude Sonnet 4.6"));
        assert_eq!(row.cache_write_tokens, 320);
    }

    // Case 4: 4 concurrent multi-instance writers racing on overlapping request_id & response_id
    let race_dir = tmp.path().join("race_reconcile");
    let mut handles = Vec::new();
    for w in 0..4u32 {
        let dir = race_dir.clone();
        handles.push(std::thread::spawn(move || {
            let writer = SqliteUsageSink::new(&dir).expect("race writer");
            let mut batch = Vec::new();
            for i in 0..8u32 {
                let mut ev = sample_event("2026-11-22T13:00:00Z", &format!("ls:race_conv:{i}:0"));
                ev.response_id = Some(format!("race-resp-{i}"));
                ev.conversation_id = Some("race_conv".to_string());
                ev.telemetry_source = TelemetrySource::Ls;
                ev.cascade_step_index = Some(i);
                batch.push(ev);
            }
            // Also race a proxy row for every even response_id
            let mut proxy_ev = sample_event("2026-11-22T13:00:00Z", &format!("proxy:w{w}-even-0"));
            proxy_ev.response_id = Some("race-resp-0".to_string());
            proxy_ev.latency_ms = 555;
            proxy_ev.telemetry_source = TelemetrySource::Proxy;
            batch.push(proxy_ev);

            writer
                .record_batch_checked(&batch, None)
                .expect("concurrent batch upsert must never fail with UNIQUE");
        }));
    }
    for handle in handles {
        handle.join().expect("join race thread");
    }

    let race_reader = SqliteUsageSink::new(&race_dir).expect("race reader");
    let race_events = race_reader.read_all_events().expect("read race events");
    assert_eq!(race_events.len(), 8);
    let reconciled_zero = race_events
        .iter()
        .find(|e| e.response_id.as_deref() == Some("race-resp-0"))
        .expect("race-resp-0");
    assert_eq!(
        reconciled_zero.telemetry_source,
        TelemetrySource::Reconciled
    );
    assert_eq!(reconciled_zero.source, "proxy");
    assert_eq!(reconciled_zero.latency_ms, 555);

    // Case 5: Proxy carries Anthropic cache_write_tokens while LS reports 0 -> preserved in both orders.
    let make_cw_pair = |resp_id: &str, conv: &str| {
        let mut proxy = sample_event("2026-11-22T14:00:00Z", &format!("proxy:{resp_id}"));
        proxy.provider = "opencode-go".to_string();
        proxy.model = "claude-haiku-5-5".to_string();
        proxy.response_id = Some(resp_id.to_string());
        proxy.cache_write_tokens = 5983;
        proxy.telemetry_source = TelemetrySource::Proxy;

        let mut ls = sample_event("2026-11-22T14:00:01Z", &format!("ls:{conv}:1:0"));
        ls.provider = "opencode-go".to_string();
        ls.model = "claude-haiku-5-5".to_string();
        ls.response_id = Some(resp_id.to_string());
        ls.conversation_id = Some(conv.to_string());
        ls.cache_write_tokens = 0;
        ls.ttft_ms = Some(120);
        ls.model_display_name = Some("Claude Haiku 5.5".to_string());
        ls.telemetry_source = TelemetrySource::Ls;
        (proxy, ls)
    };

    let (cw_p1, cw_ls1) = make_cw_pair("resp-cw-proxy-first", "conv_cw_1");
    sink.record_checked(&cw_p1).expect("cw proxy first");
    sink.record_checked(&cw_ls1).expect("cw ls second");

    let (cw_p2, cw_ls2) = make_cw_pair("resp-cw-ls-first", "conv_cw_2");
    sink.record_checked(&cw_ls2).expect("cw ls first");
    sink.record_checked(&cw_p2).expect("cw proxy second");

    let all_after_cw = sink.read_all_events().expect("read cw reconciled");
    for resp_id in ["resp-cw-proxy-first", "resp-cw-ls-first"] {
        let row = all_after_cw
            .iter()
            .find(|e| e.response_id.as_deref() == Some(resp_id))
            .expect("reconciled cw row");
        assert_eq!(row.telemetry_source, TelemetrySource::Reconciled);
        assert_eq!(row.cache_write_tokens, 5983);
    }
}

#[test]
fn sqlite_consecutive_ls_writes_update_cache_write_tokens_only_when_higher() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    // 1. Initial fully-attributed LS row with partial cache_write_tokens (120).
    let mut ls_initial = sample_event("2026-11-22T15:00:00Z", "ls:conv_cw_seq:1:0");
    ls_initial.provider = "opencode-go".to_string();
    ls_initial.model = "claude-haiku-5-5".to_string();
    ls_initial.response_id = Some("resp-cw-ls-seq".to_string());
    ls_initial.conversation_id = Some("conv_cw_seq".to_string());
    ls_initial.root_conversation_id = Some("conv_cw_seq".to_string());
    ls_initial.ttft_ms = Some(110);
    ls_initial.model_display_name = Some("Claude Haiku 5.5".to_string());
    ls_initial.project = Some("/workspace/demo".to_string());
    ls_initial.cache_write_tokens = 120;
    ls_initial.telemetry_source = TelemetrySource::Ls;
    assert_eq!(
        sink.record_batch_checked(&[ls_initial], None)
            .expect("initial ls write"),
        1
    );

    // 2. Second LS write for the same response_id with higher cache_write_tokens (5983)
    //    must update cache_write_tokens even though all other attribution columns are filled.
    let mut ls_higher = sample_event("2026-11-22T15:00:01Z", "ls:conv_cw_sideq:1:0");
    ls_higher.provider = "opencode-go".to_string();
    ls_higher.model = "claude-haiku-5-5".to_string();
    ls_higher.response_id = Some("resp-cw-ls-seq".to_string());
    ls_higher.conversation_id = Some("conv_cw_sideq".to_string());
    ls_higher.root_conversation_id = Some("conv_cw_sideq".to_string());
    ls_higher.ttft_ms = Some(999);
    ls_higher.model_display_name = Some("Claude Haiku 5.5".to_string());
    ls_higher.project = Some("/workspace/demo".to_string());
    ls_higher.cache_write_tokens = 5983;
    ls_higher.telemetry_source = TelemetrySource::Ls;
    assert_eq!(
        sink.record_batch_checked(&[ls_higher], None)
            .expect("higher cache_write ls write"),
        1
    );

    // 3. Third LS write with lower cache_write_tokens (500) must be a no-op (affected == 0).
    let mut ls_lower = sample_event("2026-11-22T15:00:02Z", "ls:conv_cw_lower:1:0");
    ls_lower.provider = "opencode-go".to_string();
    ls_lower.model = "claude-haiku-5-5".to_string();
    ls_lower.response_id = Some("resp-cw-ls-seq".to_string());
    ls_lower.conversation_id = Some("conv_cw_lower".to_string());
    ls_lower.ttft_ms = Some(888);
    ls_lower.model_display_name = Some("Claude Haiku 5.5".to_string());
    ls_lower.project = Some("/workspace/demo".to_string());
    ls_lower.cache_write_tokens = 500;
    ls_lower.telemetry_source = TelemetrySource::Ls;
    assert_eq!(
        sink.record_batch_checked(&[ls_lower], None)
            .expect("lower cache_write ls write"),
        0
    );

    // 4. Already-reconciled row also upgrades cache_write_tokens on subsequent LS write while
    //    staying Reconciled.
    let mut proxy_rec = sample_event("2026-11-22T15:01:00Z", "proxy:resp-cw-rec-seq");
    proxy_rec.provider = "opencode-go".to_string();
    proxy_rec.model = "claude-haiku-5-5".to_string();
    proxy_rec.response_id = Some("resp-cw-rec-seq".to_string());
    proxy_rec.cache_write_tokens = 100;
    proxy_rec.telemetry_source = TelemetrySource::Proxy;

    let mut ls_rec1 = sample_event("2026-11-22T15:01:01Z", "ls:conv_rec_seq:1:0");
    ls_rec1.provider = "opencode-go".to_string();
    ls_rec1.model = "claude-haiku-5-5".to_string();
    ls_rec1.response_id = Some("resp-cw-rec-seq".to_string());
    ls_rec1.conversation_id = Some("conv_rec_seq".to_string());
    ls_rec1.ttft_ms = Some(95);
    ls_rec1.model_display_name = Some("Claude Haiku 5.5".to_string());
    ls_rec1.project = Some("/workspace/demo".to_string());
    ls_rec1.cache_write_tokens = 0;
    ls_rec1.telemetry_source = TelemetrySource::Ls;

    let mut ls_rec2 = ls_rec1.clone();
    ls_rec2.request_id = "ls:conv_rec_seq_2:1:0".to_string();
    ls_rec2.cache_write_tokens = 750;

    assert_eq!(
        sink.record_batch_checked(&[proxy_rec, ls_rec1], None)
            .expect("initial reconcile"),
        2
    );
    assert_eq!(
        sink.record_batch_checked(&[ls_rec2], None)
            .expect("reconciled ls cache_write upgrade"),
        1
    );

    let events = sink.read_all_events().expect("read events");
    let ls_row = events
        .iter()
        .find(|e| e.response_id.as_deref() == Some("resp-cw-ls-seq"))
        .expect("ls seq row");
    assert_eq!(ls_row.telemetry_source, TelemetrySource::Ls);
    assert_eq!(ls_row.conversation_id.as_deref(), Some("conv_cw_seq"));
    assert_eq!(ls_row.ttft_ms, Some(110));
    assert_eq!(ls_row.cache_write_tokens, 5983);

    let rec_row = events
        .iter()
        .find(|e| e.response_id.as_deref() == Some("resp-cw-rec-seq"))
        .expect("rec seq row");
    assert_eq!(rec_row.telemetry_source, TelemetrySource::Reconciled);
    assert_eq!(rec_row.cache_write_tokens, 750);
}

#[test]
fn sqlite_sidecar_tighten_retries_concurrent_modification_and_rejects_symlinks_immediately() {
    let dummy_path = Path::new("/tmp/usage.db-wal");

    // 1. Succeeds on attempt 1 -> zero sleeps.
    let mut attempts = 0usize;
    let mut sleeps = Vec::new();
    tighten_sidecar_with_retry(
        dummy_path,
        |_| {
            attempts += 1;
            Ok(())
        },
        |d| sleeps.push(d),
        false,
    )
    .expect("immediate ok");
    assert_eq!(attempts, 1);
    assert!(sleeps.is_empty());

    // 2. Recovers after 2 ConcurrentModification errors (3rd attempt succeeds).
    let mut attempts = 0usize;
    let mut sleeps = Vec::new();
    tighten_sidecar_with_retry(
        dummy_path,
        |p| {
            attempts += 1;
            if attempts < 3 {
                Err(FsError::ConcurrentModification {
                    path: p.to_path_buf(),
                })
            } else {
                Ok(())
            }
        },
        |d| sleeps.push(d),
        false,
    )
    .expect("recovers on 3rd attempt");
    assert_eq!(attempts, 3);
    assert_eq!(
        sleeps,
        vec![SIDECAR_TIGHTEN_RETRY_DELAY, SIDECAR_TIGHTEN_RETRY_DELAY]
    );

    // 3. Exhausting ConcurrentModification attempts fails when tolerate=false,
    //    and succeeds (with debug log) when post_commit tolerate=true.
    for tolerate in [false, true] {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let res = tighten_sidecar_with_retry(
            dummy_path,
            |p| {
                attempts += 1;
                Err(FsError::ConcurrentModification {
                    path: p.to_path_buf(),
                })
            },
            |d| sleeps.push(d),
            tolerate,
        );
        assert_eq!(attempts, SIDECAR_TIGHTEN_MAX_ATTEMPTS);
        assert_eq!(sleeps.len(), SIDECAR_TIGHTEN_MAX_ATTEMPTS - 1);
        if tolerate {
            assert!(res.is_ok());
        } else {
            assert!(matches!(
                res,
                Err(CoreError::Fs(FsError::ConcurrentModification { .. }))
            ));
        }
    }

    // 4. SymlinkRejected and NotRegularFile fail closed on attempt 1 with ZERO retries,
    //    even when post_commit tolerate=true!
    for fatal in [
        FsError::SymlinkRejected {
            path: dummy_path.to_path_buf(),
        },
        FsError::NotRegularFile {
            path: dummy_path.to_path_buf(),
        },
    ] {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let err = tighten_sidecar_with_retry(
            dummy_path,
            |_| {
                attempts += 1;
                match &fatal {
                    FsError::SymlinkRejected { path } => {
                        Err(FsError::SymlinkRejected { path: path.clone() })
                    }
                    FsError::NotRegularFile { path } => {
                        Err(FsError::NotRegularFile { path: path.clone() })
                    }
                    _ => unreachable!(),
                }
            },
            |d| sleeps.push(d),
            true,
        )
        .expect_err("symlink / FIFO must never be retried or tolerated");
        assert_eq!(attempts, 1);
        assert!(sleeps.is_empty());
        assert!(matches!(
            err,
            CoreError::Fs(FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. })
        ));
    }
}

#[test]
fn validate_sidecar_with_retry_retries_ephemeral_races_only() {
    let dummy_path = Path::new("/tmp/usage.db-journal");

    // 1. Retries ConcurrentModification and transient NotFound, succeeding on attempt 3.
    let mut attempts = 0usize;
    let mut sleeps = Vec::new();
    validate_sidecar_with_retry(
        dummy_path,
        |path, _| {
            attempts += 1;
            match attempts {
                1 => Err(FsError::ConcurrentModification {
                    path: path.to_path_buf(),
                }),
                2 => Err(FsError::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::from(std::io::ErrorKind::NotFound),
                }),
                _ => Ok(None),
            }
        },
        |d| sleeps.push(d),
    )
    .expect("transient sidecar race should succeed on retry");
    assert_eq!(attempts, 3);
    assert_eq!(sleeps.len(), 2);

    // 2. Exhausted ConcurrentModification fails closed.
    let mut attempts = 0usize;
    let err = validate_sidecar_with_retry(
        dummy_path,
        |path, _| {
            attempts += 1;
            Err(FsError::ConcurrentModification {
                path: path.to_path_buf(),
            })
        },
        |_| {},
    )
    .expect_err("exhausted ConcurrentModification must fail closed");
    assert_eq!(attempts, SIDECAR_TIGHTEN_MAX_ATTEMPTS);
    assert!(matches!(
        err,
        CoreError::Fs(FsError::ConcurrentModification { .. })
    ));

    // 3. Windows DELETE_PENDING OS errors (5 = ERROR_ACCESS_DENIED, 32 = ERROR_SHARING_VIOLATION)
    //    are retried on Windows only; on non-Windows they fail closed immediately (5 is EIO).
    let mut attempts = 0usize;
    let mut sleeps = Vec::new();
    validate_sidecar_with_retry_inner(
        dummy_path,
        |path, _| {
            attempts += 1;
            match attempts {
                1 => Err(FsError::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::from_raw_os_error(5),
                }),
                2 => Err(FsError::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::from_raw_os_error(32),
                }),
                _ => Ok(None),
            }
        },
        |d| sleeps.push(d),
        true,
    )
    .expect("transient Windows OS errors 5 and 32 should retry");
    assert_eq!(attempts, 3);
    assert_eq!(
        sleeps,
        vec![SIDECAR_TIGHTEN_RETRY_DELAY, SIDECAR_TIGHTEN_RETRY_DELAY * 2]
    );

    for os_code in [5, 32] {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let err = validate_sidecar_with_retry_inner(
            dummy_path,
            |path, _| {
                attempts += 1;
                Err(FsError::Io {
                    path: path.to_path_buf(),
                    source: std::io::Error::from_raw_os_error(os_code),
                })
            },
            |d| sleeps.push(d),
            false,
        )
        .expect_err("non-Windows must fail closed on raw OS errors 5 and 32");
        assert_eq!(attempts, 1);
        assert!(sleeps.is_empty());
        assert!(matches!(err, CoreError::Fs(FsError::Io { .. })));
    }

    // Other OS errors (e.g., 13 = EACCES on Unix / ERROR_INVALID_DATA on Windows) fail closed on attempt 1.
    let mut attempts = 0usize;
    let mut sleeps = Vec::new();
    let err = validate_sidecar_with_retry_inner(
        dummy_path,
        |path, _| {
            attempts += 1;
            Err(FsError::Io {
                path: path.to_path_buf(),
                source: std::io::Error::from_raw_os_error(13),
            })
        },
        |d| sleeps.push(d),
        true,
    )
    .expect_err("unrelated OS error must not be retried even on Windows");
    assert_eq!(attempts, 1);
    assert!(sleeps.is_empty());
    assert!(matches!(err, CoreError::Fs(FsError::Io { .. })));

    // 4. SymlinkRejected and NotRegularFile fail closed on attempt 1 with ZERO retries.
    for fatal in [
        FsError::SymlinkRejected {
            path: dummy_path.to_path_buf(),
        },
        FsError::NotRegularFile {
            path: dummy_path.to_path_buf(),
        },
    ] {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let err = validate_sidecar_with_retry(
            dummy_path,
            |_, _| {
                attempts += 1;
                match &fatal {
                    FsError::SymlinkRejected { path } => {
                        Err(FsError::SymlinkRejected { path: path.clone() })
                    }
                    FsError::NotRegularFile { path } => {
                        Err(FsError::NotRegularFile { path: path.clone() })
                    }
                    _ => unreachable!(),
                }
            },
            |d| sleeps.push(d),
        )
        .expect_err("symlink / FIFO must never be retried");
        assert_eq!(attempts, 1);
        assert!(sleeps.is_empty());
        assert!(matches!(
            err,
            CoreError::Fs(FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. })
        ));
    }
}

#[test]
fn sqlite_watermarks_monotonic_upsert_revert_reset_prune_and_conversation_query() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    // Lazy-init reads on missing DB do not create usage.db.
    assert!(sink.load_all_watermarks().expect("empty wm").is_empty());
    assert_eq!(
        sink.prune_stale_watermarks("2026-11-01T00:00:00Z")
            .expect("prune missing"),
        0
    );
    assert!(
        sink.read_all_events().expect("read missing").is_empty(),
        "reads on a missing log must stay empty and create nothing"
    );
    assert!(!sink.db_path().exists());

    // Atomic batch + watermark write.
    let wm_initial = LsSyncWatermark {
        cascade_id: "casc_001".to_string(),
        trajectory_id: "traj_v1".to_string(),
        step_offset: 10,
        last_modified_utc: "2026-11-22T10:00:00.123Z".to_string(),
        updated_at_utc: "2026-11-22T10:00:05Z".to_string(),
    };
    let mut root_ev = sample_event("2026-11-22T10:00:01Z", "ls:root_conv_1:1:0");
    root_ev.conversation_id = Some("root_conv_1".to_string());
    root_ev.root_conversation_id = Some("root_conv_1".to_string());
    root_ev.telemetry_source = TelemetrySource::Ls;

    let mut sub_ev = sample_event("2026-11-22T10:00:02Z", "ls:sub_conv_1:1:0");
    sub_ev.conversation_id = Some("sub_conv_1".to_string());
    sub_ev.root_conversation_id = Some("root_conv_1".to_string());
    sub_ev.parent_conversation_id = Some("root_conv_1".to_string());
    sub_ev.telemetry_source = TelemetrySource::Ls;

    let mut other_ev = sample_event("2026-11-22T10:00:03Z", "ls:other_conv:1:0");
    other_ev.conversation_id = Some("other_conv".to_string());
    other_ev.root_conversation_id = Some("other_conv".to_string());
    other_ev.telemetry_source = TelemetrySource::Ls;

    let affected = sink
        .record_batch_checked(&[root_ev, sub_ev, other_ev], Some(&wm_initial))
        .expect("batch with watermark");
    assert_eq!(affected, 3);

    // Same trajectory_id with lower step_offset stays monotonic at 10.
    sink.upsert_watermark(&LsSyncWatermark {
        cascade_id: "casc_001".to_string(),
        trajectory_id: "traj_v1".to_string(),
        step_offset: 7,
        last_modified_utc: "2026-11-22T09:59:00Z".to_string(),
        updated_at_utc: "2026-11-22T10:01:00Z".to_string(),
    })
    .expect("monotonic watermark");
    let wms = sink.load_all_watermarks().expect("load wm");
    assert_eq!(wms.len(), 1);
    assert_eq!(wms[0].step_offset, 10);
    assert_eq!(wms[0].last_modified_utc, "2026-11-22T10:00:00Z");

    // RevertToStep: trajectory_id changes -> accepts reset to lower step_offset 3.
    sink.upsert_watermark(&LsSyncWatermark {
        cascade_id: "casc_001".to_string(),
        trajectory_id: "traj_v2".to_string(),
        step_offset: 3,
        last_modified_utc: "2026-11-22T10:05:00Z".to_string(),
        updated_at_utc: "2026-11-22T10:05:00Z".to_string(),
    })
    .expect("revert reset watermark");
    let wms = sink.load_all_watermarks().expect("load wm after revert");
    assert_eq!(wms[0].trajectory_id, "traj_v2");
    assert_eq!(wms[0].step_offset, 3);

    // Add an older watermark and prune only rows older than cutoff.
    sink.upsert_watermark(&LsSyncWatermark {
        cascade_id: "casc_stale".to_string(),
        trajectory_id: "traj_old".to_string(),
        step_offset: 99,
        last_modified_utc: "2026-08-01T00:00:00Z".to_string(),
        updated_at_utc: "2026-08-01T00:00:00Z".to_string(),
    })
    .expect("insert stale wm");
    let pruned = sink
        .prune_stale_watermarks("2026-09-01T00:00:00Z")
        .expect("prune stale");
    assert_eq!(pruned, 1);
    let remaining = sink.load_all_watermarks().expect("remaining wms");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].cascade_id, "casc_001");
}

#[test]
fn sqlite_v2_to_v3_in_place_migration_preserves_events_and_watermarks_with_readonly_compat() {
    let tmp = TempDir::new().expect("temp dir");
    let db_path = tmp.path().join(USAGE_DB_FILENAME);

    // Seed an authentic schema v2 database on disk with usage_events and ls_sync_watermarks.
    {
        let conn = Connection::open(&db_path).expect("open v2 db");
        conn.execute_batch(
            "CREATE TABLE usage_events (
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
                cascade_step_index      INTEGER CHECK (cascade_step_index IS NULL OR cascade_step_index >= 0)
            );
            CREATE INDEX idx_usage_events_timestamp_utc ON usage_events (timestamp_utc);
            CREATE INDEX idx_usage_events_provider_model ON usage_events (provider, model);
            CREATE UNIQUE INDEX idx_usage_events_response_id
                ON usage_events (response_id) WHERE response_id IS NOT NULL;
            CREATE INDEX idx_usage_events_conversation_ts
                ON usage_events (conversation_id, timestamp_utc DESC, id DESC)
                WHERE conversation_id IS NOT NULL;
            CREATE INDEX idx_usage_events_root_conv_ts
                ON usage_events (root_conversation_id, timestamp_utc DESC, id DESC)
                WHERE root_conversation_id IS NOT NULL;
            CREATE TABLE ls_sync_watermarks (
                cascade_id        TEXT    PRIMARY KEY,
                trajectory_id     TEXT    NOT NULL,
                step_offset       INTEGER NOT NULL CHECK (step_offset >= 0),
                last_modified_utc TEXT    NOT NULL,
                updated_at_utc    TEXT    NOT NULL
            );
            INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, conversation_id, root_conversation_id,
                telemetry_source, cascade_step_index
            ) VALUES (
                '2026-11-22T10:00:00Z', 'ls:conv_v2_001:4:0', 'antigravity', 'gemini-4-neon',
                1200, 300, 600, 50, 400, 'builtin', 'conv_v2_001', 'conv_v2_001',
                'ls', 4
            );
            INSERT INTO ls_sync_watermarks (
                cascade_id, trajectory_id, step_offset, last_modified_utc, updated_at_utc
            ) VALUES (
                'conv_v2_001', 'traj_v2_001', 5, '2026-11-22T10:00:00Z', '2026-11-22T10:00:00Z'
            );
            PRAGMA user_version = 2;",
        )
        .expect("seed v2 schema");
    }

    let before_bytes = fs::read(&db_path).expect("read v2 bytes before");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    // Unmigrated v2 DB remains fully readable read-only without mutating disk.
    let watermarks_before = sink.load_all_watermarks().expect("load watermarks on v2");
    assert_eq!(watermarks_before.len(), 1);
    assert_eq!(watermarks_before[0].cascade_id, "conv_v2_001");
    assert_eq!(watermarks_before[0].step_offset, 5);

    let observed_before = sink
        .load_all_observed_models()
        .expect("load observed_models on v2 returns empty");
    assert!(observed_before.is_empty());

    let summary_before = crate::usage::query_usage_summary_at(
        tmp.path(),
        UsageRange::Days7,
        chrono::DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
            .expect("ts")
            .with_timezone(&chrono::Utc),
    )
    .expect("query summary on v2");
    assert_eq!(summary_before.totals.requests, 1);

    let after_ro_bytes = fs::read(&db_path).expect("read v2 bytes after ro");
    assert_eq!(
        after_ro_bytes, before_bytes,
        "read-only queries on v2 must not mutate disk"
    );

    // First write triggers atomic v2 -> v3 migration in-place.
    let changed = sink
        .upsert_observed_model(&ObservedModel {
            provider: "antigravity".to_string(),
            model: "gemini-4-neon".to_string(),
            compaction_limit_tokens: Some(512_000),
            updated_at_utc: "2026-11-22T10:05:00.250Z".to_string(),
        })
        .expect("migrate v2->v3 and upsert observed_model");
    assert!(changed);

    let conn = Connection::open(&db_path).expect("open migrated v3 db");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("user_version");
    assert_eq!(version, 4);

    // Existing v2 usage_events and ls_sync_watermarks are intact.
    let events_after = sink.read_all_events().expect("read events after v3");
    assert_eq!(events_after.len(), 1);
    assert_eq!(events_after[0].request_id, "ls:conv_v2_001:4:0");

    let wms_after = sink
        .load_all_watermarks()
        .expect("read watermarks after v3");
    assert_eq!(wms_after, watermarks_before);

    let observed_after = sink
        .load_all_observed_models()
        .expect("read observed_models after v3");
    assert_eq!(
        observed_after,
        vec![ObservedModel {
            provider: "antigravity".to_string(),
            model: "gemini-4-neon".to_string(),
            compaction_limit_tokens: Some(512_000),
            updated_at_utc: "2026-11-22T10:05:00Z".to_string(),
        }]
    );
}

#[test]
fn sqlite_observed_models_lazy_read_upsert_on_change_and_check_constraint() {
    let tmp = TempDir::new().expect("temp dir");
    let usage_dir = tmp.path().join("lazy_observed");
    let sink = SqliteUsageSink::new(&usage_dir).expect("sink init");

    // Missing dir/db returns empty without creating files.
    assert!(
        sink.load_all_observed_models()
            .expect("lazy read missing")
            .is_empty()
    );
    assert!(!usage_dir.exists());

    // Insert new row -> Ok(true).
    assert!(
        sink.upsert_observed_model(&ObservedModel {
            provider: "antigravity".to_string(),
            model: "gemini-4-neon".to_string(),
            compaction_limit_tokens: None,
            updated_at_utc: "2026-11-22T10:00:00Z".to_string(),
        })
        .expect("insert None")
    );

    // Identical NULL re-upsert -> Ok(false) (NULL-safe IS NOT), updated_at_utc unchanged.
    assert!(
        !sink
            .upsert_observed_model(&ObservedModel {
                provider: "antigravity".to_string(),
                model: "gemini-4-neon".to_string(),
                compaction_limit_tokens: None,
                updated_at_utc: "2026-11-22T10:01:00Z".to_string(),
            })
            .expect("no-op NULL re-upsert")
    );
    let rows = sink
        .load_all_observed_models()
        .expect("load after NULL no-op");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].updated_at_utc, "2026-11-22T10:00:00Z");

    // None -> Some(512_000) -> Ok(true), updated_at_utc updated.
    assert!(
        sink.upsert_observed_model(&ObservedModel {
            provider: "antigravity".to_string(),
            model: "gemini-4-neon".to_string(),
            compaction_limit_tokens: Some(512_000),
            updated_at_utc: "2026-11-22T10:02:00Z".to_string(),
        })
        .expect("update None -> 512k")
    );

    // Identical Some(512_000) re-upsert -> Ok(false), updated_at_utc unchanged.
    assert!(
        !sink
            .upsert_observed_model(&ObservedModel {
                provider: "antigravity".to_string(),
                model: "gemini-4-neon".to_string(),
                compaction_limit_tokens: Some(512_000),
                updated_at_utc: "2026-11-22T10:03:00Z".to_string(),
            })
            .expect("no-op 512k re-upsert")
    );
    let rows = sink
        .load_all_observed_models()
        .expect("load after 512k no-op");
    assert_eq!(rows[0].compaction_limit_tokens, Some(512_000));
    assert_eq!(rows[0].updated_at_utc, "2026-11-22T10:02:00Z");

    // Changed value 512_000 -> 1_000_000 -> Ok(true).
    assert!(
        sink.upsert_observed_model(&ObservedModel {
            provider: "antigravity".to_string(),
            model: "gemini-4-neon".to_string(),
            compaction_limit_tokens: Some(1_000_000),
            updated_at_utc: "2026-11-22T10:04:00Z".to_string(),
        })
        .expect("update 512k -> 1m")
    );

    // Some(0) violates CHECK constraint without invalidating cached connection.
    let check_err = sink
        .upsert_observed_model(&ObservedModel {
            provider: "openai-codex".to_string(),
            model: "gpt-6.2-astra".to_string(),
            compaction_limit_tokens: Some(0),
            updated_at_utc: "2026-11-22T10:05:00Z".to_string(),
        })
        .expect_err("compaction_limit_tokens = 0 must fail CHECK");
    assert!(matches!(check_err, CoreError::UsageDatabase { .. }));

    // Subsequent valid write on same sink succeeds cleanly.
    assert!(
        sink.upsert_observed_model(&ObservedModel {
            provider: "openai-codex".to_string(),
            model: "gpt-6.2-astra".to_string(),
            compaction_limit_tokens: Some(400_000),
            updated_at_utc: "2026-11-22T10:06:00Z".to_string(),
        })
        .expect("valid write after CHECK error")
    );

    // Verify deterministic ordering by (provider ASC, model ASC).
    let final_rows = sink.load_all_observed_models().expect("final load");
    assert_eq!(
        final_rows,
        vec![
            ObservedModel {
                provider: "antigravity".to_string(),
                model: "gemini-4-neon".to_string(),
                compaction_limit_tokens: Some(1_000_000),
                updated_at_utc: "2026-11-22T10:04:00Z".to_string(),
            },
            ObservedModel {
                provider: "openai-codex".to_string(),
                model: "gpt-6.2-astra".to_string(),
                compaction_limit_tokens: Some(400_000),
                updated_at_utc: "2026-11-22T10:06:00Z".to_string(),
            },
        ]
    );
}

#[test]
fn historical_db_normalization_fixes_placeholders_and_codex_ls_rows_idempotently() {
    let tmp = TempDir::new().expect("temp dir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    // Seed a v3 usage.db with historical unmapped placeholders and mis-classified Codex LS rows.
    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, response_id, model_display_name, telemetry_source
            ) VALUES
            ('2026-11-26T10:00:00Z', 'ls:c1:1:0', 'antigravity', 'MODEL_PLACEHOLDER_M530', 1000, 100, 800, 10, 200, 'builtin', 'r-m530', NULL, 'ls'),
            ('2026-11-26T10:01:00Z', 'ls:c1:2:0', 'antigravity', 'MODEL_PLACEHOLDER_M400', 500, 50, 200, 0, 150, 'builtin', 'r-m400', NULL, 'ls'),
            ('2026-11-26T10:02:00Z', 'ls:c1:3:0', 'gemini', 'gpt-6.2-sol', 700, 70, 300, 5, 180, 'proxy', 'r-codex-ls', 'GPT-6.2 Sol (Codex) (Medium)', 'ls'),
            ('2026-11-26T10:03:00Z', 'ls:c1:4:0', 'gemini', 'codex-next', 300, 30, 0, 0, 120, 'proxy', 'r-codex-next', NULL, 'ls'),
            ('2026-11-26T10:04:00Z', 'ls:c1:5:0', 'vertex_openai', 'gpt-5.2', 400, 40, 100, 0, 100, 'builtin', 'r-vertex-openai', NULL, 'ls'),
            ('2026-11-26T10:05:00Z', 'ls:c1:6:0', 'gemini', 'gemini-4-neon', 600, 60, 400, 0, 90, 'proxy', 'r-gemini', NULL, 'ls'),
            ('2026-11-26T10:06:00Z', 'ls:c1:7:0', 'vertex_claude', 'claude-sonnet-5-5', 900, 90, 500, 0, 110, 'builtin', 'r-vertex-claude', 'Claude Sonnet 5.5', 'reconciled')",
            [],
        )
        .expect("seed historical rows");
        conn.execute(
            "INSERT INTO observed_models (provider, model, compaction_limit_tokens, updated_at_utc) VALUES
            ('vertex_claude', 'claude-sonnet-5-5', 840000, '2026-11-26T10:06:00Z'),
            ('antigravity', 'claude-sonnet-5-5', 400000, '2026-11-25T10:00:00Z'),
            ('vertex_claude', 'claude-opus-5-5', 840000, '2026-11-26T10:07:00Z'),
            ('vertex_openai', 'gpt-5.2', 256000, '2026-11-26T10:04:00Z'),
            ('gemini', 'gemini-4-neon', 1000000, '2026-11-26T10:05:00Z')",
            [],
        )
        .expect("seed historical observed_models");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    // Opening/normalizing fixes historical rows without altering token totals.
    let updated = sink.normalize_historical_rows().expect("normalize");
    assert!(updated >= 6);

    let events = sink.read_all_events().expect("read all");
    assert_eq!(events.len(), 7);
    let by_id: std::collections::HashMap<&str, &UsageEvent> =
        events.iter().map(|e| (e.request_id.as_str(), e)).collect();

    assert_eq!(by_id["ls:c1:1:0"].model, "gemini-4-hydrogen");
    assert_eq!(by_id["ls:c1:1:0"].provider, "antigravity");
    assert_eq!(
        by_id["ls:c1:1:0"].model_display_name.as_deref(),
        Some("Gemini 4 Hydrogen")
    );
    assert_eq!(by_id["ls:c1:1:0"].input_tokens, 1000);

    assert_eq!(by_id["ls:c1:2:0"].model, "claude-opus-5-5");
    assert_eq!(by_id["ls:c1:2:0"].provider, "antigravity");
    assert_eq!(
        by_id["ls:c1:2:0"].model_display_name.as_deref(),
        Some("Claude Opus 5.5")
    );

    assert_eq!(by_id["ls:c1:3:0"].provider, "openai-codex");
    assert_eq!(by_id["ls:c1:3:0"].model, "gpt-6.2-sol");

    assert_eq!(by_id["ls:c1:4:0"].provider, "openai-codex");
    assert_eq!(by_id["ls:c1:5:0"].provider, "antigravity");
    assert_eq!(by_id["ls:c1:6:0"].provider, "gemini");
    assert_eq!(by_id["ls:c1:7:0"].provider, "antigravity");

    // observed_models must be migrated without PK collision and retain the merged limit.
    let observed = sink.load_all_observed_models().expect("load observed");
    assert!(
        observed
            .iter()
            .all(|m| m.provider != "vertex_claude" && m.provider != "vertex_openai"),
        "legacy vertex_* rows must be migrated: {observed:?}"
    );
    let sonnet_obs = observed
        .iter()
        .find(|m| m.provider == "antigravity" && m.model == "claude-sonnet-5-5")
        .expect("merged claude-sonnet-5-5");
    assert_eq!(sonnet_obs.compaction_limit_tokens, Some(840_000));
    assert_eq!(sonnet_obs.updated_at_utc, "2026-11-26T10:06:00Z");
    assert!(observed.iter().any(|m| {
        m.provider == "antigravity"
            && m.model == "claude-opus-5-5"
            && m.compaction_limit_tokens == Some(840_000)
    }));
    assert!(observed.iter().any(|m| {
        m.provider == "antigravity"
            && m.model == "gpt-5.2"
            && m.compaction_limit_tokens == Some(256_000)
    }));
    assert!(observed.iter().any(|m| {
        m.provider == "gemini"
            && m.model == "gemini-4-neon"
            && m.compaction_limit_tokens == Some(1_000_000)
    }));

    // Second run is a zero-row no-op (idempotent).
    assert_eq!(sink.normalize_historical_rows().expect("idempotent"), 0);
}

#[test]
fn historical_db_normalization_strips_tiered_and_resolves_bare_numeric_placeholders_with_exact_token_sums()
 {
    let tmp = TempDir::new().expect("temp dir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, response_id, model_display_name, telemetry_source
            ) VALUES
            ('2026-11-26T10:00:00Z', 'ls:t1:1:0', 'antigravity', 'gemini-4-hydrogen-tiered', 1200, 120, 900, 15, 210, 'builtin', 'r-t1', 'Gemini 4 Hydrogen', 'ls'),
            ('2026-11-26T10:01:00Z', 'ls:t1:2:0', 'antigravity', 'gemini-4-hydrogen-tiered-high', 800, 80, 600, 5, 190, 'builtin', 'r-t2', 'Gemini 4 Hydrogen (High)', 'ls'),
            ('2026-11-26T10:01:30Z', 'ls:t1:2b:0', 'antigravity', 'gemini-4-hydrogen-high-tiered', 200, 20, 100, 0, 120, 'builtin', 'r-t2b', 'Gemini 4 Hydrogen (High)', 'ls'),
            ('2026-11-26T10:02:00Z', 'ls:t1:3:0', 'antigravity', '530', 500, 50, 200, 0, 150, 'builtin', 'r-530', NULL, 'ls'),
            ('2026-11-26T10:03:00Z', 'ls:t1:4:0', 'antigravity', '99999', 100, 10, 0, 0, 50, 'builtin', 'r-unk', NULL, 'ls'),
            ('2026-11-26T10:04:00Z', 'ls:t1:5:0', 'gemini', 'gemini-4-neon-high', 300, 30, 100, 0, 90, 'proxy', 'r-non-tiered', NULL, 'ls'),
            ('2026-11-26T10:05:00Z', 'proxy:h-med', 'antigravity', 'gemini-4-hydrogen-medium', 400, 40, 100, 0, 100, 'builtin', 'r-h-med', NULL, 'proxy'),
            ('2026-11-26T10:06:00Z', 'proxy:c-med', 'antigravity', 'models/claude-opus-5-5-medium', 250, 25, 50, 0, 80, 'builtin', 'r-c-med', NULL, 'proxy'),
            ('2026-11-26T10:07:00Z', 'proxy:o-on', 'ollama', 'gemma4:31b-on', 150, 15, 0, 0, 70, 'proxy', 'r-o-on', NULL, 'proxy'),
            ('2026-11-26T10:08:00Z', 'proxy:o-max', 'ollama', 'companion/kimi-k3.1-pro-max', 160, 16, 0, 0, 75, 'proxy', 'r-o-max', NULL, 'proxy'),
            ('2026-11-26T10:09:00Z', 'proxy:q-max', 'ollama', 'qwen3-max', 170, 17, 0, 0, 60, 'proxy', 'r-q-max', NULL, 'proxy'),
            ('2026-11-26T10:10:00Z', 'ls:disp', 'antigravity', 'Gemini 5 Nova (High)', 180, 18, 0, 0, 65, 'builtin', 'r-disp', 'Gemini 5 Nova (High)', 'ls')",
            [],
        )
        .expect("seed tiered and numeric rows");
        conn.execute(
            "INSERT INTO observed_models (provider, model, compaction_limit_tokens, updated_at_utc) VALUES
            ('antigravity', 'gemini-4-hydrogen', 835584, '2026-11-26T10:00:00Z'),
            ('antigravity', 'gemini-4-hydrogen-tiered-high', 900000, '2026-11-26T10:05:00Z'),
            ('antigravity', 'gemini-4-hydrogen-medium', 850000, '2026-11-26T10:06:00Z'),
            ('ollama', 'gemma4:31b-on', 131072, '2026-11-26T10:07:00Z'),
            ('ollama', 'qwen-max', 131072, '2026-11-26T10:09:00Z')",
            [],
        )
        .expect("seed observed_models with variants");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    // 9 usage_events rows + 3 observed_models variant rows = 12 normalized updates in 1 pass.
    assert_eq!(sink.normalize_historical_rows().expect("normalize"), 12);
    assert_eq!(sink.normalize_historical_rows().expect("idempotent"), 0);

    let events = sink.read_all_events().expect("read all");
    assert_eq!(events.len(), 12);
    let by_id: std::collections::HashMap<&str, &UsageEvent> =
        events.iter().map(|e| (e.request_id.as_str(), e)).collect();

    assert_eq!(by_id["ls:t1:1:0"].model, "gemini-4-hydrogen");
    assert_eq!(by_id["ls:t1:2:0"].model, "gemini-4-hydrogen");
    assert_eq!(by_id["ls:t1:2b:0"].model, "gemini-4-hydrogen");
    assert_eq!(by_id["ls:t1:3:0"].model, "gemini-4-hydrogen");
    assert_eq!(
        by_id["ls:t1:3:0"].model_display_name.as_deref(),
        Some("Gemini 4 Hydrogen")
    );
    // Unmapped all-digit placeholder and display-name fallback remain untouched;
    // non-tiered effort suffixes, prefixes, and curated Ollama variants are canonicalized.
    assert_eq!(by_id["ls:t1:4:0"].model, "99999");
    assert_eq!(by_id["ls:t1:5:0"].model, "gemini-4-neon");
    assert_eq!(by_id["proxy:h-med"].model, "gemini-4-hydrogen");
    assert_eq!(by_id["proxy:c-med"].model, "claude-opus-5-5");
    assert_eq!(by_id["proxy:o-on"].model, "gemma4:31b");
    assert_eq!(by_id["proxy:o-max"].model, "kimi-k3.1-pro");
    assert_eq!(by_id["proxy:q-max"].model, "qwen3-max");
    assert_eq!(by_id["ls:disp"].model, "Gemini 5 Nova (High)");

    let observed = sink.load_all_observed_models().expect("load observed");
    assert_eq!(
        observed,
        vec![
            ObservedModel {
                provider: "antigravity".to_string(),
                model: "gemini-4-hydrogen".to_string(),
                compaction_limit_tokens: Some(900_000),
                updated_at_utc: "2026-11-26T10:06:00Z".to_string(),
            },
            ObservedModel {
                provider: "ollama".to_string(),
                model: "gemma4:31b".to_string(),
                compaction_limit_tokens: Some(131_072),
                updated_at_utc: "2026-11-26T10:07:00Z".to_string(),
            },
            ObservedModel {
                provider: "ollama".to_string(),
                model: "qwen-max".to_string(),
                compaction_limit_tokens: Some(131_072),
                updated_at_utc: "2026-11-26T10:09:00Z".to_string(),
            },
        ]
    );

    // Exact token sums preserved across all rows.
    assert_eq!(
        events.iter().map(|e| e.input_tokens).sum::<u64>(),
        1200 + 800 + 200 + 500 + 100 + 300 + 400 + 250 + 150 + 160 + 170 + 180
    );
    assert_eq!(
        events.iter().map(|e| e.output_tokens).sum::<u64>(),
        120 + 80 + 20 + 50 + 10 + 30 + 40 + 25 + 15 + 16 + 17 + 18
    );
    assert_eq!(
        events.iter().map(|e| e.cached_tokens).sum::<u64>(),
        900 + 600 + 100 + 200 + 100 + 100 + 50
    );
    assert_eq!(events.iter().map(|e| e.reasoning_tokens).sum::<u64>(), 20);

    // Verify Usage -> By Model merges all five gemini-4-hydrogen rows into one row.
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-26T12:00:00Z")
        .expect("parse now")
        .with_timezone(&chrono::Utc);
    let summary =
        crate::usage::query_usage_summary_at(&db_dir, crate::usage::UsageRange::Today, now)
            .expect("query summary");
    let hydrogen_rows: Vec<_> = summary
        .by_model
        .iter()
        .filter(|r| r.key == "gemini-4-hydrogen")
        .collect();
    assert_eq!(hydrogen_rows.len(), 1);
    assert_eq!(hydrogen_rows[0].requests, 5);
    assert_eq!(hydrogen_rows[0].input_tokens, 3100);
    assert_eq!(hydrogen_rows[0].output_tokens, 310);
    assert_eq!(hydrogen_rows[0].cached_tokens, 1900);
    assert_eq!(hydrogen_rows[0].reasoning_tokens, 20);
}

#[test]
fn sqlite_v3_to_v4_migration_preserves_rows_and_reconciles_and_backfills_project() {
    let tmp = TempDir::new().expect("temp dir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    // Seed a v3 DB (no `project` column) and confirm read-only reads & summaries succeed.
    {
        let conn = Connection::open(&db_path).expect("open raw v3 db");
        conn.execute_batch(
            "CREATE TABLE usage_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp_utc TEXT NOT NULL,
                request_id TEXT NOT NULL UNIQUE,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                input_tokens INTEGER NOT NULL CHECK (input_tokens >= 0),
                output_tokens INTEGER NOT NULL CHECK (output_tokens >= 0),
                cached_tokens INTEGER NOT NULL CHECK (cached_tokens >= 0),
                reasoning_tokens INTEGER NOT NULL CHECK (reasoning_tokens >= 0),
                latency_ms INTEGER NOT NULL CHECK (latency_ms >= 0),
                source TEXT NOT NULL,
                response_id TEXT,
                conversation_id TEXT,
                root_conversation_id TEXT,
                parent_conversation_id TEXT,
                cache_write_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cache_write_tokens >= 0),
                ttft_ms INTEGER CHECK (ttft_ms IS NULL OR ttft_ms >= 0),
                model_display_name TEXT,
                telemetry_source TEXT NOT NULL DEFAULT 'proxy'
                    CHECK (telemetry_source IN ('proxy', 'ls', 'reconciled')),
                cascade_step_index INTEGER CHECK (cascade_step_index IS NULL OR cascade_step_index >= 0)
            );
            CREATE UNIQUE INDEX idx_usage_events_response_id
                ON usage_events (response_id) WHERE response_id IS NOT NULL;
            CREATE TABLE ls_sync_watermarks (
                cascade_id TEXT PRIMARY KEY,
                trajectory_id TEXT NOT NULL,
                step_offset INTEGER NOT NULL CHECK (step_offset >= 0),
                last_modified_utc TEXT NOT NULL,
                updated_at_utc TEXT NOT NULL
            );
            CREATE TABLE observed_models (
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                compaction_limit_tokens INTEGER CHECK (compaction_limit_tokens IS NULL OR compaction_limit_tokens > 0),
                updated_at_utc TEXT NOT NULL,
                PRIMARY KEY (provider, model)
            );
            INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, conversation_id, telemetry_source
            ) VALUES (
                '2026-11-26T10:00:00Z', 'proxy:legacy-v3', 'gemini', 'gemini-4-carbon',
                500, 100, 200, 10, 300, 'proxy', 'conv_v3_legacy', 'proxy'
            );
            PRAGMA user_version = 3;",
        )
        .expect("seed v3 db");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    // Read-only reads on v3 DB before any write must succeed with project = None.
    let before = sink.read_all_events().expect("read v3");
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].project, None);
    // Read-only summary on v3 DB groups legacy rows under "" unattributed bucket.
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-26T12:00:00Z")
        .expect("now")
        .with_timezone(&chrono::Utc);
    let summary_v3 =
        crate::usage::query_usage_summary_at(&db_dir, crate::usage::UsageRange::Today, now)
            .expect("summary v3");
    assert_eq!(summary_v3.by_project.len(), 1);
    assert_eq!(summary_v3.by_project[0].key, "");
    assert_eq!(summary_v3.by_project[0].requests, 1);

    // Backfill migrates v3 -> v4 and populates project IS NULL rows.
    let backfilled = sink
        .backfill_project_for_conversation("conv_v3_legacy", "file:///workspace/acme-web/")
        .expect("backfill v3->v4");
    assert_eq!(backfilled, 1);
    // Second backfill is a 0-row no-op because project is already populated.
    assert_eq!(
        sink.backfill_project_for_conversation("conv_v3_legacy", "/workspace/acme-other")
            .expect("backfill idempotent"),
        0
    );

    let conn = Connection::open(&db_path).expect("open migrated v4 db");
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("user_version");
    assert_eq!(version, 4);

    // Commutative project reconciliation: LS wins over proxy heuristic regardless of order.
    let mut proxy_first = sample_event("2026-11-26T10:05:00Z", "proxy:p1");
    proxy_first.response_id = Some("resp-proj-1".to_string());
    proxy_first.telemetry_source = TelemetrySource::Proxy;
    proxy_first.project = Some("/workspace/proxy-guess".to_string());

    let mut ls_second = sample_event("2026-11-26T10:05:01Z", "ls:c1:1:0");
    ls_second.response_id = Some("resp-proj-1".to_string());
    ls_second.conversation_id = Some("conv_proj_1".to_string());
    ls_second.telemetry_source = TelemetrySource::Ls;
    ls_second.project = Some("file:///workspace/acme-api/".to_string());

    let mut ls_first = sample_event("2026-11-26T10:06:00Z", "ls:c2:1:0");
    ls_first.response_id = Some("resp-proj-2".to_string());
    ls_first.conversation_id = Some("conv_proj_2".to_string());
    ls_first.telemetry_source = TelemetrySource::Ls;
    ls_first.project = Some("/workspace/acme-api".to_string());

    let mut proxy_second = sample_event("2026-11-26T10:06:01Z", "proxy:p2");
    proxy_second.response_id = Some("resp-proj-2".to_string());
    proxy_second.telemetry_source = TelemetrySource::Proxy;
    proxy_second.project = Some("/workspace/proxy-guess".to_string());

    // Proxy with NULL project enriched by LS later.
    let mut proxy_null = sample_event("2026-11-26T10:07:00Z", "proxy:p3");
    proxy_null.response_id = Some("resp-proj-3".to_string());
    proxy_null.telemetry_source = TelemetrySource::Proxy;
    proxy_null.project = None;

    let mut ls_enriches = sample_event("2026-11-26T10:07:01Z", "ls:c3:1:0");
    ls_enriches.response_id = Some("resp-proj-3".to_string());
    ls_enriches.conversation_id = Some("conv_proj_3".to_string());
    ls_enriches.telemetry_source = TelemetrySource::Ls;
    ls_enriches.project = Some("/workspace/acme-web".to_string());

    // Sub-agent row with root_conversation_id = conv_root_1 and NULL project.
    let mut sub_row = sample_event("2026-11-26T10:08:00Z", "ls:sub1:1:0");
    sub_row.conversation_id = Some("conv_sub_1".to_string());
    sub_row.root_conversation_id = Some("conv_root_1".to_string());
    sub_row.telemetry_source = TelemetrySource::Ls;
    sub_row.project = None;

    sink.record_batch_checked(
        &[
            proxy_first,
            ls_second,
            ls_first,
            proxy_second,
            proxy_null,
            ls_enriches,
            sub_row,
        ],
        None,
    )
    .expect("record reconciliation batch");

    // Backfilling root_conversation_id updates sub-agent row with project IS NULL.
    assert_eq!(
        sink.backfill_project_for_conversation("conv_root_1", "/workspace/acme-root")
            .expect("backfill root"),
        1
    );

    let all = sink.read_all_events().expect("read all v4");
    let by_resp: std::collections::HashMap<Option<&str>, &UsageEvent> = all
        .iter()
        .filter(|e| e.response_id.is_some())
        .map(|e| (e.response_id.as_deref(), e))
        .collect();
    assert_eq!(
        by_resp[&Some("resp-proj-1")].project.as_deref(),
        Some("/workspace/acme-api")
    );
    assert_eq!(
        by_resp[&Some("resp-proj-2")].project.as_deref(),
        Some("/workspace/acme-api")
    );
    assert_eq!(
        by_resp[&Some("resp-proj-3")].project.as_deref(),
        Some("/workspace/acme-web")
    );

    let sub = all
        .iter()
        .find(|e| e.request_id == "ls:sub1:1:0")
        .expect("sub row");
    assert_eq!(sub.project.as_deref(), Some("/workspace/acme-root"));
}

#[test]
fn startup_normalization_and_backfill_merge_worktree_projects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let main_repo = tmp.path().join("acme-web");
    fs::create_dir_all(main_repo.join(".git").join("worktrees")).expect("main .git");
    let main_repo_norm =
        crate::usage::sanitize_project_path(&main_repo.to_string_lossy()).expect("main norm");

    let named_wt = tmp
        .path()
        .join(".gemini")
        .join("antigravity")
        .join("worktrees")
        .join("acme-web")
        .join("feat-rollup");
    fs::create_dir_all(&named_wt).expect("named wt");
    fs::write(
        named_wt.join(".git"),
        format!("gitdir: {main_repo_norm}/.git/worktrees/feat-rollup\n"),
    )
    .expect("named .git");
    let named_wt_norm =
        crate::usage::sanitize_project_path(&named_wt.to_string_lossy()).expect("named norm");

    let uuid_wt = tmp
        .path()
        .join(".gemini")
        .join("antigravity")
        .join("worktrees")
        .join("123e4567-e89b-12d3-a456-426614174000")
        .join("worker-1");
    fs::create_dir_all(&uuid_wt).expect("uuid wt");
    fs::write(
        uuid_wt.join(".git"),
        format!("gitdir: {main_repo_norm}/.git/worktrees/worker-1\n"),
    )
    .expect("uuid .git");
    let uuid_wt_norm =
        crate::usage::sanitize_project_path(&uuid_wt.to_string_lossy()).expect("uuid norm");

    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("usage dir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    // Seed a v4 DB directly with raw worktree project strings (simulating pre-fix rows).
    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        let mut stmt = conn
            .prepare(
                "INSERT INTO usage_events (
                    timestamp_utc, request_id, provider, model,
                    input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                    latency_ms, source, response_id, conversation_id, root_conversation_id,
                    telemetry_source, ttft_ms, model_display_name, project
                ) VALUES (?1, ?2, 'gemini', 'gemini-4-carbon', ?3, ?4, 0, 0, 100, 'proxy', ?5, ?6, ?7, ?8, 50, 'Gemini 4', ?9)",
            )
            .expect("prepare seed");
        stmt.execute(params![
            "2026-11-26T10:00:00Z",
            "ls:main:1",
            100_i64,
            20_i64,
            "resp-main-1",
            "conv_main_1",
            Option::<&str>::None,
            "ls",
            &main_repo_norm
        ])
        .expect("seed main");
        stmt.execute(params![
            "2026-11-26T10:01:00Z",
            "ls:named:1",
            200_i64,
            40_i64,
            "resp-named-1",
            "conv_named_1",
            Option::<&str>::None,
            "ls",
            &named_wt_norm
        ])
        .expect("seed named wt");
        stmt.execute(params![
            "2026-11-26T10:02:00Z",
            "ls:uuid:1",
            300_i64,
            60_i64,
            "resp-uuid-1",
            "conv_uuid_1",
            Some("conv_main_1"),
            "ls",
            &uuid_wt_norm
        ])
        .expect("seed uuid wt");
    }

    // Opening via SqliteUsageSink + normalize_historical_rows merges all 3 into main_repo_norm.
    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    assert_eq!(sink.normalize_historical_rows().expect("normalize"), 2);
    assert_eq!(sink.normalize_historical_rows().expect("idempotent"), 0);

    let now = chrono::DateTime::parse_from_rfc3339("2026-11-26T12:00:00Z")
        .expect("now")
        .with_timezone(&chrono::Utc);
    let summary =
        crate::usage::query_usage_summary_at(&db_dir, crate::usage::UsageRange::Today, now)
            .expect("summary");
    assert_eq!(summary.by_project.len(), 1);
    assert_eq!(summary.by_project[0].key, main_repo_norm);
    assert_eq!(summary.by_project[0].requests, 3);
    assert_eq!(summary.by_project[0].input_tokens, 600);
    assert_eq!(summary.by_project[0].output_tokens, 120);
    assert_eq!(
        summary.by_project.iter().map(|r| r.requests).sum::<u64>(),
        summary.totals.requests
    );
    assert_eq!(
        summary
            .by_project
            .iter()
            .map(|r| r.input_tokens)
            .sum::<u64>(),
        summary.totals.input_tokens
    );

    // Deleted worktree rows (still containing /.gemini/antigravity/worktrees/) are upgraded
    // by both backfill_project_for_conversation and LS upsert, while canonical rows stay no-op.
    let deleted_wt =
        "/home/dev/.gemini/antigravity/worktrees/999e4567-e89b-12d3-a456-426614174000/worker-9";
    let mut stale_null = sample_event("2026-11-26T10:10:00Z", "ls:stale-null:1");
    stale_null.conversation_id = Some("conv_stale_root".to_string());
    stale_null.telemetry_source = TelemetrySource::Ls;
    stale_null.project = None;

    let mut stale_wt = sample_event("2026-11-26T10:11:00Z", "ls:stale-wt:1");
    stale_wt.conversation_id = Some("conv_stale_child".to_string());
    stale_wt.root_conversation_id = Some("conv_stale_root".to_string());
    stale_wt.telemetry_source = TelemetrySource::Ls;
    stale_wt.project = Some(deleted_wt.to_string());

    let mut upsert_wt = sample_event("2026-11-26T10:12:00Z", "ls:upsert-wt:1");
    upsert_wt.response_id = Some("resp-upsert-wt".to_string());
    upsert_wt.conversation_id = Some("conv_upsert_wt".to_string());
    upsert_wt.telemetry_source = TelemetrySource::Ls;
    upsert_wt.ttft_ms = Some(40);
    upsert_wt.model_display_name = Some("Gemini 4".to_string());
    upsert_wt.project = Some(deleted_wt.to_string());

    sink.record_batch_checked(&[stale_null, stale_wt, upsert_wt], None)
        .expect("record stale rows");

    // backfill_project_for_conversation upgrades BOTH NULL and stale worktree rows.
    assert_eq!(
        sink.backfill_project_for_conversation("conv_stale_root", &main_repo_norm)
            .expect("backfill upgrades null and worktree"),
        2
    );
    // Subsequent backfill with another project does not overwrite canonical project.
    assert_eq!(
        sink.backfill_project_for_conversation("conv_stale_root", "/workspace/other")
            .expect("backfill does not clobber canonical"),
        0
    );

    // LS upsert with canonical project overwrites existing unresolved worktree project.
    let mut upsert_canonical = sample_event("2026-11-26T10:12:01Z", "ls:upsert-wt:2");
    upsert_canonical.response_id = Some("resp-upsert-wt".to_string());
    upsert_canonical.conversation_id = Some("conv_upsert_wt".to_string());
    upsert_canonical.telemetry_source = TelemetrySource::Ls;
    upsert_canonical.ttft_ms = Some(40);
    upsert_canonical.model_display_name = Some("Gemini 4".to_string());
    upsert_canonical.project = Some(main_repo_norm.clone());
    let upgraded = sink
        .record_batch_checked(&[upsert_canonical], None)
        .expect("upgrade via upsert");
    assert_eq!(upgraded, 1);

    // Duplicate LS / SIDE_QUESTION upsert against already-canonical row is a 0-row no-op.
    let mut side_question_dup = sample_event("2026-11-26T10:12:02Z", "ls:sideq:1");
    side_question_dup.response_id = Some("resp-upsert-wt".to_string());
    side_question_dup.conversation_id = Some("conv_sideq".to_string());
    side_question_dup.telemetry_source = TelemetrySource::Ls;
    side_question_dup.ttft_ms = Some(40);
    side_question_dup.model_display_name = Some("Gemini 4".to_string());
    side_question_dup.project = Some("/workspace/other".to_string());
    let sideq_changed = sink
        .record_batch_checked(&[side_question_dup], None)
        .expect("side question no-op");
    assert_eq!(sideq_changed, 0);

    let all = sink.read_all_events().expect("read all");
    let upgraded_row = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("resp-upsert-wt"))
        .expect("upgraded row");
    assert_eq!(
        upgraded_row.project.as_deref(),
        Some(main_repo_norm.as_str())
    );
    assert_eq!(
        upgraded_row.conversation_id.as_deref(),
        Some("conv_upsert_wt")
    );
}

#[test]
fn agy_project_authority_in_upsert_and_backfill_never_downgrades() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sink = SqliteUsageSink::new(dir.path().to_path_buf()).expect("sink");

    // 1. Existing LS row with legacy raw repo path is upgraded by authoritative agy: key.
    let mut legacy_ls = sample_event("2026-11-26T11:00:00Z", "ls:agy-auth:1");
    legacy_ls.response_id = Some("resp-agy-auth".to_string());
    legacy_ls.conversation_id = Some("conv_agy_auth".to_string());
    legacy_ls.telemetry_source = TelemetrySource::Ls;
    legacy_ls.ttft_ms = Some(30);
    legacy_ls.model_display_name = Some("Gemini 4".to_string());
    legacy_ls.project = Some("/workspace/acme-web".to_string());
    sink.record_checked(&legacy_ls).expect("insert legacy ls");

    let mut agy_upgrade = sample_event("2026-11-26T11:00:01Z", "ls:agy-auth:2");
    agy_upgrade.response_id = Some("resp-agy-auth".to_string());
    agy_upgrade.conversation_id = Some("conv_agy_auth".to_string());
    agy_upgrade.telemetry_source = TelemetrySource::Ls;
    agy_upgrade.ttft_ms = Some(30);
    agy_upgrade.model_display_name = Some("Gemini 4".to_string());
    agy_upgrade.project = Some("agy:proj-acme-web".to_string());
    assert_eq!(
        sink.record_batch_checked(&[agy_upgrade], None)
            .expect("upgrade raw path to agy"),
        1
    );

    // 2. Duplicate LS / SIDE_QUESTION upsert against already-agy: row is a 0-row no-op.
    let mut side_q = sample_event("2026-11-26T11:00:02Z", "ls:agy-auth:3");
    side_q.response_id = Some("resp-agy-auth".to_string());
    side_q.conversation_id = Some("conv_sideq_agy".to_string());
    side_q.telemetry_source = TelemetrySource::Ls;
    side_q.ttft_ms = Some(30);
    side_q.model_display_name = Some("Gemini 4".to_string());
    side_q.project = Some("agy:proj-other".to_string());
    assert_eq!(
        sink.record_batch_checked(&[side_q], None)
            .expect("side question no-op on agy row"),
        0
    );

    // 3. Proxy reconciliation with raw path never downgrades existing agy: project.
    let mut proxy_reconcile = sample_event("2026-11-26T11:00:03Z", "proxy:agy-auth:4");
    proxy_reconcile.response_id = Some("resp-agy-auth".to_string());
    proxy_reconcile.conversation_id = Some("conv_agy_auth".to_string());
    proxy_reconcile.telemetry_source = TelemetrySource::Proxy;
    proxy_reconcile.project = Some("/workspace/acme-web".to_string());
    assert_eq!(
        sink.record_batch_checked(&[proxy_reconcile], None)
            .expect("proxy reconcile keeps agy"),
        1
    );

    let all = sink.read_all_events().expect("read all");
    let row = all
        .iter()
        .find(|e| e.response_id.as_deref() == Some("resp-agy-auth"))
        .expect("row");
    assert_eq!(row.project.as_deref(), Some("agy:proj-acme-web"));
    assert_eq!(row.telemetry_source, TelemetrySource::Reconciled);

    // 4. backfill_project_for_conversation with agy: upgrades NULL, worktree, and raw path,
    //    while non-agy backfill never downgrades an existing agy: row.
    let mut raw_row = sample_event("2026-11-26T11:01:00Z", "proxy:bf:1");
    raw_row.conversation_id = Some("conv_bf_agy".to_string());
    raw_row.project = Some("/workspace/acme-web".to_string());
    let mut null_row = sample_event("2026-11-26T11:01:01Z", "proxy:bf:2");
    null_row.root_conversation_id = Some("conv_bf_agy".to_string());
    null_row.project = None;
    sink.record_batch_checked(&[raw_row, null_row], None)
        .expect("seed bf rows");

    assert_eq!(
        sink.backfill_project_for_conversation("conv_bf_agy", "agy:proj-acme-web")
            .expect("backfill agy upgrades raw and null"),
        2
    );
    assert_eq!(
        sink.backfill_project_for_conversation("conv_bf_agy", "/workspace/other")
            .expect("raw path backfill must not downgrade agy"),
        0
    );
    assert_eq!(
        sink.backfill_project_for_conversation("conv_bf_agy", "agy:proj-other")
            .expect("agy backfill must not overwrite existing agy"),
        0
    );
}

#[test]
fn backfill_agy_projects_from_summaries_db_upgrades_historical_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sink = SqliteUsageSink::new(dir.path().to_path_buf()).expect("sink");

    // Seed usage.db with NULL, worktree, raw path, subagent, already-agy, and unmapped CLI rows.
    let mut ev_null = sample_event("2026-11-26T12:00:00Z", "proxy:hist:1");
    ev_null.conversation_id = Some("conv_hist_null".to_string());
    ev_null.project = None;

    let mut ev_wt = sample_event("2026-11-26T12:00:01Z", "proxy:hist:2");
    ev_wt.conversation_id = Some("conv_hist_wt".to_string());
    ev_wt.project = Some("/home/dev/.gemini/antigravity/worktrees/acme-web/feat-1".to_string());

    let mut ev_raw = sample_event("2026-11-26T12:00:02Z", "proxy:hist:3");
    ev_raw.conversation_id = Some("conv_hist_raw".to_string());
    ev_raw.project = Some("/workspace/acme-web".to_string());

    let mut ev_sub = sample_event("2026-11-26T12:00:03Z", "proxy:hist:4");
    ev_sub.conversation_id = Some("conv_hist_sub".to_string());
    ev_sub.root_conversation_id = Some("conv_hist_raw".to_string());
    ev_sub.project = Some("/workspace/acme-web".to_string());

    let mut ev_agy = sample_event("2026-11-26T12:00:04Z", "proxy:hist:5");
    ev_agy.conversation_id = Some("conv_hist_agy".to_string());
    ev_agy.project = Some("agy:proj-existing".to_string());

    let mut ev_cli = sample_event("2026-11-26T12:00:05Z", "proxy:hist:6");
    ev_cli.conversation_id = Some("conv_hist_cli".to_string());
    ev_cli.project = Some("/workspace/cli-only".to_string());

    sink.record_batch_checked(&[ev_null, ev_wt, ev_raw, ev_sub, ev_agy, ev_cli], None)
        .expect("seed usage rows");

    // Create temp WAL-mode conversation_summaries.db.
    let summaries_db = dir.path().join("conversation_summaries.db");
    let conn = Connection::open(&summaries_db).expect("open summaries db");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE conversation_summaries (
             conversation_id TEXT PRIMARY KEY,
             project_id TEXT NOT NULL DEFAULT ''
         );
         INSERT INTO conversation_summaries (conversation_id, project_id) VALUES
             ('conv_hist_null', 'proj-acme-cloud'),
             ('conv_hist_wt', 'proj-acme-web'),
             ('conv_hist_raw', 'proj-acme-web'),
             ('conv_hist_agy', 'proj-should-not-overwrite');",
    )
    .expect("seed summaries db");

    let updated = sink
        .backfill_agy_projects_from_summaries_db(&summaries_db)
        .expect("backfill from summaries db");
    assert_eq!(updated, 4);

    // Idempotent second run updates 0 rows.
    assert_eq!(
        sink.backfill_agy_projects_from_summaries_db(&summaries_db)
            .expect("idempotent second run"),
        0
    );

    let all = sink.read_all_events().expect("read all");
    let by_req = |req: &str| {
        all.iter()
            .find(|e| e.request_id == req)
            .expect("event")
            .project
            .as_deref()
    };
    assert_eq!(by_req("proxy:hist:1"), Some("agy:proj-acme-cloud"));
    assert_eq!(by_req("proxy:hist:2"), Some("agy:proj-acme-web"));
    assert_eq!(by_req("proxy:hist:3"), Some("agy:proj-acme-web"));
    assert_eq!(by_req("proxy:hist:4"), Some("agy:proj-acme-web"));
    assert_eq!(by_req("proxy:hist:5"), Some("agy:proj-existing"));
    assert_eq!(by_req("proxy:hist:6"), Some("/workspace/cli-only"));
}

#[test]
fn backfill_agy_projects_from_summaries_dbs_merges_multiple_sources_in_priority_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sink = SqliteUsageSink::new(dir.path().to_path_buf()).expect("sink");

    let mut ev_both = sample_event("2026-11-26T12:00:00Z", "multi:1");
    ev_both.conversation_id = Some("conv_both".to_string());
    ev_both.project = None;

    let mut ev_cli_wt = sample_event("2026-11-26T12:00:01Z", "multi:2");
    ev_cli_wt.conversation_id = Some("conv_desk_only".to_string());
    ev_cli_wt.project =
        Some("/home/dev/.gemini/antigravity-cli/worktrees/acme-web/feat-1".to_string());

    sink.record_batch_checked(&[ev_both, ev_cli_wt], None)
        .expect("seed events");

    let db_cli = dir.path().join("cli_summaries.db");
    let c1 = Connection::open(&db_cli).expect("open cli db");
    c1.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, project_id TEXT NOT NULL);
         INSERT INTO conversation_summaries VALUES ('conv_both', 'proj-cli-wins');",
    )
    .expect("seed cli db");

    let db_desk = dir.path().join("desk_summaries.db");
    let c2 = Connection::open(&db_desk).expect("open desk db");
    c2.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, project_id TEXT NOT NULL);
         INSERT INTO conversation_summaries VALUES
             ('conv_both', 'proj-desk-loses'),
             ('conv_desk_only', 'proj-desk-app');",
    )
    .expect("seed desk db");

    let updated = sink
        .backfill_agy_projects_from_summaries_dbs(&[dir.path().join("missing.db"), db_cli, db_desk])
        .expect("multi-db backfill");
    assert_eq!(updated, 2);

    let all = sink.read_all_events().expect("read all");
    assert_eq!(all[0].project.as_deref(), Some("agy:proj-cli-wins"));
    assert_eq!(all[1].project.as_deref(), Some("agy:proj-desk-app"));
}

#[test]
fn historical_db_normalization_never_reclassifies_gpt_oss_as_codex() {
    let tmp = TempDir::new().expect("temp dir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, response_id, telemetry_source
            ) VALUES
            ('2026-11-26T10:00:00Z', 'ls:oss:1', 'gemini', 'gpt-oss:120b', 100, 10, 0, 0, 100, 'proxy', 'r-oss-1', 'ls'),
            ('2026-11-26T10:01:00Z', 'ls:oss:2', 'gemini', 'gpt-oss-120b', 200, 20, 0, 0, 100, 'proxy', 'r-oss-2', 'reconciled'),
            ('2026-11-26T10:02:00Z', 'ls:oss:3', 'gemini', 'companion/gpt-oss:20b', 300, 30, 0, 0, 100, 'proxy', 'r-oss-3', 'ls'),
            ('2026-11-26T10:03:00Z', 'ls:oss:4', 'gemini', 'companion/gpt-oss-20b', 400, 40, 0, 0, 100, 'proxy', 'r-oss-4', 'reconciled'),
            ('2026-11-26T10:04:00Z', 'ls:codex:1', 'gemini', 'gpt-6.2-sol', 500, 50, 0, 0, 100, 'proxy', 'r-codex-1', 'ls')",
            [],
        )
        .expect("seed gpt-oss and codex rows");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    assert_eq!(sink.normalize_historical_rows().expect("normalize"), 3);
    assert_eq!(sink.normalize_historical_rows().expect("idempotent"), 0);

    let events = sink.read_all_events().expect("read all");
    let by_id: std::collections::HashMap<&str, &UsageEvent> =
        events.iter().map(|e| (e.request_id.as_str(), e)).collect();
    for oss_id in ["ls:oss:1", "ls:oss:2", "ls:oss:3", "ls:oss:4"] {
        assert_eq!(
            by_id[oss_id].provider, "gemini",
            "{oss_id} must never be reclassified as openai-codex"
        );
    }
    assert_eq!(by_id["ls:oss:3"].model, "gpt-oss:20b");
    assert_eq!(by_id["ls:oss:4"].model, "gpt-oss-20b");
    assert_eq!(by_id["ls:codex:1"].provider, "openai-codex");
}

fn has_parent_conv_index(conn: &Connection) -> bool {
    let mut stmt = conn
        .prepare("PRAGMA index_list(usage_events)")
        .expect("index_list");
    let names: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .expect("query index names")
        .map(|r| r.expect("index name"))
        .collect();
    names
        .iter()
        .any(|name| name == "idx_usage_events_parent_conv")
}

#[test]
fn parent_conversation_index_exists_for_fresh_and_existing_v4_databases() {
    // Fresh database: the index is part of the v4 shape.
    let fresh = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(fresh.path()).expect("sink init");
    sink.record(sample_event("2026-11-22T22:00:00Z", "req-1"));
    let conn = Connection::open(sink.db_path()).expect("open db");
    assert!(
        has_parent_conv_index(&conn),
        "fresh v4 database must carry the session-tree index"
    );
    drop(conn);

    // Database written by an older build: v4, populated, no index. The next
    // read-write open must add it without a schema-version bump.
    let existing = TempDir::new().expect("temp dir");
    let legacy_path = existing.path().join(USAGE_DB_FILENAME);
    {
        let conn = Connection::open(&legacy_path).expect("create legacy db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("legacy schema");
        conn.execute_batch(
            "DROP INDEX idx_usage_events_parent_conv;
             INSERT INTO usage_events (
                 timestamp_utc, request_id, provider, model, input_tokens,
                 output_tokens, cached_tokens, reasoning_tokens, latency_ms,
                 source, conversation_id, root_conversation_id, parent_conversation_id
             ) VALUES (
                 '2026-11-22T22:00:00Z', 'legacy-1', 'ollama', 'deepseek-v4.1-flash',
                 10, 1, 5, 0, 100, 'proxy',
                 '00000000-0000-0000-0000-000000000001', NULL,
                 '00000000-0000-0000-0000-000000000002'
             );",
        )
        .expect("drop index and seed row");
        assert!(
            !has_parent_conv_index(&conn),
            "precondition: legacy database starts without the index"
        );
    }

    let sink = SqliteUsageSink::new(existing.path()).expect("sink init");
    assert_eq!(
        sink.normalize_historical_rows().expect("open read-write"),
        0,
        "opening must not rewrite rows"
    );
    let conn = Connection::open(&legacy_path).expect("open legacy db");
    assert!(
        has_parent_conv_index(&conn),
        "existing v4 database must gain the index on open"
    );
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("user_version");
    assert_eq!(
        version, 4,
        "the index must not bump the schema version older builds refuse"
    );
}

#[test]
fn repair_root_for_conversation_fills_null_roots_once_and_only_for_that_conversation() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    // Child written before its parent's summary arrived: parent edge known, root NULL.
    let mut child = sample_event("2026-11-27T10:00:00Z", "ls:c-child:1:0");
    child.response_id = Some("resp-root-child".to_string());
    child.conversation_id = Some("conv_child_1".to_string());
    child.parent_conversation_id = Some("conv_parent_1".to_string());
    child.telemetry_source = TelemetrySource::Ls;

    let mut other = sample_event("2026-11-27T10:01:00Z", "ls:c-other:1:0");
    other.response_id = Some("resp-root-other".to_string());
    other.conversation_id = Some("conv_other_1".to_string());
    other.telemetry_source = TelemetrySource::Ls;

    sink.record_batch_checked(&[child, other], None)
        .expect("seed rows");

    assert_eq!(
        sink.repair_root_for_conversation("conv_child_1", "conv_parent_1")
            .expect("repair root"),
        1
    );

    let events = sink.read_all_events().expect("read events");
    let child_row = events
        .iter()
        .find(|e| e.request_id == "ls:c-child:1:0")
        .expect("child row");
    assert_eq!(
        child_row.root_conversation_id.as_deref(),
        Some("conv_parent_1")
    );
    assert_eq!(
        child_row.parent_conversation_id.as_deref(),
        Some("conv_parent_1"),
        "the parent edge is a fact and is never rewritten"
    );
    let other_row = events
        .iter()
        .find(|e| e.request_id == "ls:c-other:1:0")
        .expect("other row");
    assert_eq!(
        other_row.root_conversation_id, None,
        "a repair is scoped to one conversation"
    );

    // The `IS NOT` guard: an already-correct root is never rewritten on a later reconcile.
    assert_eq!(
        sink.repair_root_for_conversation("conv_child_1", "conv_parent_1")
            .expect("idempotent repair"),
        0
    );

    // `root == conversation` is the root of a parentless conversation and is written, not
    // rejected: it is exactly what the read model derives for that conversation.
    let mut parentless = sample_event("2026-11-27T10:02:00Z", "ls:c-root:1:0");
    parentless.response_id = Some("resp-root-self".to_string());
    parentless.conversation_id = Some("conv_self_root".to_string());
    parentless.telemetry_source = TelemetrySource::Ls;
    sink.record(parentless);
    assert_eq!(
        sink.repair_root_for_conversation("conv_self_root", "conv_self_root")
            .expect("self root is a valid root"),
        1
    );
    assert_eq!(
        sink.repair_root_for_conversation("conv_self_root", "conv_self_root")
            .expect("idempotent self root"),
        0
    );

    let events = sink.read_all_events().expect("read events");
    assert_eq!(
        events
            .iter()
            .find(|e| e.request_id == "ls:c-child:1:0")
            .and_then(|e| e.root_conversation_id.clone()),
        Some("conv_parent_1".to_string())
    );
    assert_eq!(
        events
            .iter()
            .find(|e| e.request_id == "ls:c-root:1:0")
            .and_then(|e| e.root_conversation_id.clone()),
        Some("conv_self_root".to_string())
    );
}

#[test]
fn historical_db_normalization_migrates_ocgo_only_db_to_opencode_go() {
    let tmp = TempDir::new().expect("temp dir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, response_id, model_display_name, telemetry_source
            ) VALUES
            ('2026-12-08T10:00:00Z', 'ls:ocgo:1:0', 'gemini', 'ocgo-deepseek-v4.1-flash', 1000, 100, 200, 50, 120, 'proxy', 'r-ocgo-1', 'DeepSeek V4.1 Flash', 'ls'),
            ('2026-12-08T10:01:00Z', 'ls:ocgo:2:0', 'gemini', 'ocgo-glm-5.4', 500, 50, 0, 0, 90, 'proxy', 'r-ocgo-2', 'GLM-5.4', 'reconciled')",
            [],
        )
        .expect("seed ocgo-only rows");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    let updated = sink.normalize_historical_rows().expect("normalize");
    assert_eq!(updated, 2, "fast-path must detect ocgo-* rows under gemini");

    let events = sink.read_all_events().expect("read events");
    assert_eq!(events.len(), 2);
    for event in &events {
        assert_eq!(event.provider, "opencode-go", "event={event:?}");
    }

    assert_eq!(
        sink.normalize_historical_rows().expect("idempotent"),
        0,
        "second normalization pass must be a no-op"
    );
}

#[test]
fn opencode_go_mixed_legacy_and_bare_rows_fold_on_read_without_disk_mutation() {
    use chrono::{DateTime, Utc};

    let tmp = TempDir::new().expect("tempdir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    let root_cid = "00000000-0000-0000-0000-000000000101";
    let child_cid = "00000000-0000-0000-0000-000000000102";

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, response_id, conversation_id, parent_conversation_id,
                model_display_name, telemetry_source, project
            ) VALUES
            ('2026-12-08T10:00:00Z', 'req-legacy-glm', 'opencode-go', 'ocgo-glm-5.4', 1000, 100, 200, 10, 100, 'proxy', 'r-ocgo-mix-1', ?1, NULL, 'GLM-5.4', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:01:00Z', 'req-new-glm', 'opencode-go', 'glm-5.4', 2000, 300, 400, 20, 300, 'proxy', 'r-ocgo-mix-2', ?2, ?1, 'GLM-5.4', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:02:00Z', 'req-qwen-max', 'opencode-go', 'qwen4-max', 500, 50, 0, 5, 150, 'proxy', 'r-ocgo-mix-3', ?1, NULL, 'Qwen4 Max', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:03:00Z', 'req-ls-ds', 'gemini', 'ocgo-deepseek-v4.1-flash', 300, 40, 0, 0, 80, 'proxy', 'r-ocgo-mix-4', ?1, NULL, 'DeepSeek V4.1 Flash', 'ls', '/workspace/demo')",
            params![root_cid, child_cid],
        )
        .expect("seed mixed opencode-go events");

        conn.execute(
            "INSERT INTO observed_models (provider, model, compaction_limit_tokens, updated_at_utc) VALUES
            ('opencode-go', 'ocgo-glm-5.4', 100000, '2026-12-08T10:00:00Z'),
            ('opencode-go', 'glm-5.4', NULL, '2026-12-08T10:05:00Z'),
            ('opencode-go', 'qwen4-max', 120000, '2026-12-08T10:02:00Z')",
            [],
        )
        .expect("seed observed models");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");

    // 1. Historical normalizer only re-attributes the `gemini` `ocgo-*` row; `opencode-go` rows
    //    (`ocgo-glm-5.4`, `qwen4-max`) stay completely untouched on disk (zero migration).
    let updated = sink.normalize_historical_rows().expect("normalize");
    assert_eq!(updated, 1);

    {
        let conn = Connection::open(&db_path).expect("reopen raw db");
        let mut stmt = conn
            .prepare("SELECT request_id, provider, model FROM usage_events ORDER BY request_id ASC")
            .expect("prepare raw select");
        let disk_rows: Vec<(String, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("query raw")
            .map(|r| r.expect("row"))
            .collect();
        assert_eq!(
            disk_rows,
            vec![
                (
                    "req-legacy-glm".to_string(),
                    "opencode-go".to_string(),
                    "ocgo-glm-5.4".to_string(),
                ),
                (
                    "req-ls-ds".to_string(),
                    "opencode-go".to_string(),
                    "ocgo-deepseek-v4.1-flash".to_string(),
                ),
                (
                    "req-new-glm".to_string(),
                    "opencode-go".to_string(),
                    "glm-5.4".to_string(),
                ),
                (
                    "req-qwen-max".to_string(),
                    "opencode-go".to_string(),
                    "qwen4-max".to_string(),
                ),
            ]
        );
    }

    // 2. `read_all_events` normalizes `ocgo-` on read and preserves `qwen4-max`.
    let events = sink.read_all_events().expect("read_all_events");
    let read_models: Vec<(&str, &str)> = events
        .iter()
        .map(|e| (e.request_id.as_str(), e.model.as_str()))
        .collect();
    assert_eq!(
        read_models,
        vec![
            ("req-legacy-glm", "glm-5.4"),
            ("req-new-glm", "glm-5.4"),
            ("req-qwen-max", "qwen4-max"),
            ("req-ls-ds", "deepseek-v4.1-flash"),
        ]
    );

    // 3. `load_all_observed_models` deduplicates `(opencode-go, glm-5.4)` keeping freshest
    //    `updated_at_utc` and merging non-null `compaction_limit_tokens`, while preserving `qwen4-max`.
    let observed = sink
        .load_all_observed_models()
        .expect("load_all_observed_models");
    assert_eq!(
        observed,
        vec![
            ObservedModel {
                provider: "opencode-go".to_string(),
                model: "glm-5.4".to_string(),
                compaction_limit_tokens: Some(100_000),
                updated_at_utc: "2026-12-08T10:05:00Z".to_string(),
            },
            ObservedModel {
                provider: "opencode-go".to_string(),
                model: "qwen4-max".to_string(),
                compaction_limit_tokens: Some(120_000),
                updated_at_utc: "2026-12-08T10:02:00Z".to_string(),
            },
        ]
    );

    // 4. `query_usage_summary_at` folds legacy + new `glm-5.4` rows across `by_model`,
    //    `by_provider`, `by_project`, and `by_project_models`, and preserves `qwen4-max`.
    let now = DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let summary =
        crate::usage::query_usage_summary_at(&db_dir, UsageRange::Days7, now).expect("summary");
    assert_eq!(summary.by_model.len(), 3);
    assert_eq!(summary.by_model[0].key, "glm-5.4");
    assert_eq!(summary.by_model[0].requests, 2);
    assert_eq!(summary.by_model[0].input_tokens, 3000);
    // Historical pre-fix `opencode-go` `glm-5.4` rows included reasoning tokens in `output_tokens`
    // (`100` with `reasoning=10`, `300` with `reasoning=20`). On RW open (`normalize_historical_rows`),
    // `fix_openai_reasoning_double_count_v1` subtracts reasoning so output excludes reasoning:
    // `(100 - 10) + (300 - 20) = 370`.
    assert_eq!(summary.by_model[0].output_tokens, 370);
    assert_eq!(summary.by_model[0].cached_tokens, 600);
    assert_eq!(summary.by_model[0].reasoning_tokens, 30);
    assert_eq!(summary.by_model[0].avg_latency_ms, 200); // (100 + 300) / 2
    assert_eq!(summary.by_model[1].key, "qwen4-max");
    assert_eq!(summary.by_model[2].key, "deepseek-v4.1-flash");

    assert_eq!(summary.by_provider.len(), 1);
    assert_eq!(summary.by_provider[0].provider, "opencode-go");
    assert_eq!(summary.by_provider[0].model_count, Some(3));
    assert_eq!(summary.by_project.len(), 1);
    assert_eq!(summary.by_project[0].model_count, Some(3));
    assert_eq!(summary.by_project_models.len(), 3);
    assert_eq!(summary.by_project_models[0].model, "glm-5.4");
    assert_eq!(summary.by_project_models[0].input_tokens, 3000);
    assert_eq!(summary.by_project_models[1].model, "qwen4-max");

    // 5. `query_session_usage_at` folds legacy root + new subagent `glm-5.4` rows seamlessly.
    let session =
        crate::usage::query_session_usage_at(&db_dir, root_cid, now).expect("session usage");
    assert_eq!(session.by_model.len(), 3);
    let glm_session = session
        .by_model
        .iter()
        .find(|r| r.model == "glm-5.4")
        .expect("glm-5.4 session row");
    assert_eq!(glm_session.requests, 2);
    assert_eq!(glm_session.input_tokens, 3000);
    assert_eq!(glm_session.total_latency_ms, 400);
    let sub = glm_session.subagent.as_ref().expect("subagent stats");
    assert_eq!(sub.requests, 1);
    assert_eq!(sub.input_tokens, 2000);
    assert!(session.by_model.iter().any(|r| r.model == "qwen4-max"));
}

#[test]
fn opencode_go_effort_suffixed_legacy_rows_fold_into_provider_and_project_model_counts_and_observed_models_reverse_order()
 {
    use chrono::{DateTime, Utc};

    let tmp = TempDir::new().expect("tempdir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    let root_cid = "00000000-0000-0000-0000-000000000201";
    let child_cid = "00000000-0000-0000-0000-000000000202";

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, cache_write_tokens, reasoning_tokens,
                latency_ms, source, response_id, conversation_id, parent_conversation_id,
                model_display_name, telemetry_source, project
            ) VALUES
            ('2026-12-08T10:00:00Z', 'req-ocgo-base', 'opencode-go', 'ocgo-glm-5.4', 1000, 100, 200, 110, 10, 100, 'proxy', 'r-eff-1', ?1, NULL, 'GLM-5.4', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:01:00Z', 'req-ocgo-high', 'opencode-go', 'ocgo-glm-5.4-high', 1500, 150, 300, 220, 15, 200, 'proxy', 'r-eff-2', ?2, ?1, 'GLM-5.4', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:02:00Z', 'req-bare-glm', 'opencode-go', 'glm-5.4', 2000, 300, 400, 330, 20, 300, 'proxy', 'r-eff-3', ?1, NULL, 'GLM-5.4', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:03:00Z', 'req-bare-qwen', 'opencode-go', 'qwen4-max', 500, 50, 0, 50, 5, 150, 'proxy', 'r-eff-4', ?1, NULL, 'Qwen4 Max', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:04:00Z', 'req-wrapped-glm', 'opencode-go', 'companion/ocgo-glm-5.4-low', 400, 40, 0, 0, 0, 120, 'proxy', 'r-eff-5', ?1, NULL, 'GLM-5.4', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:05:00Z', 'req-canon-glm', 'opencode-go', 'gemini-api://ocgo--glm-5.4~emax', 600, 60, 0, 40, 0, 280, 'proxy', 'r-eff-6', ?1, NULL, 'GLM-5.4', 'proxy', '/workspace/demo'),
            ('2026-12-05T10:00:00Z', 'req-ollama-glm', 'ollama', 'glm-5.3', 700, 70, 0, 0, 0, 100, 'proxy', 'r-eff-7', NULL, NULL, 'GLM-5.3', 'proxy', '/workspace/demo'),
            ('2026-12-05T10:05:00Z', 'req-ocgo-old', 'opencode-go', 'ocgo--glm-5.3~ehigh', 800, 80, 0, 25, 0, 140, 'proxy', 'r-eff-8', NULL, NULL, 'GLM-5.3', 'proxy', '/workspace/demo')",
            params![root_cid, child_cid],
        )
        .expect("seed effort-suffixed opencode-go rows");

        // Reverse freshness/NULL order: bare `glm-5.4` is older with non-null limit, while
        // `ocgo-glm-5.4` is newer with NULL limit, plus `ocgo-glm-5.4-high` older with another limit.
        conn.execute(
            "INSERT INTO observed_models (provider, model, compaction_limit_tokens, updated_at_utc) VALUES
            ('opencode-go', 'glm-5.4', 100000, '2026-12-08T10:00:00Z'),
            ('opencode-go', 'ocgo-glm-5.4', NULL, '2026-12-08T10:05:00Z'),
            ('opencode-go', 'ocgo-glm-5.4-high', 90000, '2026-12-08T09:55:00Z')",
            [],
        )
        .expect("seed observed models");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    assert_eq!(sink.normalize_historical_rows().expect("normalize"), 0);

    let events = sink.read_all_events().expect("read_all_events");
    assert_eq!(
        events
            .iter()
            .map(|e| (e.request_id.as_str(), e.model.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("req-ocgo-base", "glm-5.4"),
            ("req-ocgo-high", "glm-5.4"),
            ("req-bare-glm", "glm-5.4"),
            ("req-bare-qwen", "qwen4-max"),
            ("req-wrapped-glm", "glm-5.4"),
            ("req-canon-glm", "glm-5.4"),
            ("req-ollama-glm", "glm-5.3"),
            ("req-ocgo-old", "glm-5.3"),
        ]
    );

    let observed = sink
        .load_all_observed_models()
        .expect("load_all_observed_models");
    assert_eq!(
        observed,
        vec![ObservedModel {
            provider: "opencode-go".to_string(),
            model: "glm-5.4".to_string(),
            compaction_limit_tokens: Some(100_000),
            updated_at_utc: "2026-12-08T10:05:00Z".to_string(),
        }]
    );

    let now = DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let summary_today =
        crate::usage::query_usage_summary_at(&db_dir, UsageRange::Today, now).expect("1d");
    assert_eq!(summary_today.by_model.len(), 2);
    assert_eq!(summary_today.totals.cache_write_tokens, 750);
    assert_eq!(summary_today.by_model[0].key, "glm-5.4");
    assert_eq!(summary_today.by_model[0].requests, 5);
    assert_eq!(summary_today.by_model[0].input_tokens, 5500);
    assert_eq!(summary_today.by_model[0].cache_write_tokens, 700);
    assert_eq!(summary_today.by_model[0].avg_latency_ms, 200);
    assert_eq!(summary_today.by_model[1].key, "qwen4-max");
    assert_eq!(summary_today.by_model[1].cache_write_tokens, 50);
    assert_eq!(summary_today.by_project_models.len(), 2);
    assert_eq!(summary_today.by_project_models[0].cache_write_tokens, 700);
    assert_eq!(summary_today.by_provider.len(), 1);
    assert_eq!(summary_today.by_provider[0].cache_write_tokens, 750);
    assert_eq!(summary_today.by_provider[0].model_count, Some(2));
    assert_eq!(summary_today.by_project[0].cache_write_tokens, 750);
    assert_eq!(summary_today.by_project[0].model_count, Some(2));

    let summary_7d =
        crate::usage::query_usage_summary_at(&db_dir, UsageRange::Days7, now).expect("7d");
    assert_eq!(summary_7d.totals.cache_write_tokens, 775);
    assert_eq!(summary_7d.by_model.len(), 4);
    assert_eq!(summary_7d.by_provider.len(), 2);
    let ocgo_7d = summary_7d
        .by_provider
        .iter()
        .find(|p| p.provider == "opencode-go")
        .expect("opencode-go provider row");
    assert_eq!(ocgo_7d.cache_write_tokens, 775);
    assert_eq!(ocgo_7d.model_count, Some(3)); // glm-5.4, qwen4-max, glm-5.3
    let ollama_7d = summary_7d
        .by_provider
        .iter()
        .find(|p| p.provider == "ollama")
        .expect("ollama provider row");
    assert_eq!(ollama_7d.cache_write_tokens, 0);
    assert_eq!(ollama_7d.model_count, Some(1)); // glm-5.3
    // Project deduplicates distinct normalized model names across providers: {glm-5.4, qwen4-max, glm-5.3} = 3
    assert_eq!(summary_7d.by_project[0].model_count, Some(3));

    let session =
        crate::usage::query_session_usage_at(&db_dir, root_cid, now).expect("session usage");
    assert_eq!(session.totals.cache_write, 750);
    assert_eq!(session.by_model.len(), 2);
    let glm_session = session
        .by_model
        .iter()
        .find(|r| r.model == "glm-5.4")
        .expect("glm-5.4 session row");
    assert_eq!(glm_session.requests, 5);
    assert_eq!(glm_session.cache_write_tokens, 700);
    assert_eq!(glm_session.subagent.as_ref().expect("sub").requests, 1);
    assert_eq!(
        glm_session
            .subagent
            .as_ref()
            .expect("sub")
            .cache_write_tokens,
        220
    );
}

#[test]
fn fix_openai_reasoning_double_count_migrates_affected_rows_and_preserves_excluded() {
    let tmp = TempDir::new().expect("tempdir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    let insert_row = |conn: &Connection,
                      req_id: &str,
                      provider: &str,
                      model: &str,
                      output_tokens: i64,
                      reasoning_tokens: i64,
                      telemetry_source: &str| {
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, telemetry_source
            ) VALUES (
                '2026-12-08T10:00:00Z', ?1, ?2, ?3,
                1000, ?4, 0, ?5,
                100, 'proxy', ?6
            )",
            params![
                req_id,
                provider,
                model,
                output_tokens,
                reasoning_tokens,
                telemetry_source
            ],
        )
        .expect("insert seed row");
    };

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");

        // Affected: openai-codex and openrouter across all telemetry sources.
        insert_row(
            &conn,
            "codex-proxy",
            "openai-codex",
            "gpt-6.3-astra",
            100,
            40,
            "proxy",
        );
        insert_row(
            &conn,
            "codex-reconciled",
            "openai-codex",
            "gpt-6.2-sol",
            250,
            80,
            "reconciled",
        );
        insert_row(
            &conn,
            "codex-ls",
            "openai-codex",
            "gpt-6.3-astra",
            60,
            60,
            "ls",
        );
        insert_row(
            &conn,
            "or-proxy",
            "openrouter",
            "openai/gpt-6.3-astra",
            200,
            50,
            "proxy",
        );
        insert_row(
            &conn,
            "or-reconciled",
            "openrouter",
            "deepseek/deepseek-r1",
            120,
            30,
            "reconciled",
        );
        insert_row(&conn, "or-ls", "openrouter", "openai/o3", 90, 25, "ls");

        // Affected: opencode-go ChatCompletions / Responses models across all telemetry sources.
        insert_row(
            &conn,
            "ocgo-ds-proxy",
            "opencode-go",
            "deepseek-v4.1-flash",
            100,
            35,
            "proxy",
        );
        insert_row(
            &conn,
            "ocgo-glm-rec",
            "opencode-go",
            "ocgo-glm-5.4",
            300,
            120,
            "reconciled",
        );
        insert_row(
            &conn,
            "ocgo-kimi-ls",
            "opencode-go",
            "ocgo-kimi-k3.1-pro",
            180,
            70,
            "ls",
        );
        insert_row(
            &conn,
            "ocgo-luna-proxy",
            "opencode-go",
            "gpt-6-luna",
            140,
            45,
            "proxy",
        );
        insert_row(
            &conn,
            "ocgo-mm31-rec",
            "opencode-go",
            "minimax-m3.1-flash",
            95,
            20,
            "reconciled",
        );

        // Excluded: opencode-go Anthropic Messages models (bare, ocgo-, ocgo--, effort-suffixed,
        // wrapper-prefixed, and mixed-case variants).
        let excluded_messages_models = [
            "claude-haiku-5-5",
            "ocgo-claude-haiku-5-5",
            "companion/ocgo-claude-haiku-5-5",
            "ocgo-claude",
            "ocgo--claude~ehigh",
            "qwen4-max",
            "ocgo-qwen4-max",
            "ocgo--qwen4-max",
            "qwen3.8-max",
            "gemini-api://ocgo--qwen3.8-max~ehigh",
            "qwen3.8-flash",
            "qwen3.7-plus",
            "minimax-m3",
            "ocgo-minimax-m3",
            "OCGO--qwen4-max~ehigh",
            "ocgo--Qwen4-Max~eHIGH",
            "models/OCGO--claude-haiku-5-5~ehigh",
            "ocgo-qwen4-max-HIGH",
            "qwen4-max-HIGH",
            "minimax-m3-ON",
        ];
        for (idx, model) in excluded_messages_models.iter().enumerate() {
            insert_row(
                &conn,
                &format!("ocgo-msg-{idx}"),
                "opencode-go",
                model,
                150,
                50,
                "proxy",
            );
        }

        // Excluded: unaffected providers.
        insert_row(
            &conn,
            "unaff-gemini",
            "gemini",
            "gemini-4-neon",
            200,
            60,
            "proxy",
        );
        insert_row(
            &conn,
            "unaff-agy",
            "antigravity",
            "claude-sonnet-4-6",
            200,
            60,
            "ls",
        );
        insert_row(
            &conn,
            "unaff-ollama",
            "ollama",
            "deepseek-r1",
            200,
            60,
            "proxy",
        );
        insert_row(
            &conn,
            "unaff-olocal",
            "ollama-local",
            "qwen3:32b",
            200,
            60,
            "proxy",
        );

        // Edge cases: reasoning_tokens == 0, and malformed reasoning_tokens > output_tokens (no clamping/underflow).
        insert_row(
            &conn,
            "zero-reasoning",
            "openai-codex",
            "gpt-6.3-astra",
            110,
            0,
            "proxy",
        );
        insert_row(
            &conn,
            "malformed-lt",
            "openai-codex",
            "gpt-6.3-astra",
            30,
            80,
            "proxy",
        );
        insert_row(
            &conn,
            "malformed-ocgo",
            "opencode-go",
            "deepseek-v4.1-flash",
            10,
            40,
            "ls",
        );
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    // First RW operation runs the migration.
    let mut fresh_post_mig = sample_event("2026-12-08T11:00:00Z", "post-mig-codex");
    fresh_post_mig.provider = "openai-codex".to_string();
    fresh_post_mig.model = "gpt-6.3-astra".to_string();
    fresh_post_mig.output_tokens = 100;
    fresh_post_mig.reasoning_tokens = 40;
    sink.record_checked(&fresh_post_mig)
        .expect("record post-migration event");

    let events = sink.read_all_events().expect("read migrated events");
    let by_id = |id: &str| {
        events
            .iter()
            .find(|e| e.request_id == id)
            .unwrap_or_else(|| panic!("missing event {id}"))
    };

    // Affected openai-codex & openrouter subtracted once.
    assert_eq!(by_id("codex-proxy").output_tokens, 60);
    assert_eq!(by_id("codex-proxy").reasoning_tokens, 40);
    assert_eq!(by_id("codex-reconciled").output_tokens, 170);
    assert_eq!(by_id("codex-ls").output_tokens, 0);
    assert_eq!(by_id("or-proxy").output_tokens, 150);
    assert_eq!(by_id("or-reconciled").output_tokens, 90);
    assert_eq!(by_id("or-ls").output_tokens, 65);

    // Affected opencode-go ChatCompletions / Responses subtracted once.
    assert_eq!(by_id("ocgo-ds-proxy").output_tokens, 65);
    assert_eq!(by_id("ocgo-glm-rec").output_tokens, 180);
    assert_eq!(by_id("ocgo-kimi-ls").output_tokens, 110);
    assert_eq!(by_id("ocgo-luna-proxy").output_tokens, 95);
    assert_eq!(by_id("ocgo-mm31-rec").output_tokens, 75);

    // Excluded opencode-go Messages models preserved untouched.
    for idx in 0..20 {
        let ev = by_id(&format!("ocgo-msg-{idx}"));
        assert_eq!(
            ev.output_tokens, 150,
            "Messages model {} must not be modified",
            ev.model
        );
        assert_eq!(ev.reasoning_tokens, 50);
    }

    // Unaffected providers preserved untouched.
    for id in ["unaff-gemini", "unaff-agy", "unaff-ollama", "unaff-olocal"] {
        assert_eq!(by_id(id).output_tokens, 200, "{id} must stay untouched");
    }

    // Edge cases untouched.
    assert_eq!(by_id("zero-reasoning").output_tokens, 110);
    assert_eq!(by_id("malformed-lt").output_tokens, 30);
    assert_eq!(by_id("malformed-lt").reasoning_tokens, 80);
    assert_eq!(by_id("malformed-ocgo").output_tokens, 10);
    assert_eq!(by_id("malformed-ocgo").reasoning_tokens, 40);

    // Newly written event after migration was not touched by migration.
    assert_eq!(by_id("post-mig-codex").output_tokens, 100);
    assert_eq!(by_id("post-mig-codex").reasoning_tokens, 40);
}

#[test]
fn fix_openai_reasoning_double_count_reclassifies_legacy_gpt_and_is_idempotent() {
    let tmp = TempDir::new().expect("tempdir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, telemetry_source
            ) VALUES (
                '2026-12-08T10:00:00Z', 'ls:legacy-gpt', 'gemini', 'gpt-6.2-sol',
                500, 140, 0, 50, 120, 'proxy', 'ls'
            )",
            [],
        )
        .expect("insert legacy gemini/gpt-6.2-sol ls row");
    }

    // First RW open: reclassifies gemini -> openai-codex AND runs migration on it in same RW open.
    // Legacy normalizer return count only counts the 1 reclassified row, not the migration.
    let sink1 = SqliteUsageSink::new(&db_dir).expect("sink1");
    let norm_count = sink1.normalize_historical_rows().expect("normalize1");
    assert_eq!(norm_count, 1);

    let ev1 = &sink1.read_all_events().expect("read1")[0];
    assert_eq!(ev1.provider, "openai-codex");
    assert_eq!(ev1.output_tokens, 90);
    assert_eq!(ev1.reasoning_tokens, 50);

    // Re-opening RW and writing new rows is idempotent (does not subtract twice).
    let sink2 = SqliteUsageSink::new(&db_dir).expect("sink2");
    assert_eq!(sink2.normalize_historical_rows().expect("normalize2"), 0);
    let mut new_ev = sample_event("2026-12-08T12:00:00Z", "new-codex-write");
    new_ev.provider = "openai-codex".to_string();
    new_ev.model = "gpt-6.3-astra".to_string();
    new_ev.output_tokens = 90;
    new_ev.reasoning_tokens = 50;
    sink2.record_checked(&new_ev).expect("record new");

    let sink3 = SqliteUsageSink::new(&db_dir).expect("sink3");
    let all = sink3.read_all_events().expect("read3");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].output_tokens, 90);
    assert_eq!(all[1].output_tokens, 90);
}

#[test]
fn fix_openai_reasoning_double_count_fresh_db_read_only_and_v1_to_v4_upgrade() {
    use chrono::{DateTime, Utc};

    // 1. Fresh DB records migration immediately so future openai-codex inserts are never subtracted.
    let fresh_tmp = TempDir::new().expect("fresh tempdir");
    let fresh_sink = SqliteUsageSink::new(fresh_tmp.path()).expect("fresh sink");
    let mut fresh_ev = sample_event("2026-12-08T10:00:00Z", "fresh-codex");
    fresh_ev.provider = "openai-codex".to_string();
    fresh_ev.model = "gpt-6.3-astra".to_string();
    fresh_ev.output_tokens = 120;
    fresh_ev.reasoning_tokens = 45;
    fresh_sink.record_checked(&fresh_ev).expect("write fresh");

    // Re-open in a brand-new sink; output_tokens must remain 120.
    let fresh_sink2 = SqliteUsageSink::new(fresh_tmp.path()).expect("fresh sink2");
    let _ = fresh_sink2.normalize_historical_rows().expect("norm fresh");
    let read_fresh = fresh_sink2.read_all_events().expect("read fresh");
    assert_eq!(read_fresh[0].output_tokens, 120);
    {
        let conn = Connection::open(fresh_sink.db_path()).expect("open fresh db");
        let version: u32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .expect("user_version");
        assert_eq!(version, 4);
        let applied: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM usage_migrations WHERE name = 'fix_openai_reasoning_double_count_v1'",
                [],
                |r| r.get(0),
            )
            .expect("query usage_migrations");
        assert_eq!(applied, 1);
    }

    // 2. Read-only queries on pre-migration DB (no usage_migrations table) succeed without mutating disk.
    let ro_tmp = TempDir::new().expect("ro tempdir");
    let ro_db_path = ro_tmp.path().join(USAGE_DB_FILENAME);
    let cid = "00000000-0000-0000-0000-000000000901";
    {
        // Older v4 schema without usage_migrations table.
        let conn = Connection::open(&ro_db_path).expect("open ro db");
        conn.execute_batch(
            "CREATE TABLE usage_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp_utc TEXT NOT NULL,
                request_id TEXT NOT NULL UNIQUE,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cached_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL,
                latency_ms INTEGER NOT NULL,
                source TEXT NOT NULL,
                response_id TEXT,
                conversation_id TEXT,
                root_conversation_id TEXT,
                parent_conversation_id TEXT,
                cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                ttft_ms INTEGER,
                model_display_name TEXT,
                telemetry_source TEXT NOT NULL DEFAULT 'proxy',
                cascade_step_index INTEGER,
                project TEXT
            );
            INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, conversation_id, telemetry_source
            ) VALUES (
                '2026-12-08T10:00:00Z', 'ro-req-1', 'openai-codex', 'gpt-6.3-astra',
                1000, 100, 0, 40, 100, 'proxy', '00000000-0000-0000-0000-000000000901', 'proxy'
            );
            PRAGMA user_version = 4;",
        )
        .expect("seed old v4 db without usage_migrations");
    }
    let now = DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let summary = crate::usage::query_usage_summary_at(ro_tmp.path(), UsageRange::Days7, now)
        .expect("ro summary");
    assert_eq!(summary.totals.output_tokens, 100);
    let session =
        crate::usage::query_session_usage_at(ro_tmp.path(), cid, now).expect("ro session");
    assert_eq!(session.totals.output, 100);
    {
        let conn = Connection::open_with_flags(&ro_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("reopen ro");
        let has_migrations_table: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'usage_migrations'",
                [],
                |r| r.get(0),
            )
            .expect("check sqlite_master");
        assert_eq!(
            has_migrations_table, 0,
            "read-only query must not create usage_migrations"
        );
    }

    // 3. v1 -> v4 upgrade also creates usage_migrations and migrates historical pre-fix rows.
    let v1_tmp = TempDir::new().expect("v1 tempdir");
    let v1_db_path = v1_tmp.path().join(USAGE_DB_FILENAME);
    {
        let conn = Connection::open(&v1_db_path).expect("open v1");
        conn.execute_batch(
            "CREATE TABLE usage_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp_utc TEXT NOT NULL,
                request_id TEXT NOT NULL UNIQUE,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                input_tokens INTEGER NOT NULL,
                output_tokens INTEGER NOT NULL,
                cached_tokens INTEGER NOT NULL,
                reasoning_tokens INTEGER NOT NULL,
                latency_ms INTEGER NOT NULL,
                source TEXT NOT NULL
            );
            INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source
            ) VALUES (
                '2026-11-20T10:00:00Z', 'v1-or-req', 'openrouter', 'openai/o3',
                800, 150, 0, 60, 200, 'proxy'
            );
            PRAGMA user_version = 1;",
        )
        .expect("seed v1");
    }
    let v1_sink = SqliteUsageSink::new(v1_tmp.path()).expect("v1 sink");
    let mut trigger_rw = sample_event("2026-12-08T10:05:00Z", "v1-post-mig");
    trigger_rw.provider = "openrouter".to_string();
    trigger_rw.model = "openai/o3".to_string();
    trigger_rw.output_tokens = 150;
    trigger_rw.reasoning_tokens = 60;
    v1_sink.record_checked(&trigger_rw).expect("upgrade v1->v4");

    let v1_events = v1_sink.read_all_events().expect("read upgraded v1");
    assert_eq!(v1_events[0].output_tokens, 90);
    assert_eq!(v1_events[1].output_tokens, 150);
}

#[test]
fn sqlite_reconciliation_preserves_non_zero_output_and_reasoning_tokens_both_orders() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");

    let make_pair = |resp_id: &str, provider: &str, model: &str, conv: &str| {
        let mut proxy_ev = sample_event("2026-12-08T10:00:00Z", &format!("proxy:{resp_id}"));
        proxy_ev.provider = provider.to_string();
        proxy_ev.model = model.to_string();
        proxy_ev.source = "proxy".to_string();
        proxy_ev.output_tokens = 60; // already excludes reasoning (raw 100 - 40)
        proxy_ev.reasoning_tokens = 40;
        proxy_ev.response_id = Some(resp_id.to_string());
        proxy_ev.telemetry_source = TelemetrySource::Proxy;

        let mut ls_ev = sample_event("2026-12-08T10:00:01Z", &format!("ls:{conv}:1:0"));
        ls_ev.provider = provider.to_string();
        ls_ev.model = model.to_string();
        ls_ev.source = "proxy".to_string();
        ls_ev.output_tokens = 60;
        ls_ev.reasoning_tokens = 40;
        ls_ev.response_id = Some(resp_id.to_string());
        ls_ev.conversation_id = Some(conv.to_string());
        ls_ev.telemetry_source = TelemetrySource::Ls;
        (proxy_ev, ls_ev)
    };

    // Order 1: Proxy first -> LS second.
    let (p1, ls1) = make_pair(
        "resp-codex-1",
        "openai-codex",
        "gpt-6.3-astra",
        "conv_rec_1",
    );
    sink.record_checked(&p1).expect("p1");
    sink.record_checked(&ls1).expect("ls1");

    // Order 2: LS first -> Proxy second.
    let (p2, ls2) = make_pair(
        "resp-or-2",
        "openrouter",
        "openai/gpt-6.3-astra",
        "conv_rec_2",
    );
    sink.record_checked(&ls2).expect("ls2");
    sink.record_checked(&p2).expect("p2");

    let all = sink.read_all_events().expect("read reconciled");
    assert_eq!(all.len(), 2);
    for row in &all {
        assert_eq!(row.telemetry_source, TelemetrySource::Reconciled);
        assert_eq!(row.output_tokens, 60);
        assert_eq!(row.reasoning_tokens, 40);
    }
}

#[test]
fn custom_openai_usage_rows_are_exempt_from_normalizer_and_decode_slugs_in_queries() {
    use chrono::{DateTime, Utc};

    let tmp = TempDir::new().expect("tempdir");
    let db_dir = tmp.path().join("usage");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let db_path = db_dir.join(USAGE_DB_FILENAME);

    let root_cid = "00000000-0000-0000-0000-000000000301";
    let child_cid = "00000000-0000-0000-0000-000000000302";

    {
        let conn = Connection::open(&db_path).expect("open raw db");
        conn.execute_batch(SCHEMA_V4_DDL).expect("schema v4");
        conn.execute(
            "INSERT INTO usage_events (
                timestamp_utc, request_id, provider, model,
                input_tokens, output_tokens, cached_tokens, reasoning_tokens,
                latency_ms, source, response_id, conversation_id, parent_conversation_id,
                model_display_name, telemetry_source, project
            ) VALUES
            ('2026-12-08T10:00:00Z', 'req-custom-raw', 'custom:gw', 'qwen4-max', 1000, 100, 200, 10, 100, 'proxy', 'r-cust-1', ?1, NULL, 'Qwen4 Max', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:01:00Z', 'req-custom-slug', 'custom:gw', 'custom--gw--qwen4-max~ehigh', 2000, 300, 400, 20, 300, 'proxy', 'r-cust-2', ?2, ?1, 'Qwen4 Max', 'ls', '/workspace/demo'),
            ('2026-12-08T10:01:30Z', 'req-custom-r1-slug', 'custom:gw', 'custom--gw--deepseek-r1~c70b~ehigh', 400, 40, 0, 10, 120, 'proxy', 'r-cust-r1', ?1, NULL, 'DeepSeek R1 70B', 'ls', '/workspace/demo'),
            ('2026-12-08T10:02:00Z', 'req-custom-ds', 'custom:deepseek', 'deepseek-reasoner-high', 500, 50, 0, 5, 150, 'proxy', 'r-cust-3', ?1, NULL, 'DeepSeek R1', 'proxy', '/workspace/demo'),
            ('2026-12-08T10:03:00Z', 'req-custom-gemini-suffix', 'custom:gw', 'gemini-4-neon-high', 250, 25, 0, 0, 90, 'proxy', 'r-cust-4', ?1, NULL, 'Custom Neon', 'proxy', '/workspace/demo')",
            params![root_cid, child_cid],
        )
        .expect("seed custom endpoint rows");

        conn.execute(
            "INSERT INTO observed_models (provider, model, compaction_limit_tokens, updated_at_utc) VALUES
            ('custom:gw', 'gemini-4-neon-high', 128000, '2026-12-08T10:03:00Z'),
            ('custom:gw', 'custom--gw--deepseek-r1~c70b~ehigh', 128000, '2026-12-08T10:01:30Z')",
            [],
        )
        .expect("seed custom observed_models");
    }

    let sink = SqliteUsageSink::new(&db_dir).expect("sink init");
    assert_eq!(
        sink.normalize_historical_rows().expect("normalize"),
        0,
        "custom:* rows must never be mutated by Antigravity historical normalization"
    );

    // Verify raw SQLite disk rows under custom:* were left untouched
    {
        let conn = Connection::open(&db_path).expect("reopen raw db");
        let mut stmt = conn
            .prepare("SELECT request_id, model FROM usage_events WHERE provider LIKE 'custom:%' ORDER BY request_id ASC")
            .expect("prepare");
        let raw_rows: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect();
        assert_eq!(
            raw_rows,
            vec![
                (
                    "req-custom-ds".to_string(),
                    "deepseek-reasoner-high".to_string()
                ),
                (
                    "req-custom-gemini-suffix".to_string(),
                    "gemini-4-neon-high".to_string()
                ),
                (
                    "req-custom-r1-slug".to_string(),
                    "custom--gw--deepseek-r1~c70b~ehigh".to_string()
                ),
                ("req-custom-raw".to_string(), "qwen4-max".to_string()),
                (
                    "req-custom-slug".to_string(),
                    "custom--gw--qwen4-max~ehigh".to_string()
                ),
            ]
        );
    }

    let events = sink.read_all_events().expect("read events");
    assert_eq!(events[0].model, "qwen4-max");
    assert_eq!(events[1].model, "qwen4-max");
    assert_eq!(events[2].model, "deepseek-r1:70b");
    assert_eq!(events[3].model, "deepseek-reasoner-high");
    assert_eq!(events[4].model, "gemini-4-neon-high");

    let observed = sink.load_all_observed_models().expect("observed models");
    assert_eq!(
        observed
            .iter()
            .map(|m| (m.provider.as_str(), m.model.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("custom:gw", "deepseek-r1:70b"),
            ("custom:gw", "gemini-4-neon-high"),
        ]
    );

    let now = DateTime::parse_from_rfc3339("2026-12-08T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let summary =
        crate::usage::query_usage_summary_at(&db_dir, UsageRange::Days7, now).expect("summary");
    assert_eq!(summary.by_model.len(), 4);
    assert_eq!(summary.by_model[0].key, "qwen4-max");
    assert_eq!(summary.by_model[0].requests, 2);
    assert_eq!(summary.by_model[0].input_tokens, 3000);
    assert_eq!(summary.by_model[1].key, "deepseek-reasoner-high");
    assert_eq!(summary.by_model[2].key, "deepseek-r1:70b");
    assert_eq!(summary.by_model[3].key, "gemini-4-neon-high");
    assert_eq!(summary.by_provider.len(), 2);

    let session =
        crate::usage::query_session_usage_at(&db_dir, root_cid, now).expect("session usage");
    assert_eq!(session.by_model.len(), 4);
    let qwen = session
        .by_model
        .iter()
        .find(|r| r.model == "qwen4-max")
        .expect("qwen4-max row");
    assert_eq!(qwen.requests, 2);
    assert_eq!(qwen.subagent.as_ref().expect("subagent").requests, 1);
    assert!(
        session
            .by_model
            .iter()
            .any(|r| r.model == "deepseek-r1:70b")
    );
    assert!(
        session
            .by_model
            .iter()
            .any(|r| r.model == "gemini-4-neon-high")
    );
}
