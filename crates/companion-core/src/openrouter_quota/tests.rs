use std::fs;

use rusqlite::Connection;
use tempfile::TempDir;

use super::*;
use crate::CoreError;

fn sample_key_status(fetched_at_ms: u64, next_poll_ms: u64) -> OpenRouterKeyStatusRecord {
    OpenRouterKeyStatusRecord {
        label: Some("sk-or-v1-dev".to_string()),
        limit_usd: Some(50.0),
        limit_remaining_usd: Some(31.4),
        limit_reset: Some("monthly".to_string()),
        include_byok_in_limit: true,
        usage_usd: 18.6,
        usage_daily_usd: 1.42,
        usage_weekly_usd: 7.25,
        usage_monthly_usd: 18.6,
        byok_usage_usd: 2.1,
        byok_usage_daily_usd: 0.85,
        byok_usage_weekly_usd: 1.5,
        byok_usage_monthly_usd: 2.1,
        is_free_tier: false,
        rate_limit_requests: Some(100),
        rate_limit_interval: Some("10s".to_string()),
        free_model_daily_requests: Some(1000),
        fetched_at_ms,
        next_allowed_poll_at_ms: next_poll_ms,
        last_error: None,
    }
}

fn sample_price(model_id: &str, prompt: Option<f64>) -> OpenRouterModelPriceRecord {
    OpenRouterModelPriceRecord {
        model_id: model_id.to_string(),
        display_name: format!("Display {model_id}"),
        context_length: Some(200_000),
        max_output_tokens: Some(32_768),
        prompt_usd_per_token: prompt,
        completion_usd_per_token: Some(0.000015),
        cache_read_usd_per_token: Some(0.0000003),
        cache_write_usd_per_token: Some(0.00000375),
        request_usd: Some(0.0),
        image_usd: Some(0.0048),
        supports_reasoning: true,
        supports_vision: true,
        supports_tools: true,
        updated_at_ms: 1_700_000_000_000,
    }
}

fn sample_call_cost(
    response_id: &str,
    ts: &str,
    model: &str,
    cost_usd: Option<f64>,
    upstream_usd: Option<f64>,
    is_byok: bool,
) -> OpenRouterCallCostRecord {
    OpenRouterCallCostRecord {
        response_id: response_id.to_string(),
        timestamp_utc: ts.to_string(),
        model: model.to_string(),
        prompt_tokens: 1_200,
        completion_tokens: 450,
        cached_tokens: 800,
        cache_write_tokens: 100,
        reasoning_tokens: 200,
        cost_usd,
        upstream_inference_cost_usd: upstream_usd,
        is_byok,
    }
}

#[test]
fn reads_are_lazy_and_leave_usage_db_untouched() {
    let temp = TempDir::new().unwrap();
    let usage_dir = temp.path().join("usage");
    let store = OpenRouterQuotaStore::new(&usage_dir).unwrap();

    assert_eq!(store.load_key_status().unwrap(), None);
    assert_eq!(
        store
            .load_model_price("anthropic/claude-sonnet-4.6")
            .unwrap(),
        None
    );
    assert!(store.load_all_model_prices().unwrap().is_empty());
    assert_eq!(store.load_call_cost_by_response_id("gen-1").unwrap(), None);
    assert!(
        store
            .load_call_costs_since("2026-12-01T00:00:00Z")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.sum_call_costs_since("2026-12-01T00:00:00Z").unwrap(),
        OpenRouterCallCostTotals::default()
    );
    store.clear_key_status().unwrap();
    assert!(!usage_dir.exists());

    fs::create_dir(&usage_dir).unwrap();
    let usage_db = usage_dir.join(crate::usage::USAGE_DB_FILENAME);
    fs::write(&usage_db, b"v4 usage db untouched").unwrap();
    assert_eq!(store.load_key_status().unwrap(), None);
    assert_eq!(fs::read_dir(&usage_dir).unwrap().count(), 1);

    store
        .upsert_key_status(&sample_key_status(1_000, 61_000))
        .unwrap();
    assert_eq!(fs::read(usage_db).unwrap(), b"v4 usage db untouched");
}

