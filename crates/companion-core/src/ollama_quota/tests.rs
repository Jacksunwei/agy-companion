use std::fs;

use rusqlite::Connection;
use tempfile::TempDir;

use super::*;
use crate::CoreError;

fn sample_usd_snapshot() -> OllamaBalanceSnapshot {
    OllamaBalanceSnapshot {
        included: Some(OllamaIncludedUsdBalance {
            balance_usd: 16.5,
            allowance_usd: 20.0,
            period_from: Some("2026-12-01T00:00:00Z".to_string()),
            period_until: Some("2027-01-01T00:00:00Z".to_string()),
        }),
        purchased_balance_usd: Some(12.25),
        session: None,
        weekly: None,
        plan_tier: Some("Pro".to_string()),
    }
}

fn sample_legacy_snapshot() -> OllamaBalanceSnapshot {
    OllamaBalanceSnapshot {
        included: None,
        purchased_balance_usd: None,
        session: Some(OllamaLegacyQuotaWindow {
            remaining_percent: 82.5,
            resets_at: Some("2026-12-02T06:00:00Z".to_string()),
        }),
        weekly: Some(OllamaLegacyQuotaWindow {
            remaining_percent: 94.0,
            resets_at: Some("2026-12-08T00:00:00Z".to_string()),
        }),
        plan_tier: Some("Max".to_string()),
    }
}

#[test]
fn ollama_quota_reads_are_lazy_and_usage_db_is_untouched() {
    let temp = TempDir::new().unwrap();
    let usage_dir = temp.path().join("usage");
    let store = OllamaQuotaStore::new(&usage_dir).unwrap();
    assert_eq!(store.read().unwrap(), None);
    assert!(!usage_dir.exists());

    fs::create_dir(&usage_dir).unwrap();
    let usage_db = usage_dir.join(crate::usage::USAGE_DB_FILENAME);
    fs::write(&usage_db, b"unrelated usage database").unwrap();
    assert_eq!(store.read().unwrap(), None);
    assert_eq!(fs::read_dir(&usage_dir).unwrap().count(), 1);

    store
        .record_success(&sample_usd_snapshot(), 1_000, 61_000)
        .unwrap();
    assert_eq!(fs::read(usage_db).unwrap(), b"unrelated usage database");
}

#[test]
fn record_success_persists_usd_and_legacy_snapshots_and_ignores_stale_fetches() {
    let temp = TempDir::new().unwrap();
    let store = OllamaQuotaStore::new(temp.path()).unwrap();

    // Seed an initial error so we verify record_success clears last_error.
    store
        .record_error_cooldown(500, 1_500, "temporary upstream timeout")
        .unwrap();

    let usd = sample_usd_snapshot();
    store.record_success(&usd, 2_000, 62_000).unwrap();

    let reopened = OllamaQuotaStore::new(temp.path()).unwrap();
    let rec = reopened.read().unwrap().expect("record present");
    assert_eq!(rec.snapshot, Some(usd.clone()));
    assert_eq!(rec.fetched_at_ms, Some(2_000));
    assert_eq!(rec.next_allowed_poll_at_ms, 62_000);
    assert_eq!(rec.last_error, None);
    assert_eq!(rec.last_attempt_at_ms, Some(2_000));

    // Stale fetch (fetched_at_ms < 2_000) must be ignored.
    let legacy = sample_legacy_snapshot();
    store.record_success(&legacy, 1_900, 99_999).unwrap();
    let after_stale = reopened.read().unwrap().expect("record present");
    assert_eq!(after_stale.snapshot, Some(usd));
    assert_eq!(after_stale.fetched_at_ms, Some(2_000));
    assert_eq!(after_stale.next_allowed_poll_at_ms, 62_000);

    // Newer fetch supersedes with legacy format.
    store.record_success(&legacy, 3_000, 63_000).unwrap();
    let after_newer = reopened.read().unwrap().expect("record present");
    assert_eq!(after_newer.snapshot, Some(legacy));
    assert_eq!(after_newer.fetched_at_ms, Some(3_000));
    assert_eq!(after_newer.next_allowed_poll_at_ms, 63_000);
}

#[test]
fn record_error_cooldown_preserves_stale_snapshot_and_monotonic_retry_after() {
    let temp = TempDir::new().unwrap();
    let store = OllamaQuotaStore::new(temp.path()).unwrap();
    let usd = sample_usd_snapshot();
    store.record_success(&usd, 1_000, 10_000).unwrap();

    // 429 with Retry-After advances cooldown to 120_000 while preserving stale snapshot.
    store
        .record_error_cooldown(2_000, 120_000, "429 rate\nlimited\x00!")
        .unwrap();
    let rec = store.read().unwrap().expect("record");
    assert_eq!(rec.snapshot, Some(usd.clone()));
    assert_eq!(rec.fetched_at_ms, Some(1_000));
    assert_eq!(rec.next_allowed_poll_at_ms, 120_000);
    assert_eq!(rec.last_attempt_at_ms, Some(2_000));
    let err_msg = rec.last_error.as_deref().expect("last_error");
    assert!(!err_msg.chars().any(char::is_control));
    assert!(err_msg.contains("429 rate"));

    // Shorter cooldown arriving during active 429 window must NOT shrink next_allowed_poll_at_ms.
    store
        .record_error_cooldown(3_000, 50_000, "network hiccup")
        .unwrap();
    let after_shorter = store.read().unwrap().expect("record");
    assert_eq!(after_shorter.snapshot, Some(usd));
    assert_eq!(after_shorter.fetched_at_ms, Some(1_000));
    assert_eq!(after_shorter.next_allowed_poll_at_ms, 120_000);
    assert_eq!(after_shorter.last_attempt_at_ms, Some(3_000));
    assert_eq!(after_shorter.last_error.as_deref(), Some("network hiccup"));
}

