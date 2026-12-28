use std::fs;

use tempfile::TempDir;

use super::*;

fn window(used_percent: f64, observed_at_ms: u64) -> CodexRateLimitWindow {
    CodexRateLimitWindow {
        used_percent,
        observed_at_ms,
        resets_at: Some(2_000_000_000),
    }
}

fn record(
    writer: &CodexQuotaWriter,
    binding: CodexSignInBinding,
    dispatch_seq: u64,
    five_hour: Option<CodexRateLimitWindow>,
    weekly: Option<CodexRateLimitWindow>,
) {
    writer
        .record(&CodexRateLimitObservation {
            binding,
            dispatch_seq,
            limits: CodexRateLimitsSnapshot { five_hour, weekly },
        })
        .unwrap();
}

#[test]
fn quota_cache_reads_are_lazy_and_usage_db_is_untouched() {
    let temp = TempDir::new().unwrap();
    let usage_dir = temp.path().join("usage");
    let store = CodexQuotaStore::new(&usage_dir).unwrap();
    let binding = CodexSignInBinding::new_random();
    assert_eq!(store.read(binding).unwrap(), None);
    assert!(!usage_dir.exists());

    fs::create_dir(&usage_dir).unwrap();
    let usage_db = usage_dir.join(crate::usage::USAGE_DB_FILENAME);
    fs::write(&usage_db, b"unrelated usage database").unwrap();
    assert_eq!(store.read(binding).unwrap(), None);
    assert_eq!(fs::read_dir(&usage_dir).unwrap().count(), 1);

    let writer = store.start_writer().unwrap();
    record(&writer, binding, 1, Some(window(10.0, 1)), None);
    assert_eq!(fs::read(usage_db).unwrap(), b"unrelated usage database");
}

#[test]
fn quota_cache_orders_each_window_by_dispatch_and_writer_generation() {
    let temp = TempDir::new().unwrap();
    let store = CodexQuotaStore::new(temp.path()).unwrap();
    let account_a = CodexSignInBinding::new_random();
    let account_b = CodexSignInBinding::new_random();
    let reopened = CodexQuotaStore::new(temp.path()).unwrap();
    let older_writer = store.start_writer().unwrap();
    let newest_weekly = window(63.0, 1_200);
    record(&older_writer, account_a, 10, None, Some(newest_weekly));
    record(
        &older_writer,
        account_a,
        9,
        Some(window(47.0, 1_400)),
        Some(window(92.0, 1_400)),
    );
    assert_eq!(
        reopened.read(account_a).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(window(47.0, 1_400)),
            weekly: Some(newest_weekly),
        })
    );
    assert_eq!(reopened.read(account_b).unwrap(), None);

    let new_writer = reopened.start_writer().unwrap();
    let newest_five_hour = window(3.0, 1_000);
    record(&new_writer, account_a, 1, Some(newest_five_hour), None);
    record(
        &older_writer,
        account_a,
        99,
        Some(window(47.0, 1_500)),
        None,
    );
    record(&new_writer, account_a, 1, Some(window(62.0, 1_600)), None);
    let account_b_weekly = window(17.0, 1_700);
    record(&older_writer, account_b, 100, None, Some(account_b_weekly));
    drop(older_writer);
    drop(new_writer);
    let reopened = CodexQuotaStore::new(temp.path()).unwrap();
    assert_eq!(
        reopened.read(account_a).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(newest_five_hour),
            weekly: Some(newest_weekly),
        })
    );
    assert_eq!(
        reopened.read(account_b).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: None,
            weekly: Some(account_b_weekly),
        })
    );
    assert_eq!(
        reopened.read(CodexSignInBinding::new_random()).unwrap(),
        None
    );
}

#[test]
fn quota_cache_evicts_old_bindings_without_allowing_stale_reinsertion() {
    let temp = TempDir::new().unwrap();
    let store = CodexQuotaStore::new(temp.path()).unwrap();
    let retired = CodexSignInBinding::new_random();
    let older_writer = store.start_writer().unwrap();
    record(&older_writer, retired, 1, None, Some(window(10.0, 1)));
    let new_writer = store.start_writer().unwrap();
    let retained: Vec<_> = (1..=32)
        .map(|seq| {
            let binding = CodexSignInBinding::new_random();
            record(&new_writer, binding, seq, None, Some(window(19.0, seq)));
            binding
        })
        .collect();
    assert_eq!(store.read(retired).unwrap(), None);
    record(&older_writer, retired, 99, None, Some(window(30.0, 2)));
    assert_eq!(store.read(retired).unwrap(), None);
    assert!(
        retained
            .iter()
            .all(|&binding| store.read(binding).unwrap().is_some())
    );
}