#[test]
fn key_status_upsert_stale_rejection_poll_error_cooldown_and_clear() {
    let temp = TempDir::new().unwrap();
    let store = OpenRouterQuotaStore::new(temp.path()).unwrap();

    // Seed initial poll error before any snapshot exists.
    store
        .record_poll_error(10_000, "503 upstream\nerror\x00!")
        .unwrap();
    let err_rec = store.load_key_status().unwrap().expect("error row");
    assert_eq!(err_rec.fetched_at_ms, 0);
    assert_eq!(err_rec.next_allowed_poll_at_ms, 10_000);
    let err_msg = err_rec.last_error.as_deref().expect("last_error");
    assert!(!err_msg.chars().any(char::is_control));
    assert!(err_msg.contains("503 upstream"));

    // Successful upsert replaces error and persists full record.
    let status = sample_key_status(2_000, 62_000);
    store.upsert_key_status(&status).unwrap();
    assert_eq!(store.load_key_status().unwrap(), Some(status.clone()));

    // Stale fetch (fetched_at_ms < 2_000) is ignored.
    let mut stale = sample_key_status(1_500, 99_999);
    stale.usage_usd = 999.0;
    store.upsert_key_status(&stale).unwrap();
    assert_eq!(store.load_key_status().unwrap(), Some(status.clone()));

    // Poll error preserves snapshot and advances next_allowed_poll_at_ms monotonically.
    store
        .record_poll_error(120_000, "429 rate limited")
        .unwrap();
    let after_429 = store.load_key_status().unwrap().expect("record");
    assert_eq!(after_429.usage_usd, status.usage_usd);
    assert_eq!(after_429.fetched_at_ms, 2_000);
    assert_eq!(after_429.next_allowed_poll_at_ms, 120_000);
    assert_eq!(after_429.last_error.as_deref(), Some("429 rate limited"));

    // Shorter cooldown must NOT shrink next_allowed_poll_at_ms.
    store.record_poll_error(50_000, "timeout").unwrap();
    let after_short = store.load_key_status().unwrap().expect("record");
    assert_eq!(after_short.next_allowed_poll_at_ms, 120_000);
    assert_eq!(after_short.last_error.as_deref(), Some("timeout"));

    // Sanitization of NaN / Inf / negative floats before SQLite write.
    let mut dirty = sample_key_status(3_000, 63_000);
    dirty.limit_usd = Some(-1.0);
    dirty.limit_remaining_usd = Some(f64::NAN);
    dirty.usage_usd = f64::INFINITY;
    dirty.usage_daily_usd = -5.0;
    store.upsert_key_status(&dirty).unwrap();
    let cleaned = store.load_key_status().unwrap().expect("cleaned record");
    assert_eq!(cleaned.limit_usd, None);
    assert_eq!(cleaned.limit_remaining_usd, None);
    assert_eq!(cleaned.usage_usd, 0.0);
    assert_eq!(cleaned.usage_daily_usd, 0.0);

    store.clear_key_status().unwrap();
    assert_eq!(store.load_key_status().unwrap(), None);
}

#[test]
fn model_prices_batch_upsert_lookup_ordering_and_float_sanitization() {
    let temp = TempDir::new().unwrap();
    let store = OpenRouterQuotaStore::new(temp.path()).unwrap();

    // Empty slice is a no-op and does not create DB.
    store.upsert_model_prices(&[]).unwrap();
    assert!(!store.db_path().exists());

    let p1 = sample_price("openai/gpt-5.4", Some(0.0000025));
    let mut p2 = sample_price("anthropic/claude-sonnet-4.6", Some(0.000003));
    p2.cache_read_usd_per_token = Some(-0.0);
    let mut p_auto = sample_price("openrouter/auto", Some(-1.0));
    p_auto.completion_usd_per_token = Some(f64::NAN);
    p_auto.request_usd = Some(f64::INFINITY);

    store
        .upsert_model_prices(&[p1.clone(), p2.clone(), p_auto])
        .unwrap();

    let loaded_p1 = store
        .load_model_price("openai/gpt-5.4")
        .unwrap()
        .expect("p1");
    assert_eq!(loaded_p1, p1);

    let loaded_auto = store
        .load_model_price("openrouter/auto")
        .unwrap()
        .expect("auto");
    assert_eq!(loaded_auto.prompt_usd_per_token, None);
    assert_eq!(loaded_auto.completion_usd_per_token, None);
    assert_eq!(loaded_auto.request_usd, None);

    let all = store.load_all_model_prices().unwrap();
    let ids: Vec<&str> = all.iter().map(|p| p.model_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "anthropic/claude-sonnet-4.6",
            "openai/gpt-5.4",
            "openrouter/auto"
        ]
    );

    // Upsert overwrites existing row cleanly.
    let mut p1_updated = p1;
    p1_updated.prompt_usd_per_token = Some(0.000002);
    p1_updated.updated_at_ms = 1_700_000_009_000;
    store.upsert_model_prices(&[p1_updated.clone()]).unwrap();
    assert_eq!(
        store.load_model_price("openai/gpt-5.4").unwrap(),
        Some(p1_updated)
    );
}