#[test]
fn ollama_quota_rejects_non_finite_or_out_of_range_values_and_future_schema_version() {
    let temp = TempDir::new().unwrap();
    let store = OllamaQuotaStore::new(temp.path()).unwrap();

    let bad_snapshots = [
        OllamaBalanceSnapshot {
            included: Some(OllamaIncludedUsdBalance {
                balance_usd: f64::NAN,
                allowance_usd: 20.0,
                period_from: None,
                period_until: None,
            }),
            ..Default::default()
        },
        OllamaBalanceSnapshot {
            included: Some(OllamaIncludedUsdBalance {
                balance_usd: -1.0,
                allowance_usd: 20.0,
                period_from: None,
                period_until: None,
            }),
            ..Default::default()
        },
        OllamaBalanceSnapshot {
            purchased_balance_usd: Some(f64::INFINITY),
            ..Default::default()
        },
        OllamaBalanceSnapshot {
            purchased_balance_usd: Some(-0.01),
            ..Default::default()
        },
        OllamaBalanceSnapshot {
            session: Some(OllamaLegacyQuotaWindow {
                remaining_percent: 100.5,
                resets_at: None,
            }),
            ..Default::default()
        },
        OllamaBalanceSnapshot {
            weekly: Some(OllamaLegacyQuotaWindow {
                remaining_percent: -0.1,
                resets_at: None,
            }),
            ..Default::default()
        },
    ];
    for bad in bad_snapshots {
        let err = store
            .record_success(&bad, 1_000, 2_000)
            .expect_err("invalid snapshot must fail");
        assert!(matches!(err, CoreError::UsageDatabase { .. }), "{err:?}");
    }
    assert!(!temp.path().join(OLLAMA_QUOTA_DB_FILENAME).exists());

    // Future schema version fails closed without modifying disk.
    let db_path = temp.path().join(OLLAMA_QUOTA_DB_FILENAME);
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    let before_bytes = fs::read(&db_path).unwrap();
    assert!(matches!(store.read(), Err(CoreError::UsageDatabase { .. })));
    assert!(matches!(
        store.record_success(&sample_usd_snapshot(), 1_000, 2_000),
        Err(CoreError::UsageDatabase { .. })
    ));
    assert_eq!(fs::read(&db_path).unwrap(), before_bytes);
}

#[cfg(unix)]
#[test]
fn ollama_quota_enforces_0600_and_rejects_symlinked_db_and_sidecars() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let temp = TempDir::new().unwrap();
    let store = OllamaQuotaStore::new(temp.path()).unwrap();
    store
        .record_success(&sample_usd_snapshot(), 1_000, 2_000)
        .unwrap();

    let db = temp.path().join(OLLAMA_QUOTA_DB_FILENAME);
    assert_eq!(
        fs::metadata(&db).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let sentinel = temp.path().join("sentinel");
    fs::write(&sentinel, b"keep").unwrap();
    symlink(&sentinel, temp.path().join("ollama-quota.db-journal")).unwrap();
    assert!(store.read().is_err());
    assert!(
        store
            .record_success(&sample_usd_snapshot(), 2_000, 3_000)
            .is_err()
    );
    assert!(store.record_error_cooldown(2_000, 3_000, "err").is_err());
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");

    fs::remove_file(temp.path().join("ollama-quota.db-journal")).unwrap();
    fs::remove_file(&db).unwrap();
    symlink(&sentinel, &db).unwrap();
    assert!(store.read().is_err());
    assert!(
        store
            .record_success(&sample_usd_snapshot(), 2_000, 3_000)
            .is_err()
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
}

#[test]
fn clear_removes_snapshot_lazily() {
    let temp = TempDir::new().unwrap();
    let usage_dir = temp.path().join("usage");
    let store = OllamaQuotaStore::new(&usage_dir).unwrap();

    // Missing dir/db is a lazy no-op.
    store.clear().unwrap();
    assert!(!usage_dir.exists());

    store
        .record_success(&sample_usd_snapshot(), 1_000, 61_000)
        .unwrap();
    assert!(store.read().unwrap().is_some());

    store.clear().unwrap();
    assert_eq!(store.read().unwrap(), None);
}

#[test]
fn busy_timeout_survives_lock_contention_over_150ms() {
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = TempDir::new().unwrap();
    let store = OllamaQuotaStore::new(temp.path()).unwrap();
    let usd = sample_usd_snapshot();
    store.record_success(&usd, 1_000, 61_000).unwrap();

    let db_path = temp.path().join(OLLAMA_QUOTA_DB_FILENAME);
    let (locked_tx, locked_rx) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        locked_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(220));
        conn.execute_batch("COMMIT;").unwrap();
    });

    locked_rx.recv().unwrap();
    let rec = store.read().unwrap().expect("record present");
    assert_eq!(rec.snapshot, Some(usd));
    holder.join().unwrap();
}