#[cfg(unix)]
#[test]
fn quota_cache_rejects_symlinked_journal_and_keeps_private_mode() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let temp = TempDir::new().unwrap();
    let store = CodexQuotaStore::new(temp.path()).unwrap();
    let binding = CodexSignInBinding::new_random();
    let writer = store.start_writer().unwrap();
    let db = temp.path().join("codex-quota.db");
    assert_eq!(
        fs::metadata(&db).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let sentinel = temp.path().join("sentinel");
    fs::write(&sentinel, b"keep").unwrap();
    symlink(&sentinel, temp.path().join("codex-quota.db-journal")).unwrap();
    let observation = CodexRateLimitObservation {
        binding,
        dispatch_seq: 1,
        limits: CodexRateLimitsSnapshot {
            five_hour: Some(window(10.0, 1)),
            weekly: None,
        },
    };
    assert!(store.read(binding).is_err());
    assert!(writer.record(&observation).is_err());
    assert_eq!(fs::read(sentinel).unwrap(), b"keep");
}

#[cfg(unix)]
#[test]
fn quota_writer_refuses_replaced_database() {
    use crate::{CoreError, FsError};

    let temp = TempDir::new().unwrap();
    let store = CodexQuotaStore::new(temp.path()).unwrap();
    let writer = store.start_writer().unwrap();
    let db = temp.path().join("codex-quota.db");
    fs::rename(&db, temp.path().join("retired.db")).unwrap();
    fs::write(&db, b"replacement").unwrap();

    let observation = CodexRateLimitObservation {
        binding: CodexSignInBinding::new_random(),
        dispatch_seq: 1,
        limits: CodexRateLimitsSnapshot {
            five_hour: Some(window(10.0, 1)),
            weekly: None,
        },
    };
    let error = writer.record(&observation).unwrap_err();
    assert!(matches!(error, CoreError::Fs(FsError::ConcurrentModification { path }) if path == db));
    assert_eq!(fs::read(db).unwrap(), b"replacement");
}

#[test]
fn record_probe_updates_active_window_without_fencing_proxy_writer() {
    let temp = TempDir::new().unwrap();
    let usage_dir = temp.path().join("usage");
    let store = CodexQuotaStore::new(&usage_dir).unwrap();
    let binding = CodexSignInBinding::new_random();

    // Empty probe must not create usage_dir or database.
    store
        .record_probe(binding, &CodexRateLimitsSnapshot::default())
        .unwrap();
    assert!(!usage_dir.exists());

    // Probe before any proxy writer exists persists limits immediately.
    let initial_probe = CodexRateLimitsSnapshot {
        five_hour: Some(window(12.0, 1_000)),
        weekly: Some(window(24.0, 1_000)),
    };
    store.record_probe(binding, &initial_probe).unwrap();
    assert_eq!(store.read(binding).unwrap(), Some(initial_probe));

    // Proxy writer starts (generation 1) and supersedes initial probe.
    let proxy_writer = store.start_writer().unwrap();
    record(
        &proxy_writer,
        binding,
        10,
        Some(window(30.0, 2_000)),
        Some(window(40.0, 2_000)),
    );
    assert_eq!(
        store.read(binding).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(window(30.0, 2_000)),
            weekly: Some(window(40.0, 2_000)),
        })
    );

    // Newer probe updates the row even though proxy has dispatch_seq=10.
    let newer_probe = CodexRateLimitsSnapshot {
        five_hour: Some(window(55.0, 3_000)),
        weekly: None,
    };
    store.record_probe(binding, &newer_probe).unwrap();
    assert_eq!(
        store.read(binding).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(window(55.0, 3_000)),
            weekly: Some(window(40.0, 2_000)),
        })
    );

    // Stale probe with older observed_at_ms must not clobber newer data.
    let stale_probe = CodexRateLimitsSnapshot {
        five_hour: Some(window(5.0, 2_500)),
        weekly: None,
    };
    store.record_probe(binding, &stale_probe).unwrap();
    assert_eq!(
        store.read(binding).unwrap().unwrap().five_hour,
        Some(window(55.0, 3_000))
    );

    // Running proxy writer MUST NOT be fenced out: dispatch_seq=11 still supersedes.
    record(&proxy_writer, binding, 11, Some(window(60.0, 3_500)), None);
    assert_eq!(
        store.read(binding).unwrap().unwrap().five_hour,
        Some(window(60.0, 3_500))
    );

    // After a new proxy generation starts, a probe advances the row to the new generation
    // so the retired proxy writer cannot overwrite it, while the new proxy writer still can.
    let new_proxy_writer = store.start_writer().unwrap();
    let post_restart_probe = CodexRateLimitsSnapshot {
        five_hour: Some(window(70.0, 4_000)),
        weekly: None,
    };
    store.record_probe(binding, &post_restart_probe).unwrap();
    record(&proxy_writer, binding, 99, Some(window(1.0, 5_000)), None);
    assert_eq!(
        store.read(binding).unwrap().unwrap().five_hour,
        Some(window(70.0, 4_000))
    );
    record(
        &new_proxy_writer,
        binding,
        1,
        Some(window(75.0, 4_500)),
        None,
    );
    assert_eq!(
        store.read(binding).unwrap().unwrap().five_hour,
        Some(window(75.0, 4_500))
    );
}