#[test]
fn call_costs_insert_lookup_since_query_totals_and_validation() {
    let temp = TempDir::new().unwrap();
    let store = OpenRouterQuotaStore::new(temp.path()).unwrap();

    let c1 = sample_call_cost(
        "gen-001",
        "2026-12-01T10:00:00Z",
        "anthropic/claude-sonnet-4.6",
        Some(0.0125),
        Some(0.0200), // non-BYOK upstream_inference_cost must NOT be summed into byok_upstream_inference_cost_usd
        false,
    );
    let c2 = sample_call_cost(
        "gen-002",
        "2026-12-05T14:30:00+02:00", // normalizes to 12:30:00Z
        "openai/gpt-5.4",
        Some(0.0005),
        Some(0.0500),
        true,
    );
    let c3 = sample_call_cost(
        "gen-003",
        "2026-12-06T09:00:00Z",
        "openrouter/auto",
        Some(f64::NAN), // sanitized to None
        Some(-2.0),     // sanitized to None
        false,
    );

    store.insert_call_cost(&c1).unwrap();
    store.insert_call_cost(&c2).unwrap();
    store.insert_call_cost(&c3).unwrap();

    assert_eq!(
        store.load_call_cost_by_response_id("gen-001").unwrap(),
        Some(c1.clone())
    );
    let loaded_c2 = store
        .load_call_cost_by_response_id("gen-002")
        .unwrap()
        .expect("c2");
    assert_eq!(loaded_c2.timestamp_utc, "2026-12-05T12:30:00Z");
    assert!(loaded_c2.is_byok);

    let loaded_c3 = store
        .load_call_cost_by_response_id("gen-003")
        .unwrap()
        .expect("c3");
    assert_eq!(loaded_c3.cost_usd, None);
    assert_eq!(loaded_c3.upstream_inference_cost_usd, None);

    let since = store.load_call_costs_since("2026-12-05T00:00:00Z").unwrap();
    let since_ids: Vec<&str> = since.iter().map(|c| c.response_id.as_str()).collect();
    assert_eq!(since_ids, vec!["gen-002", "gen-003"]);

    let totals = store.sum_call_costs_since("2026-12-01T00:00:00Z").unwrap();
    assert_eq!(totals.calls, 3);
    assert_eq!(totals.byok_calls, 1);
    assert!((totals.cost_usd - 0.013).abs() < 1e-12);
    // Only BYOK row c2's 0.0500 is included; non-BYOK row c1's 0.0200 is excluded to prevent double-counting.
    assert!((totals.byok_upstream_inference_cost_usd - 0.0500).abs() < 1e-12);
    assert!(((totals.cost_usd + totals.byok_upstream_inference_cost_usd) - 0.063).abs() < 1e-12);

    // Invalid inputs fail cleanly.
    assert!(matches!(
        store.insert_call_cost(&sample_call_cost(
            "   ",
            "2026-12-06T09:00:00Z",
            "openai/gpt-5.4",
            None,
            None,
            false
        )),
        Err(CoreError::UsageDatabase { .. })
    ));
    assert!(matches!(
        store.insert_call_cost(&sample_call_cost(
            "gen-bad-ts",
            "not-a-timestamp",
            "openai/gpt-5.4",
            None,
            None,
            false
        )),
        Err(CoreError::UsageDatabase { .. })
    ));
}

#[test]
fn wal_mode_user_version_and_future_schema_fail_closed() {
    let temp = TempDir::new().unwrap();
    let store = OpenRouterQuotaStore::new(temp.path()).unwrap();
    store
        .upsert_key_status(&sample_key_status(1_000, 61_000))
        .unwrap();

    {
        let conn = Connection::open(store.db_path()).unwrap();
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
        let ver: u32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(ver, OPENROUTER_QUOTA_DB_SCHEMA_VERSION);
    }

    // Future schema version (> 1) fails closed on read and write without mutating disk.
    let future_temp = TempDir::new().unwrap();
    let future_store = OpenRouterQuotaStore::new(future_temp.path()).unwrap();
    {
        let conn = Connection::open(future_store.db_path()).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
    }
    let before = fs::read(future_store.db_path()).unwrap();
    assert!(matches!(
        future_store.load_key_status(),
        Err(CoreError::UsageDatabase { .. })
    ));
    assert!(matches!(
        future_store.upsert_key_status(&sample_key_status(1_000, 61_000)),
        Err(CoreError::UsageDatabase { .. })
    ));
    assert!(matches!(
        future_store.record_poll_error(2_000, "err"),
        Err(CoreError::UsageDatabase { .. })
    ));
    assert_eq!(fs::read(future_store.db_path()).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn enforces_0600_permissions_and_rejects_symlinks_on_db_and_sidecars() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let temp = TempDir::new().unwrap();
    let store = OpenRouterQuotaStore::new(temp.path()).unwrap();
    store
        .upsert_key_status(&sample_key_status(1_000, 61_000))
        .unwrap();

    let db = temp.path().join(OPENROUTER_QUOTA_DB_FILENAME);
    assert_eq!(
        fs::metadata(&db).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // Clearing on an uninitialized (user_version == 0) DB tightens permissions without mutating to WAL.
    let empty_temp = TempDir::new().unwrap();
    let empty_store = OpenRouterQuotaStore::new(empty_temp.path()).unwrap();
    let empty_db = empty_temp.path().join(OPENROUTER_QUOTA_DB_FILENAME);
    {
        let _conn = Connection::open(&empty_db).unwrap();
    }
    fs::set_permissions(&empty_db, fs::Permissions::from_mode(0o644)).unwrap();
    empty_store.clear_key_status().unwrap();
    assert_eq!(
        fs::metadata(&empty_db).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let sentinel = temp.path().join("sentinel");
    fs::write(&sentinel, b"keep").unwrap();

    let journal = temp.path().join("openrouter-quota.db-journal");
    symlink(&sentinel, &journal).unwrap();
    assert!(store.load_key_status().is_err());
    assert!(
        store
            .upsert_key_status(&sample_key_status(2_000, 62_000))
            .is_err()
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
    fs::remove_file(&journal).unwrap();

    // Remove db & any wal/shm, replace db with symlink
    for suffix in ["", "-wal", "-shm"] {
        let p = temp
            .path()
            .join(format!("{OPENROUTER_QUOTA_DB_FILENAME}{suffix}"));
        let _ = fs::remove_file(p);
    }
    symlink(&sentinel, &db).unwrap();
    assert!(store.load_key_status().is_err());
    assert!(
        store
            .upsert_key_status(&sample_key_status(3_000, 63_000))
            .is_err()
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
}

#[test]
fn ro_queries_succeed_without_modifying_permissions_and_under_concurrent_writes() {
    let temp = TempDir::new().unwrap();
    let store = OpenRouterQuotaStore::new(temp.path()).unwrap();

    let status = sample_key_status(1_000, 61_000);
    let price = sample_price("anthropic/claude-sonnet-4.6", Some(0.000003));
    let cost = sample_call_cost(
        "gen-ro-1",
        "2026-12-01T10:00:00Z",
        "anthropic/claude-sonnet-4.6",
        Some(0.01),
        None,
        false,
    );
    store.upsert_key_status(&status).unwrap();
    store
        .upsert_model_prices(std::slice::from_ref(&price))
        .unwrap();
    store.insert_call_cost(&cost).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let db_path = store.db_path().to_path_buf();
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o440)).unwrap();

        assert_eq!(store.load_key_status().unwrap(), Some(status.clone()));
        assert_eq!(
            store
                .load_model_price("anthropic/claude-sonnet-4.6")
                .unwrap(),
            Some(price.clone())
        );
        assert_eq!(store.load_all_model_prices().unwrap().len(), 1);
        assert_eq!(
            store.load_call_cost_by_response_id("gen-ro-1").unwrap(),
            Some(cost.clone())
        );
        assert_eq!(
            store
                .load_call_costs_since("2026-12-01T00:00:00Z")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .sum_call_costs_since("2026-12-01T00:00:00Z")
                .unwrap()
                .calls,
            1
        );
        assert_eq!(
            fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
            0o440,
            "RO queries must never mutate SQLite file permissions"
        );
    }

    let concurrent_temp = TempDir::new().unwrap();
    let concurrent_store = OpenRouterQuotaStore::new(concurrent_temp.path()).unwrap();
    concurrent_store.upsert_key_status(&status).unwrap();
    concurrent_store.upsert_model_prices(&[price]).unwrap();
    concurrent_store.insert_call_cost(&cost).unwrap();

    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            for i in 0..8u64 {
                let mut next = sample_key_status(2_000 + i, 62_000 + i);
                next.usage_usd = 20.0 + i as f64;
                concurrent_store.upsert_key_status(&next).unwrap();
                concurrent_store
                    .insert_call_cost(&sample_call_cost(
                        &format!("gen-concurrent-{i}"),
                        "2026-12-02T00:00:00Z",
                        "anthropic/claude-sonnet-4.6",
                        Some(0.005),
                        None,
                        false,
                    ))
                    .unwrap();
            }
        });
        let reader = scope.spawn(|| {
            for _ in 0..16 {
                let _ = concurrent_store.load_key_status().unwrap();
                let _ = concurrent_store
                    .load_model_price("anthropic/claude-sonnet-4.6")
                    .unwrap();
                let _ = concurrent_store.load_all_model_prices().unwrap();
                let _ = concurrent_store
                    .load_call_cost_by_response_id("gen-ro-1")
                    .unwrap();
                let _ = concurrent_store
                    .load_call_costs_since("2026-12-01T00:00:00Z")
                    .unwrap();
                let _ = concurrent_store
                    .sum_call_costs_since("2026-12-01T00:00:00Z")
                    .unwrap();
            }
        });
        writer.join().unwrap();
        reader.join().unwrap();
    });
}