#[test]
fn busy_timeout_survives_lock_contention_over_150ms() {
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = TempDir::new().unwrap();
    let store = CodexQuotaStore::new(temp.path()).unwrap();
    let binding = CodexSignInBinding::new_random();
    let initial = CodexRateLimitsSnapshot {
        five_hour: Some(window(20.0, 1_000)),
        weekly: None,
    };
    store.record_probe(binding, &initial).unwrap();

    let db_path = temp.path().join("codex-quota.db");
    let (locked_tx, locked_rx) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        locked_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(220));
        conn.execute_batch("COMMIT;").unwrap();
    });

    locked_rx.recv().unwrap();
    assert_eq!(store.read(binding).unwrap(), Some(initial));
    holder.join().unwrap();
}

#[test]
fn weekly_only_record_and_probe_clear_stale_five_hour_window() {
    let temp = TempDir::new().unwrap();
    let store = CodexQuotaStore::new(temp.path()).unwrap();
    let writer = store.start_writer().unwrap();
    let binding = CodexSignInBinding::new_random();

    // Seed both 5h and weekly (Plus plan).
    record(
        &writer,
        binding,
        1,
        Some(window(20.0, 1_000)),
        Some(window(5.0, 1_000)),
    );
    assert_eq!(
        store.read(binding).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(window(20.0, 1_000)),
            weekly: Some(window(5.0, 1_000)),
        })
    );

    // Newer weekly-only observation via record() clears stale 5h row.
    let weekly_only = window(8.0, 2_000);
    record(&writer, binding, 2, None, Some(weekly_only));
    assert_eq!(
        store.read(binding).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: None,
            weekly: Some(weekly_only),
        })
    );

    // Re-seed both, then confirm newer weekly-only record_probe() clears stale 5h row.
    record(
        &writer,
        binding,
        3,
        Some(window(30.0, 3_000)),
        Some(window(10.0, 3_000)),
    );
    let probe_weekly = window(12.0, 4_000);
    store
        .record_probe(
            binding,
            &CodexRateLimitsSnapshot {
                five_hour: None,
                weekly: Some(probe_weekly),
            },
        )
        .unwrap();
    assert_eq!(
        store.read(binding).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: None,
            weekly: Some(probe_weekly),
        })
    );
}

#[test]
fn read_omits_preexisting_stale_five_hour_row_behind_newer_weekly_row() {
    let temp = TempDir::new().unwrap();
    let store = CodexQuotaStore::new(temp.path()).unwrap();
    let writer = store.start_writer().unwrap();
    let binding = CodexSignInBinding::new_random();

    // Create schema via record(), then simulate a pre-existing DB containing a stale 5h row
    // from an earlier (generation, dispatch_seq) and earlier observed_at_ms than weekly.
    record(
        &writer,
        binding,
        1,
        Some(window(44.0, 1_000)),
        Some(window(2.0, 2_000)),
    );
    let db_path = temp.path().join("codex-quota.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE quota_windows SET generation = 10, dispatch_seq = 1 WHERE window = 0",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE quota_windows SET generation = 20, dispatch_seq = 2 WHERE window = 1",
        [],
    )
    .unwrap();
    drop(conn);

    assert_eq!(
        store.read(binding).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: None,
            weekly: Some(window(2.0, 2_000)),
        })
    );

    // Same-generation/dispatch observation from a newer writer preserves both windows (Plus plan).
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE writer_generation SET generation = 20 WHERE id = 1",
        [],
    )
    .unwrap();
    drop(conn);
    let newer_writer = store.start_writer().unwrap();
    record(
        &newer_writer,
        binding,
        1,
        Some(window(15.0, 3_000)),
        Some(window(6.0, 3_000)),
    );
    assert_eq!(
        store.read(binding).unwrap(),
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(window(15.0, 3_000)),
            weekly: Some(window(6.0, 3_000)),
        })
    );
}
