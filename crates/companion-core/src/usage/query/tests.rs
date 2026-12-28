use std::fs;
use std::path::PathBuf;

use chrono::Utc;
use tempfile::TempDir;

use super::*;
use crate::fs_safe::FsError;
use crate::usage::{SqliteUsageSink, TelemetrySource, UsageEvent, UsageSink};

fn parse_utc(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts)
        .expect("valid rfc3339")
        .with_timezone(&Utc)
}

#[allow(clippy::too_many_arguments)]
fn make_event(
    ts: &str,
    id: &str,
    provider: &str,
    source: &str,
    model: &str,
    input: u64,
    cached: u64,
    output: u64,
    reasoning: u64,
    latency: u64,
) -> UsageEvent {
    UsageEvent {
        timestamp_utc: ts.to_string(),
        request_id: id.to_string(),
        provider: provider.to_string(),
        model: model.to_string(),
        input_tokens: input,
        output_tokens: output,
        cached_tokens: cached,
        reasoning_tokens: reasoning,
        latency_ms: latency,
        source: source.to_string(),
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

#[test]
fn missing_dir_and_missing_db_return_empty_without_creating_files() {
    let tmp = TempDir::new().expect("tempdir");
    let missing_dir = tmp.path().join("does-not-exist");
    let now = parse_utc("2026-05-15T14:30:00Z");

    let summary = query_usage_summary_at(&missing_dir, UsageRange::Days7, now)
        .expect("missing dir returns empty");
    assert_eq!(summary, UsageSummary::empty_at(UsageRange::Days7, now));
    assert!(!missing_dir.exists(), "must not create usage_dir");

    let existing_dir = tmp.path().join("empty-dir");
    fs::create_dir_all(&existing_dir).expect("mkdir");
    let summary2 = query_usage_summary_at(&existing_dir, UsageRange::Today, now)
        .expect("missing db returns empty");
    assert_eq!(summary2, UsageSummary::empty_at(UsageRange::Today, now));
    assert!(
        !existing_dir.join(USAGE_DB_FILENAME).exists(),
        "must not create usage.db"
    );
}

#[test]
fn schema_version_and_corrupt_db_handling() {
    let tmp = TempDir::new().expect("tempdir");
    let now = parse_utc("2026-05-15T14:30:00Z");

    // user_version == 0 empty DB returns empty summary
    let v0_dir = tmp.path().join("v0");
    fs::create_dir_all(&v0_dir).expect("mkdir");
    {
        let conn = Connection::open(v0_dir.join(USAGE_DB_FILENAME)).expect("create v0 db");
        conn.execute_batch("PRAGMA user_version = 0;").expect("v0");
    }
    let s0 =
        query_usage_summary_at(&v0_dir, UsageRange::Days7, now).expect("v0 returns empty summary");
    assert_eq!(s0.totals.requests, 0);
    assert!(s0.buckets.is_empty());

    // user_version == 5 fails closed (future schema version)
    let v5_dir = tmp.path().join("v5");
    fs::create_dir_all(&v5_dir).expect("mkdir");
    {
        let conn = Connection::open(v5_dir.join(USAGE_DB_FILENAME)).expect("create v5 db");
        conn.execute_batch("PRAGMA user_version = 5;").expect("v5");
    }
    let err_v5 =
        query_usage_summary_at(&v5_dir, UsageRange::Days7, now).expect_err("v5 must fail closed");
    assert!(matches!(err_v5, CoreError::UsageDatabase { .. }));

    // negative user_version fails closed
    let neg_dir = tmp.path().join("neg");
    fs::create_dir_all(&neg_dir).expect("mkdir");
    {
        let conn = Connection::open(neg_dir.join(USAGE_DB_FILENAME)).expect("create neg db");
        conn.execute_batch("PRAGMA user_version = -1;")
            .expect("neg");
    }
    let err_neg = query_usage_summary_at(&neg_dir, UsageRange::Days7, now)
        .expect_err("negative user_version must fail closed");
    assert!(matches!(err_neg, CoreError::UsageDatabase { .. }));

    // corrupt non-sqlite file fails closed
    let corrupt_dir = tmp.path().join("corrupt");
    fs::create_dir_all(&corrupt_dir).expect("mkdir");
    fs::write(corrupt_dir.join(USAGE_DB_FILENAME), b"not a sqlite file").expect("write");
    let err_corrupt = query_usage_summary_at(&corrupt_dir, UsageRange::Days7, now)
        .expect_err("corrupt db must fail closed");
    assert!(matches!(err_corrupt, CoreError::UsageDatabase { .. }));
}

#[test]
fn traversal_and_nul_paths_rejected() {
    let now = parse_utc("2026-05-15T14:30:00Z");
    let err_dotdot = query_usage_summary_at(Path::new("/tmp/../etc"), UsageRange::Days7, now)
        .expect_err(".. traversal rejected");
    assert!(matches!(
        err_dotdot,
        CoreError::Fs(FsError::ParentDirTraversal)
    ));

    let err_nul = query_usage_summary_at(&PathBuf::from("/tmp/bad\0dir"), UsageRange::Days7, now)
        .expect_err("NUL rejected");
    assert!(matches!(err_nul, CoreError::Fs(FsError::ContainsNul)));
}

#[cfg(unix)]
#[test]
fn unix_symlinks_and_fifos_rejected_without_blocking() {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    let tmp = TempDir::new().expect("tempdir");
    let now = parse_utc("2026-05-15T14:30:00Z");

    // Symlinked usage_dir
    let real_dir = tmp.path().join("real");
    fs::create_dir_all(&real_dir).expect("mkdir");
    let link_dir = tmp.path().join("link_dir");
    symlink(&real_dir, &link_dir).expect("symlink dir");
    let err = query_usage_summary_at(&link_dir, UsageRange::Days7, now)
        .expect_err("symlink dir rejected");
    assert!(matches!(
        err,
        CoreError::Fs(FsError::SymlinkRejected { .. })
    ));

    // Symlinked usage.db
    let db_dir = tmp.path().join("db_link");
    fs::create_dir_all(&db_dir).expect("mkdir");
    let target_file = tmp.path().join("target.db");
    fs::write(&target_file, b"").expect("write");
    symlink(&target_file, db_dir.join(USAGE_DB_FILENAME)).expect("symlink db");
    let err =
        query_usage_summary_at(&db_dir, UsageRange::Days7, now).expect_err("symlink db rejected");
    assert!(matches!(
        err,
        CoreError::Fs(FsError::SymlinkRejected { .. })
    ));

    // Symlinked -wal sidecar
    let wal_dir = tmp.path().join("wal_link");
    fs::create_dir_all(&wal_dir).expect("mkdir");
    let sink = SqliteUsageSink::new(&wal_dir).expect("sink");
    sink.record_checked(&make_event(
        "2026-05-15T10:00:00Z",
        "req-wal",
        "gemini",
        "proxy",
        "gemini-4-carbon",
        100,
        0,
        10,
        0,
        50,
    ))
    .expect("seed");
    drop(sink);
    let wal_path = fs_safe::append_os_suffix(&wal_dir.join(USAGE_DB_FILENAME), "-wal");
    let _ = fs::remove_file(&wal_path);
    symlink(&target_file, &wal_path).expect("symlink wal");
    let err =
        query_usage_summary_at(&wal_dir, UsageRange::Days7, now).expect_err("symlink wal rejected");
    assert!(matches!(
        err,
        CoreError::Fs(FsError::SymlinkRejected { .. })
    ));

    // FIFO usage.db must fail immediately without blocking
    let fifo_dir = tmp.path().join("fifo_db");
    fs::create_dir_all(&fifo_dir).expect("mkdir");
    let fifo_path = fifo_dir.join(USAGE_DB_FILENAME);
    let status = Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("mkfifo");
    assert!(status.success());
    let err =
        query_usage_summary_at(&fifo_dir, UsageRange::Days7, now).expect_err("fifo db rejected");
    assert!(matches!(err, CoreError::Fs(FsError::NotRegularFile { .. })));
}

#[test]
fn aggregates_today_7d_30d_and_excludes_out_of_range_and_corrupt_timestamps() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
    let now = parse_utc("2026-05-15T14:30:00Z");

    let events = [
        // Today hour 09 — built-in Antigravity
        make_event(
            "2026-05-15T09:15:00Z",
            "r1",
            "antigravity",
            "builtin",
            "gemini-3.8-pro",
            1000,
            400,
            200,
            50,
            300,
        ),
        // Today hour 14 — BYOM Gemini
        make_event(
            "2026-05-15T14:05:00Z",
            "r2",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            2000,
            1500,
            500,
            100,
            500,
        ),
        // 3 days ago — BYOM Gemini second model
        make_event(
            "2026-05-12T11:00:00Z",
            "r3",
            "gemini",
            "proxy",
            "gemini-4-neon",
            500,
            100,
            150,
            20,
            100,
        ),
        // 20 days ago — inside 30d, outside 7d
        make_event(
            "2026-04-25T08:00:00Z",
            "r4",
            "antigravity",
            "builtin",
            "gemini-3.8-pro",
            400,
            0,
            80,
            0,
            200,
        ),
        // 40 days ago — outside 30d
        make_event(
            "2026-04-05T08:00:00Z",
            "r5",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            9999,
            0,
            999,
            0,
            999,
        ),
        // Extreme future / garbage timestamps — MUST be excluded
        make_event(
            "9999-12-31T23:59:59Z",
            "r6",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            8888,
            0,
            888,
            0,
            888,
        ),
        make_event(
            "../../etc/passwd",
            "r7",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            7777,
            0,
            777,
            0,
            777,
        ),
    ];

    for ev in &events {
        sink.record_checked(ev).expect("record");
    }

    // 1d (Today): r1 + r2, 15 hourly buckets ("00:00"..="14:00")
    let s1d = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("1d");
    assert_eq!(s1d.range, UsageRange::Today);
    assert_eq!(s1d.since_utc, "2026-05-15T00:00:00Z");
    assert_eq!(s1d.totals.requests, 2);
    assert_eq!(s1d.totals.input_tokens, 3000);
    assert_eq!(s1d.totals.cached_tokens, 1900);
    assert_eq!(s1d.totals.output_tokens, 700);
    assert_eq!(s1d.totals.reasoning_tokens, 150);
    assert_eq!(s1d.buckets.len(), 15);
    assert_eq!(s1d.buckets[0].label, "00:00");
    assert_eq!(s1d.buckets[9].label, "09:00");
    assert_eq!(s1d.buckets[9].requests, 1);
    assert_eq!(s1d.buckets[14].label, "14:00");
    assert_eq!(s1d.buckets[14].requests, 1);
    assert_eq!(s1d.by_model.len(), 2);
    assert_eq!(s1d.by_model[0].key, "gemini-4-carbon");
    assert_eq!(s1d.by_model[0].provider, "gemini");
    assert_eq!(s1d.by_model[0].source.as_deref(), Some("proxy"));
    assert_eq!(s1d.by_model[0].model_count, None);
    assert_eq!(s1d.by_model[0].avg_latency_ms, 500);
    assert_eq!(s1d.by_model[1].key, "gemini-3.8-pro");
    assert_eq!(s1d.by_model[1].provider, "antigravity");
    assert_eq!(s1d.by_model[1].source.as_deref(), Some("builtin"));

    // 7d: r1 + r2 + r3, 7 daily buckets ("2026-05-09"..="2026-05-15")
    let s7d = query_usage_summary_at(tmp.path(), UsageRange::Days7, now).expect("7d");
    assert_eq!(s7d.totals.requests, 3);
    assert_eq!(s7d.totals.input_tokens, 3500);
    assert_eq!(s7d.buckets.len(), 7);
    assert_eq!(s7d.buckets[0].label, "2026-05-09");
    assert_eq!(s7d.buckets[3].label, "2026-05-12");
    assert_eq!(s7d.buckets[3].requests, 1);
    assert_eq!(s7d.buckets[6].label, "2026-05-15");
    assert_eq!(s7d.buckets[6].requests, 2);
    assert_eq!(s7d.by_provider.len(), 2);
    assert_eq!(s7d.by_provider[0].key, "gemini");
    assert_eq!(s7d.by_provider[0].source, None);
    assert_eq!(s7d.by_provider[0].model_count, Some(2));
    assert_eq!(s7d.by_provider[0].avg_latency_ms, 300); // (500 + 100) / 2
    assert_eq!(s7d.by_provider[1].key, "antigravity");
    assert_eq!(s7d.by_provider[1].model_count, Some(1));

    // 30d: r1 + r2 + r3 + r4, 30 daily buckets
    let s30d = query_usage_summary_at(tmp.path(), UsageRange::Days30, now).expect("30d");
    assert_eq!(s30d.totals.requests, 4);
    assert_eq!(s30d.totals.input_tokens, 3900);
    assert_eq!(s30d.buckets.len(), 30);
    assert_eq!(s30d.buckets[0].label, "2026-04-16");
    assert_eq!(s30d.buckets[29].label, "2026-05-15");
    assert_eq!(s30d.by_provider[1].avg_latency_ms, 250); // (300 + 200) / 2
}

#[test]
fn corrupt_hour_and_date_timestamps_excluded_consistently_across_ranges() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
    let now = parse_utc("2026-06-02T14:30:00Z");

    let events = [
        // Valid today
        make_event(
            "2026-06-02T09:00:00Z",
            "ok-1",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            1000,
            500,
            200,
            10,
            100,
        ),
        // Valid today with fractional seconds
        make_event(
            "2026-06-02T14:15:30.456Z",
            "ok-2",
            "antigravity",
            "builtin",
            "gemini-3.8-pro",
            500,
            100,
            100,
            0,
            200,
        ),
        // Valid 3 days ago (in 7d & 30d)
        make_event(
            "2026-05-30T10:00:00Z",
            "ok-3",
            "gemini",
            "proxy",
            "gemini-4-neon",
            300,
            0,
            50,
            0,
            150,
        ),
        // Corrupt hour 99:99:99 today — MUST be excluded from totals, buckets, by_model, by_provider
        make_event(
            "2026-06-02T99:99:99Z",
            "bad-hour-99",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            9999,
            0,
            999,
            0,
            999,
        ),
        // Corrupt hour 24:00:00 today — MUST be excluded
        make_event(
            "2026-06-02T24:00:00Z",
            "bad-hour-24",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            8888,
            0,
            888,
            0,
            888,
        ),
        // Corrupt cross-month day 2026-05-99 inside 7d/30d lexicographic window — MUST be excluded
        make_event(
            "2026-05-99T12:00:00Z",
            "bad-date-99",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            7777,
            0,
            777,
            0,
            777,
        ),
    ];
    for ev in &events {
        sink.record_checked(ev).expect("record");
    }

    for (range, expected_requests, expected_input) in [
        (UsageRange::Today, 2u64, 1500u64),
        (UsageRange::Days7, 3u64, 1800u64),
        (UsageRange::Days30, 3u64, 1800u64),
    ] {
        let summary = query_usage_summary_at(tmp.path(), range, now).expect("summary");
        let bucket_requests: u64 = summary.buckets.iter().map(|b| b.requests).sum();
        let bucket_input: u64 = summary.buckets.iter().map(|b| b.input_tokens).sum();
        let model_requests: u64 = summary.by_model.iter().map(|m| m.requests).sum();
        let provider_requests: u64 = summary.by_provider.iter().map(|p| p.requests).sum();

        assert_eq!(summary.totals.requests, expected_requests, "{range:?}");
        assert_eq!(summary.totals.input_tokens, expected_input, "{range:?}");
        assert_eq!(
            summary.totals.requests, bucket_requests,
            "totals.requests must equal sum(buckets) for {range:?}"
        );
        assert_eq!(
            summary.totals.input_tokens, bucket_input,
            "totals.input_tokens must equal sum(buckets) for {range:?}"
        );
        assert_eq!(summary.totals.requests, model_requests, "{range:?}");
        assert_eq!(summary.totals.requests, provider_requests, "{range:?}");
    }
}

#[test]
fn v2_reconciled_and_normalized_utc_rows_aggregate_without_double_counting() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
    let now = parse_utc("2026-05-15T20:00:00Z");

    // 1. Proxy row followed by matching LS row -> reconciles to 1 row (no double-count).
    let mut proxy_ev = make_event(
        "2026-05-15T10:15:30.999Z",
        "proxy:resp-1",
        "gemini",
        "proxy",
        "gemini-4-carbon",
        1000,
        600,
        200,
        50,
        400,
    );
    proxy_ev.response_id = Some("G4EIa-q1".to_string());
    proxy_ev.telemetry_source = TelemetrySource::Proxy;

    let mut ls_match = make_event(
        "2026-05-15T10:15:31.123Z",
        "ls:conv_q1:1:0",
        "antigravity",
        "builtin",
        "gemini-4-carbon",
        1000,
        600,
        200,
        50,
        420,
    );
    ls_match.response_id = Some("G4EIa-q1".to_string());
    ls_match.conversation_id = Some("conv_q1".to_string());
    ls_match.telemetry_source = TelemetrySource::Ls;

    // 2. LS-only row with non-UTC offset (-07:00) -> normalized to 2026-05-15T18:00:00Z.
    let mut ls_offset = make_event(
        "2026-05-15T11:00:00.456-07:00",
        "ls:conv_q2:2:0",
        "antigravity",
        "builtin",
        "claude-sonnet-4-6",
        2000,
        1000,
        300,
        0,
        600,
    );
    ls_offset.response_id = Some("AJ8Ia-q2".to_string());
    ls_offset.conversation_id = Some("conv_q2".to_string());
    ls_offset.telemetry_source = TelemetrySource::Ls;

    // 3. SIDE_QUESTION clone of ls_offset -> must not double-count.
    let mut side_q = ls_offset.clone();
    side_q.request_id = "ls:conv_sideq:2:0".to_string();
    side_q.conversation_id = Some("conv_sideq".to_string());

    sink.record_batch_checked(&[proxy_ev, ls_match, ls_offset, side_q], None)
        .expect("record v2 batch");

    let s1d = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("1d");
    assert_eq!(s1d.totals.requests, 2);
    assert_eq!(s1d.totals.input_tokens, 3000);
    assert_eq!(s1d.totals.cached_tokens, 1600);
    assert_eq!(s1d.buckets[10].label, "10:00");
    assert_eq!(s1d.buckets[10].requests, 1);
    assert_eq!(s1d.buckets[18].label, "18:00");
    assert_eq!(s1d.buckets[18].requests, 1);

    let s7d = query_usage_summary_at(tmp.path(), UsageRange::Days7, now).expect("7d");
    assert_eq!(s7d.totals.requests, 2);
    let s30d = query_usage_summary_at(tmp.path(), UsageRange::Days30, now).expect("30d");
    assert_eq!(s30d.totals.requests, 2);
}

#[test]
fn query_by_model_and_provider_groups_all_builtin_models_under_antigravity_separately_from_proxy() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
    let now = parse_utc("2026-05-15T18:00:00Z");

    let events = vec![
        make_event(
            "2026-05-15T10:00:00Z",
            "req-ag-gemini",
            "antigravity",
            "builtin",
            "gemini-4-neon",
            1000,
            500,
            100,
            0,
            200,
        ),
        make_event(
            "2026-05-15T10:01:00Z",
            "req-ag-claude",
            "antigravity",
            "builtin",
            "claude-sonnet-5-5",
            2000,
            1500,
            200,
            0,
            300,
        ),
        make_event(
            "2026-05-15T10:02:00Z",
            "req-ag-openai",
            "antigravity",
            "builtin",
            "gpt-5.2",
            500,
            100,
            50,
            0,
            250,
        ),
        make_event(
            "2026-05-15T10:03:00Z",
            "req-proxy-gemini",
            "gemini",
            "proxy",
            "gemini-4-neon",
            1200,
            600,
            120,
            0,
            180,
        ),
        make_event(
            "2026-05-15T10:04:00Z",
            "req-proxy-codex",
            "openai-codex",
            "proxy",
            "gpt-6.2-sol",
            800,
            200,
            80,
            0,
            220,
        ),
    ];
    sink.record_batch_checked(&events, None).expect("record");

    let summary = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("summary");

    // By provider: single "antigravity" row with all 3 built-in models, plus separate proxy rows.
    assert_eq!(summary.by_provider.len(), 3);
    let ag_prov = summary
        .by_provider
        .iter()
        .find(|r| r.provider == "antigravity")
        .expect("antigravity provider row");
    assert_eq!(ag_prov.model_count, Some(3));
    assert_eq!(ag_prov.requests, 3);
    assert_eq!(ag_prov.input_tokens, 3500);

    let gem_prov = summary
        .by_provider
        .iter()
        .find(|r| r.provider == "gemini")
        .expect("gemini provider row");
    assert_eq!(gem_prov.model_count, Some(1));
    assert_eq!(gem_prov.requests, 1);

    let codex_prov = summary
        .by_provider
        .iter()
        .find(|r| r.provider == "openai-codex")
        .expect("openai-codex provider row");
    assert_eq!(codex_prov.model_count, Some(1));
    assert_eq!(codex_prov.requests, 1);

    // By model: 5 distinct (provider, source, model) rows, keeping builtin vs proxy gemini-4-neon separate.
    assert_eq!(summary.by_model.len(), 5);
    assert!(summary.by_model.iter().any(|r| {
        r.provider == "antigravity"
            && r.source.as_deref() == Some("builtin")
            && r.key == "claude-sonnet-5-5"
    }));
    assert!(summary.by_model.iter().any(|r| {
        r.provider == "antigravity" && r.source.as_deref() == Some("builtin") && r.key == "gpt-5.2"
    }));
    assert!(summary.by_model.iter().any(|r| {
        r.provider == "antigravity"
            && r.source.as_deref() == Some("builtin")
            && r.key == "gemini-4-neon"
    }));
    assert!(summary.by_model.iter().any(|r| {
        r.provider == "gemini" && r.source.as_deref() == Some("proxy") && r.key == "gemini-4-neon"
    }));
    assert!(summary.by_model.iter().any(|r| {
        r.provider == "openai-codex"
            && r.source.as_deref() == Some("proxy")
            && r.key == "gpt-6.2-sol"
    }));
}

#[test]
fn query_by_project_and_project_models_match_totals_including_unattributed() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
    let now = parse_utc("2026-05-15T18:00:00Z");

    let events = vec![
        make_event(
            "2026-05-15T10:00:00Z",
            "p-web-1",
            "gemini",
            "proxy",
            "gemini-4-carbon",
            2000,
            1500,
            500,
            100,
            500,
        )
        .with_project(Some("/workspace/acme-web".to_string())),
        make_event(
            "2026-05-15T10:05:00Z",
            "p-web-2",
            "antigravity",
            "builtin",
            "claude-sonnet-5-5",
            1200,
            600,
            300,
            20,
            300,
        )
        .with_project(Some("file:///workspace/acme-web/".to_string())),
        make_event(
            "2026-05-15T10:10:00Z",
            "p-api-1",
            "antigravity",
            "builtin",
            "gemini-3.8-pro",
            1000,
            400,
            200,
            50,
            300,
        )
        .with_project(Some("/workspace/acme-api".to_string())),
        make_event(
            "2026-05-15T10:15:00Z",
            "p-none-1",
            "gemini",
            "proxy",
            "gemini-4-neon",
            500,
            100,
            150,
            20,
            100,
        ),
    ];
    sink.record_batch_checked(&events, None).expect("record");

    let summary = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("summary");

    // Ordered by (input_tokens + output_tokens) DESC: acme-web (4000), acme-api (1200), "" (650)
    assert_eq!(summary.by_project.len(), 3);
    assert_eq!(summary.by_project[0].key, "/workspace/acme-web");
    assert_eq!(summary.by_project[0].provider, "");
    assert_eq!(summary.by_project[0].source, None);
    assert_eq!(summary.by_project[0].model_count, Some(2));
    assert_eq!(summary.by_project[0].requests, 2);
    assert_eq!(summary.by_project[0].input_tokens, 3200);
    assert_eq!(summary.by_project[0].output_tokens, 800);
    assert_eq!(summary.by_project[0].avg_latency_ms, 400);

    assert_eq!(summary.by_project[1].key, "/workspace/acme-api");
    assert_eq!(summary.by_project[1].model_count, Some(1));
    assert_eq!(summary.by_project[1].requests, 1);

    assert_eq!(summary.by_project[2].key, "");
    assert_eq!(summary.by_project[2].model_count, Some(1));
    assert_eq!(summary.by_project[2].requests, 1);

    // Invariant: sum(by_project) == totals across requests & all token dimensions.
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
    assert_eq!(
        summary
            .by_project
            .iter()
            .map(|r| r.cached_tokens)
            .sum::<u64>(),
        summary.totals.cached_tokens
    );
    assert_eq!(
        summary
            .by_project
            .iter()
            .map(|r| r.output_tokens)
            .sum::<u64>(),
        summary.totals.output_tokens
    );
    assert_eq!(
        summary
            .by_project
            .iter()
            .map(|r| r.reasoning_tokens)
            .sum::<u64>(),
        summary.totals.reasoning_tokens
    );

    // by_project_models preserves (project, provider, source, model) granularity for exact USD.
    assert_eq!(summary.by_project_models.len(), 4);
    assert_eq!(
        summary
            .by_project_models
            .iter()
            .map(|r| r.input_tokens)
            .sum::<u64>(),
        summary.totals.input_tokens
    );
    assert!(summary.by_project_models.iter().any(|r| {
        r.project == "/workspace/acme-web"
            && r.provider == "gemini"
            && r.source == "proxy"
            && r.model == "gemini-4-carbon"
            && r.input_tokens == 2000
    }));
    assert!(summary.by_project_models.iter().any(|r| {
        r.project.is_empty()
            && r.provider == "gemini"
            && r.source == "proxy"
            && r.model == "gemini-4-neon"
            && r.input_tokens == 500
    }));
}

#[test]
fn query_usage_summary_with_projects_dir_enriches_agy_display_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_dir = dir.path().join("usage");
    let projects_dir = dir.path().join("projects");
    std::fs::create_dir_all(&projects_dir).expect("mkdir projects");
    std::fs::write(
        projects_dir.join("proj-acme-web.json"),
        r#"{"id":"proj-acme-web","name":"acme-web"}"#,
    )
    .expect("write web json");
    std::fs::write(
        projects_dir.join("proj-acme-cloud.json"),
        r#"{"id":"proj-acme-cloud","name":"acme-org/cloud-app"}"#,
    )
    .expect("write cloud json");

    let sink = SqliteUsageSink::new(usage_dir.clone()).expect("sink");
    let now = DateTime::parse_from_rfc3339("2026-05-15T12:00:00Z")
        .expect("now")
        .with_timezone(&Utc);

    let mut e1 = make_event(
        "2026-05-15T10:00:00Z",
        "req-web",
        "gemini",
        "proxy",
        "gemini-4-carbon",
        2000,
        1000,
        400,
        50,
        200,
    );
    e1.project = Some("agy:proj-acme-web".to_string());
    let mut e2 = make_event(
        "2026-05-15T10:05:00Z",
        "req-cloud",
        "antigravity",
        "builtin",
        "gemini-3.8-pro",
        1000,
        400,
        200,
        20,
        150,
    );
    e2.project = Some("agy:proj-acme-cloud".to_string());
    let mut e3 = make_event(
        "2026-05-15T10:10:00Z",
        "req-deleted",
        "gemini",
        "proxy",
        "gemini-4-neon",
        500,
        100,
        100,
        10,
        100,
    );
    e3.project = Some("agy:proj-deleted".to_string());
    let mut e4 = make_event(
        "2026-05-15T10:15:00Z",
        "req-path",
        "gemini",
        "proxy",
        "gemini-4-neon",
        300,
        50,
        50,
        5,
        80,
    );
    e4.project = Some("/workspace/cli-repo".to_string());
    let e5 = make_event(
        "2026-05-15T10:20:00Z",
        "req-none",
        "gemini",
        "proxy",
        "gemini-4-neon",
        100,
        0,
        20,
        0,
        50,
    );

    sink.record_batch_checked(&[e1, e2, e3, e4, e5], None)
        .expect("record events");

    // Enriched query resolves agy: project display names from projects_dir.
    let enriched = query_usage_summary_with_projects_dir(
        &usage_dir,
        UsageRange::Days7,
        now,
        Some(&projects_dir),
    )
    .expect("enriched summary");
    let name_for = |key: &str| {
        enriched
            .by_project
            .iter()
            .find(|r| r.key == key)
            .expect("project row")
            .project_display_name
            .as_deref()
    };
    assert_eq!(name_for("agy:proj-acme-web"), Some("acme-web"));
    assert_eq!(name_for("agy:proj-acme-cloud"), Some("acme-org/cloud-app"));
    assert_eq!(name_for("agy:proj-deleted"), None);
    assert_eq!(name_for("/workspace/cli-repo"), None);
    assert_eq!(name_for(""), None);

    // Hermetic default query_usage_summary_at passes None -> project_display_name stays None.
    let hermetic =
        query_usage_summary_at(&usage_dir, UsageRange::Days7, now).expect("hermetic summary");
    assert!(
        hermetic
            .by_project
            .iter()
            .all(|r| r.project_display_name.is_none())
    );
}

#[test]
fn aggregates_cache_write_tokens_on_v4_and_v2_falls_back_to_zero_on_v1_and_omits_zero_from_json() {
    let dir = TempDir::new().expect("temp dir");
    let usage_dir = dir.path().join("v4");
    let sink = SqliteUsageSink::new(usage_dir.clone()).expect("sink");
    let mut e1 = make_event(
        "2026-05-15T10:00:00Z",
        "req-cw-1",
        "opencode-go",
        "proxy",
        "ocgo-claude-haiku-5-5",
        6003,
        0,
        79,
        20,
        120,
    )
    .with_cache_write_tokens(5983);
    e1.project = Some("/workspace/demo".to_string());
    let mut e2 = make_event(
        "2026-05-15T10:05:00Z",
        "req-cw-2",
        "opencode-go",
        "proxy",
        "ocgo-claude-haiku-5-5",
        6003,
        5983,
        79,
        20,
        80,
    );
    e2.project = Some("/workspace/demo".to_string());
    sink.record_batch_checked(&[e1, e2], None)
        .expect("record batch");

    let now = chrono::DateTime::parse_from_rfc3339("2026-05-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let summary = query_usage_summary_at(&usage_dir, UsageRange::Days7, now).expect("v4");
    assert_eq!(summary.totals.cache_write_tokens, 5983);
    assert_eq!(
        summary
            .buckets
            .iter()
            .find(|b| b.label == "2026-05-15")
            .unwrap()
            .cache_write_tokens,
        5983
    );
    assert_eq!(summary.by_model[0].cache_write_tokens, 5983);
    assert_eq!(summary.by_provider[0].cache_write_tokens, 5983);
    assert_eq!(summary.by_project[0].cache_write_tokens, 5983);
    assert_eq!(summary.by_project_models[0].cache_write_tokens, 5983);

    let json_val = serde_json::to_value(&summary).expect("serialize v4");
    assert_eq!(json_val["totals"]["cache_write_tokens"], 5983);
    assert_eq!(json_val["by_model"][0]["cache_write_tokens"], 5983);
    // Zero day bucket omits `cache_write_tokens`.
    assert!(json_val["buckets"][0].get("cache_write_tokens").is_none());

    // Real legacy v2 database (HAS `cache_write_tokens`, no `project` column) preserves values.
    let v2_dir = dir.path().join("v2");
    fs::create_dir_all(&v2_dir).unwrap();
    let v2_db = v2_dir.join(USAGE_DB_FILENAME);
    let conn_v2 = Connection::open(&v2_db).unwrap();
    conn_v2
        .execute_batch(
            "PRAGMA user_version = 2;
             CREATE TABLE usage_events (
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
             INSERT INTO usage_events (
                 request_id, timestamp_utc, provider, model, input_tokens, output_tokens,
                 cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens
             ) VALUES (
                 'req-v2', '2026-05-15T10:00:00Z', 'opencode-go', 'ocgo-claude-haiku-5-5',
                 500, 20, 50, 5, 40, 'proxy', 321
             );",
        )
        .unwrap();
    drop(conn_v2);

    let v2_summary = query_usage_summary_at(&v2_dir, UsageRange::Days7, now).expect("v2");
    assert_eq!(v2_summary.totals.cache_write_tokens, 321);
    assert_eq!(
        v2_summary
            .buckets
            .iter()
            .find(|b| b.label == "2026-05-15")
            .unwrap()
            .cache_write_tokens,
        321
    );
    assert_eq!(v2_summary.by_model[0].cache_write_tokens, 321);
    assert_eq!(v2_summary.by_provider[0].cache_write_tokens, 321);
    assert_eq!(v2_summary.by_project[0].cache_write_tokens, 321);
    assert_eq!(v2_summary.by_project_models[0].cache_write_tokens, 321);

    // Real legacy v1 database (no `cache_write_tokens` or `project` column) returns 0 cleanly.
    let v1_dir = dir.path().join("v1");
    fs::create_dir_all(&v1_dir).unwrap();
    let v1_db = v1_dir.join(USAGE_DB_FILENAME);
    let conn_v1 = Connection::open(&v1_db).unwrap();
    conn_v1
        .execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE usage_events (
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
             INSERT INTO usage_events (
                 request_id, timestamp_utc, provider, model, input_tokens, output_tokens,
                 cached_tokens, reasoning_tokens, latency_ms, source
             ) VALUES (
                 'req-v1', '2026-05-15T10:00:00Z', 'gemini', 'gemini-4-neon',
                 100, 20, 50, 5, 40, 'proxy'
             );",
        )
        .unwrap();
    drop(conn_v1);

    let v1_summary = query_usage_summary_at(&v1_dir, UsageRange::Days7, now).expect("v1");
    assert_eq!(v1_summary.totals.cache_write_tokens, 0);
    assert_eq!(v1_summary.by_model[0].cache_write_tokens, 0);
    assert_eq!(v1_summary.by_provider[0].cache_write_tokens, 0);
    assert_eq!(v1_summary.by_project[0].cache_write_tokens, 0);
    assert_eq!(v1_summary.by_project_models[0].cache_write_tokens, 0);
    let v1_json = serde_json::to_value(&v1_summary).expect("serialize v1");
    assert!(v1_json["totals"].get("cache_write_tokens").is_none());
    assert!(v1_json["by_model"][0].get("cache_write_tokens").is_none());
}

#[test]
fn query_usage_summary_windows_and_buckets_by_injected_local_timezone() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");

    // Events around 2026-12-13 PST (-08:00):
    // - 2026-12-14T02:05:00Z -> 2026-12-13T18:05:00-08:00 (Today 18:00, 7d 2026-12-13)
    // - 2026-12-13T16:30:00Z -> 2026-12-13T08:30:00-08:00 (Today 08:00, 7d 2026-12-13)
    // - 2026-12-13T07:59:59Z -> 2026-12-12T23:59:59-08:00 (excluded from Today, 7d 2026-12-12)
    sink.record(make_event(
        "2026-12-14T02:05:00Z",
        "pst-1",
        "gemini",
        "proxy",
        "gemini-4-neon",
        100,
        20,
        10,
        0,
        50,
    ));
    sink.record(make_event(
        "2026-12-13T16:30:00Z",
        "pst-2",
        "gemini",
        "proxy",
        "gemini-4-neon",
        200,
        40,
        20,
        0,
        60,
    ));
    sink.record(make_event(
        "2026-12-13T07:59:59Z",
        "pst-3",
        "gemini",
        "proxy",
        "gemini-4-neon",
        400,
        80,
        40,
        0,
        70,
    ));
    drop(sink);

    let pst_now = DateTime::parse_from_rfc3339("2026-12-13T18:11:13-08:00").expect("pst");

    let s7d = query_usage_summary_at(tmp.path(), UsageRange::Days7, pst_now).expect("7d");
    assert_eq!(s7d.since_utc, "2026-12-07T08:00:00Z");
    assert_eq!(s7d.totals.requests, 3);
    let labels: Vec<&str> = s7d.buckets.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "2026-12-07",
            "2026-12-08",
            "2026-12-09",
            "2026-12-10",
            "2026-12-11",
            "2026-12-12",
            "2026-12-13",
        ]
    );
    assert_eq!(s7d.buckets[5].requests, 1);
    assert_eq!(s7d.buckets[5].input_tokens, 400);
    assert_eq!(s7d.buckets[6].requests, 2);
    assert_eq!(s7d.buckets[6].input_tokens, 300);

    let s1d = query_usage_summary_at(tmp.path(), UsageRange::Today, pst_now).expect("1d");
    assert_eq!(s1d.since_utc, "2026-12-13T08:00:00Z");
    assert_eq!(s1d.totals.requests, 2);
    assert_eq!(s1d.totals.input_tokens, 300);
    assert_eq!(s1d.buckets.len(), 19); // 00:00..=18:00
    assert_eq!(s1d.buckets[8].label, "08:00");
    assert_eq!(s1d.buckets[8].requests, 1);
    assert_eq!(s1d.buckets[8].input_tokens, 200);
    assert_eq!(s1d.buckets[18].label, "18:00");
    assert_eq!(s1d.buckets[18].requests, 1);
    assert_eq!(s1d.buckets[18].input_tokens, 100);
}

#[test]
fn query_usage_summary_buckets_half_hour_timezone_offset() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");

    // IST (+05:30):
    // - 2026-12-13T18:20:00Z -> 2026-12-13T23:50:00+05:30 -> 2026-12-13
    // - 2026-12-13T18:40:00Z -> 2026-12-14T00:10:00+05:30 -> 2026-12-14
    sink.record(make_event(
        "2026-12-13T18:20:00Z",
        "ist-1",
        "gemini",
        "proxy",
        "gemini-4-neon",
        111,
        0,
        10,
        0,
        25,
    ));
    sink.record(make_event(
        "2026-12-13T18:40:00Z",
        "ist-2",
        "gemini",
        "proxy",
        "gemini-4-neon",
        222,
        0,
        20,
        0,
        25,
    ));
    drop(sink);

    let ist_now = DateTime::parse_from_rfc3339("2026-12-14T01:00:00+05:30").expect("ist");
    let s7d = query_usage_summary_at(tmp.path(), UsageRange::Days7, ist_now).expect("7d");
    assert_eq!(s7d.totals.requests, 2);
    let dec13 = s7d
        .buckets
        .iter()
        .find(|b| b.label == "2026-12-13")
        .unwrap();
    let dec14 = s7d
        .buckets
        .iter()
        .find(|b| b.label == "2026-12-14")
        .unwrap();
    assert_eq!(dec13.requests, 1);
    assert_eq!(dec13.input_tokens, 111);
    assert_eq!(dec14.requests, 1);
    assert_eq!(dec14.input_tokens, 222);
}

#[derive(Clone, Copy, Debug)]
struct SingleTransitionTz {
    transition_utc: chrono::NaiveDateTime,
    before_secs: i32,
    after_secs: i32,
}

#[derive(Clone, Copy, Debug)]
struct SingleTransitionOffset {
    tz: SingleTransitionTz,
    fixed: chrono::FixedOffset,
}

impl std::fmt::Display for SingleTransitionOffset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.fixed, f)
    }
}

impl chrono::Offset for SingleTransitionOffset {
    fn fix(&self) -> chrono::FixedOffset {
        self.fixed
    }
}

impl chrono::TimeZone for SingleTransitionTz {
    type Offset = SingleTransitionOffset;

    fn from_offset(state: &Self::Offset) -> Self {
        state.tz
    }

    fn offset_from_local_date(
        &self,
        local: &chrono::NaiveDate,
    ) -> chrono::LocalResult<Self::Offset> {
        self.offset_from_local_datetime(&local.and_hms_opt(0, 0, 0).unwrap())
    }

    fn offset_from_local_datetime(
        &self,
        local: &chrono::NaiveDateTime,
    ) -> chrono::LocalResult<Self::Offset> {
        let before = SingleTransitionOffset {
            tz: *self,
            fixed: chrono::FixedOffset::east_opt(self.before_secs).unwrap(),
        };
        let after = SingleTransitionOffset {
            tz: *self,
            fixed: chrono::FixedOffset::east_opt(self.after_secs).unwrap(),
        };
        let utc_if_before = *local - chrono::Duration::seconds(i64::from(self.before_secs));
        let utc_if_after = *local - chrono::Duration::seconds(i64::from(self.after_secs));
        match (
            utc_if_before < self.transition_utc,
            utc_if_after >= self.transition_utc,
        ) {
            (true, true) => chrono::LocalResult::Ambiguous(before, after),
            (true, false) => chrono::LocalResult::Single(before),
            (false, true) => chrono::LocalResult::Single(after),
            (false, false) => chrono::LocalResult::None,
        }
    }

    fn offset_from_utc_date(&self, utc: &chrono::NaiveDate) -> Self::Offset {
        self.offset_from_utc_datetime(&utc.and_hms_opt(0, 0, 0).unwrap())
    }

    fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> Self::Offset {
        let fixed = if *utc < self.transition_utc {
            chrono::FixedOffset::east_opt(self.before_secs).unwrap()
        } else {
            chrono::FixedOffset::east_opt(self.after_secs).unwrap()
        };
        SingleTransitionOffset { tz: *self, fixed }
    }
}

#[test]
fn query_usage_summary_handles_dst_fall_back_spring_forward_and_midnight_transitions() {
    // 1. Midnight spring-forward gap (00:00..00:59 skipped, jumps -05:00 -> -04:00 at 05:00Z)
    let midnight_spring = SingleTransitionTz {
        transition_utc: chrono::NaiveDate::from_ymd_opt(2026, 3, 8)
            .unwrap()
            .and_hms_opt(5, 0, 0)
            .unwrap(),
        before_secs: -5 * 3600,
        after_secs: -4 * 3600,
    };
    assert_eq!(
        local_midnight_to_utc(
            &midnight_spring,
            chrono::NaiveDate::from_ymd_opt(2026, 3, 8).unwrap()
        )
        .to_rfc3339_opts(SecondsFormat::Secs, true),
        "2026-03-08T05:00:00Z"
    );

    // 2. Midnight fall-back ambiguous (00:00 occurs twice: -04:00 then -05:00 at 05:00Z)
    let midnight_fall = SingleTransitionTz {
        transition_utc: chrono::NaiveDate::from_ymd_opt(2026, 11, 1)
            .unwrap()
            .and_hms_opt(5, 0, 0)
            .unwrap(),
        before_secs: -4 * 3600,
        after_secs: -5 * 3600,
    };
    assert_eq!(
        local_midnight_to_utc(
            &midnight_fall,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()
        )
        .to_rfc3339_opts(SecondsFormat::Secs, true),
        "2026-11-01T04:00:00Z"
    );

    // 3. US Pacific-like fall-back on 2026-11-01 (-07:00 -> -08:00 at 09:00Z)
    let fall_tz = SingleTransitionTz {
        transition_utc: chrono::NaiveDate::from_ymd_opt(2026, 11, 1)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap(),
        before_secs: -7 * 3600,
        after_secs: -8 * 3600,
    };
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
    // Event on Oct 29 at 00:30 PDT (07:30Z): included in 7d queried on Nov 4 PST!
    sink.record(make_event(
        "2026-10-29T07:30:00Z",
        "dst-oct29",
        "gemini",
        "proxy",
        "gemini-4-neon",
        50,
        0,
        5,
        0,
        10,
    ));
    // Both 01:30 PDT (08:30Z) and 01:30 PST (09:30Z) fold into hour "01:00"
    sink.record(make_event(
        "2026-11-01T08:30:00Z",
        "dst-fb-1",
        "gemini",
        "proxy",
        "gemini-4-neon",
        100,
        0,
        10,
        0,
        10,
    ));
    sink.record(make_event(
        "2026-11-01T09:30:00Z",
        "dst-fb-2",
        "gemini",
        "proxy",
        "gemini-4-neon",
        200,
        0,
        20,
        0,
        10,
    ));
    drop(sink);

    let nov1_now = fall_tz.from_utc_datetime(
        &chrono::NaiveDate::from_ymd_opt(2026, 11, 1)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap(),
    );
    let fb_today = query_usage_summary_at(tmp.path(), UsageRange::Today, nov1_now).expect("fb 1d");
    assert_eq!(fb_today.since_utc, "2026-11-01T07:00:00Z");
    assert_eq!(fb_today.totals.requests, 2);
    assert_eq!(fb_today.buckets[1].label, "01:00");
    assert_eq!(fb_today.buckets[1].requests, 2);
    assert_eq!(fb_today.buckets[1].input_tokens, 300);

    let nov4_now = fall_tz.from_utc_datetime(
        &chrono::NaiveDate::from_ymd_opt(2026, 11, 4)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap(),
    );
    let fb_7d = query_usage_summary_at(tmp.path(), UsageRange::Days7, nov4_now).expect("fb 7d");
    assert_eq!(fb_7d.since_utc, "2026-10-29T07:00:00Z");
    assert_eq!(fb_7d.totals.requests, 3);
    assert_eq!(fb_7d.buckets[0].label, "2026-10-29");
    assert_eq!(fb_7d.buckets[0].requests, 1);
    assert_eq!(fb_7d.buckets[3].label, "2026-11-01");
    assert_eq!(fb_7d.buckets[3].requests, 2);

    // 4. US Pacific-like spring-forward on 2026-03-08 (-08:00 -> -07:00 at 10:00Z)
    let spring_tz = SingleTransitionTz {
        transition_utc: chrono::NaiveDate::from_ymd_opt(2026, 3, 8)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap(),
        before_secs: -8 * 3600,
        after_secs: -7 * 3600,
    };
    let tmp_sf = TempDir::new().expect("tempdir");
    let sink_sf = SqliteUsageSink::new(tmp_sf.path()).expect("sink");
    sink_sf.record(make_event(
        "2026-03-08T09:30:00Z", // 01:30 PST
        "dst-sf-1",
        "gemini",
        "proxy",
        "gemini-4-neon",
        100,
        0,
        10,
        0,
        10,
    ));
    sink_sf.record(make_event(
        "2026-03-08T10:30:00Z", // 03:30 PDT
        "dst-sf-2",
        "gemini",
        "proxy",
        "gemini-4-neon",
        200,
        0,
        20,
        0,
        10,
    ));
    sink_sf.record(make_event(
        "2026-03-09T07:00:00Z", // 00:00 PDT next day -> excluded from Mar 8 Today
        "dst-sf-next",
        "gemini",
        "proxy",
        "gemini-4-neon",
        400,
        0,
        40,
        0,
        10,
    ));
    drop(sink_sf);

    let mar8_now = spring_tz.from_utc_datetime(
        &chrono::NaiveDate::from_ymd_opt(2026, 3, 8)
            .unwrap()
            .and_hms_opt(18, 0, 0)
            .unwrap(),
    );
    let sf_today =
        query_usage_summary_at(tmp_sf.path(), UsageRange::Today, mar8_now).expect("sf 1d");
    assert_eq!(sf_today.since_utc, "2026-03-08T08:00:00Z");
    assert_eq!(sf_today.totals.requests, 2);
    assert_eq!(sf_today.buckets[1].requests, 1);
    assert_eq!(sf_today.buckets[2].requests, 0);
    assert_eq!(sf_today.buckets[3].requests, 1);
}

#[test]
fn timestamp_byte_and_calendar_boundaries_match_sql_window_filter() {
    // 1. Valid edge timestamps (leap day 2024-02-29, 00:00:00Z, 23:59:59Z, .123Z, +00:00).
    let leap_tmp = TempDir::new().expect("tempdir");
    let leap_dir = leap_tmp.path().join("leap");
    let sink = SqliteUsageSink::new(&leap_dir).expect("sink");
    sink.record(make_event(
        "2024-02-29T12:00:00Z",
        "v-leap",
        "gemini",
        "proxy",
        "gemini-4-neon",
        100,
        0,
        10,
        0,
        50,
    ));
    drop(sink);
    {
        let conn = Connection::open(leap_dir.join(USAGE_DB_FILENAME)).expect("open leap db");
        let valid_ts = [
            ("v-start", "2024-02-29T00:00:00Z"),
            ("v-end", "2024-02-29T23:59:59Z"),
            ("v-frac", "2024-02-29T08:15:30.123Z"),
            ("v-plus0", "2024-02-29T18:45:00+00:00"),
        ];
        for (id, ts) in valid_ts {
            conn.execute(
                "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source)
                 VALUES (?1, ?2, 'gemini', 'gemini-4-neon', 100, 10, 0, 0, 50, 'proxy')",
                params![ts, id],
            )
            .expect("insert valid ts");
        }
    }
    let leap_now = parse_utc("2024-02-29T23:59:59Z");
    let leap_summary =
        query_usage_summary_at(&leap_dir, UsageRange::Today, leap_now).expect("leap summary");
    assert_eq!(leap_summary.totals.requests, 5);
    assert_eq!(leap_summary.totals.input_tokens, 500);
    assert_eq!(leap_summary.buckets[0].requests, 1);
    assert_eq!(leap_summary.buckets[8].requests, 1);
    assert_eq!(leap_summary.buckets[12].requests, 1);
    assert_eq!(leap_summary.buckets[18].requests, 1);
    assert_eq!(leap_summary.buckets[23].requests, 1);

    // 2. Invalid calendar dates & times inside lexicographic bounds + non-TEXT timestamp_utc.
    let bad_tmp = TempDir::new().expect("tempdir");
    let bad_dir = bad_tmp.path().join("bad-ts");
    fs::create_dir_all(&bad_dir).expect("mkdir");
    let bad_db = bad_dir.join(USAGE_DB_FILENAME);
    {
        let conn = Connection::open(&bad_db).expect("open bad db");
        conn.execute_batch(
            "PRAGMA user_version = 4;
             CREATE TABLE usage_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 timestamp_utc BLOB,
                 request_id TEXT NOT NULL UNIQUE,
                 provider TEXT NOT NULL,
                 model TEXT NOT NULL,
                 input_tokens INTEGER NOT NULL,
                 output_tokens INTEGER NOT NULL,
                 cached_tokens INTEGER NOT NULL,
                 reasoning_tokens INTEGER NOT NULL,
                 latency_ms INTEGER NOT NULL,
                 source TEXT NOT NULL,
                 cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                 model_display_name TEXT,
                 project TEXT
             );",
        )
        .expect("create permissive table");

        // All invalid dates/times fall lexicographically inside [2026-02-01T00:00:00Z, 2026-05-02T00:00:00Z).
        let invalid_text_ts = [
            "2026-02-29T12:00:00Z",        // non-leap Feb 29
            "2026-02-30T12:00:00Z",        // Feb 30
            "2026-04-31T12:00:00Z",        // Apr 31
            "2026-13-01T12:00:00Z", // month 13 (note: >= 2026-04-01? let's test in 2026-12 window too)
            "2026-00-10T12:00:00Z", // month 00
            "2026-05-00T12:00:00Z", // day 00
            "2026-04-15T24:00:00Z", // hour 24
            "2026-04-15T23:60:00Z", // minute 60
            "2026-04-15T23:59:60Z", // second 60
            "2026-04-15T12:00",     // short (<19 bytes)
            "2026-04-15 12:00:00Z", // space instead of 'T'
            "2026-04-15T12:00:0\u{00e9}Z", // non-ASCII in timestamp prefix
        ];
        for (idx, ts) in invalid_text_ts.iter().enumerate() {
            conn.execute(
                "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, project)
                 VALUES (?1, ?2, 'gemini', 'gemini-4-neon', 999, 99, 0, 0, 99, 'proxy', '/workspace/bad')",
                params![ts, format!("bad-txt-{idx}")],
            )
            .expect("insert invalid text ts");
        }
        // Non-TEXT timestamp values (Integer, Blob, Null) that might match or sit in table.
        conn.execute(
            "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source)
             VALUES (20260415, 'bad-int', 'gemini', 'gemini-4-neon', 999, 99, 0, 0, 99, 'proxy')",
            [],
        )
        .expect("insert int ts");
        conn.execute(
            "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source)
             VALUES (X'32303236', 'bad-blob', 'gemini', 'gemini-4-neon', 999, 99, 0, 0, 99, 'proxy')",
            [],
        )
        .expect("insert blob ts");
        conn.execute(
            "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source)
             VALUES (NULL, 'bad-null', 'gemini', 'gemini-4-neon', 999, 99, 0, 0, 99, 'proxy')",
            [],
        )
        .expect("insert null ts");
    }

    // All rows invalid in 30d window -> returns empty_at (empty buckets, zero totals, empty breakdowns).
    let now_may = parse_utc("2026-05-01T12:00:00Z");
    let empty_may =
        query_usage_summary_at(&bad_dir, UsageRange::Days30, now_may).expect("empty may");
    assert_eq!(
        empty_may,
        UsageSummary::empty_at(UsageRange::Days30, now_may)
    );
    assert!(empty_may.buckets.is_empty());

    // Also test 2026-02-01..2026-03-02 window (contains 2026-02-29 & 2026-02-30) and 2026-12..2027-01 (2026-13-01).
    let now_mar = parse_utc("2026-03-02T12:00:00Z");
    assert_eq!(
        query_usage_summary_at(&bad_dir, UsageRange::Days30, now_mar).expect("empty mar"),
        UsageSummary::empty_at(UsageRange::Days30, now_mar)
    );
    let now_jan = parse_utc("2027-01-05T12:00:00Z");
    assert_eq!(
        query_usage_summary_at(&bad_dir, UsageRange::Days30, now_jan).expect("empty jan"),
        UsageSummary::empty_at(UsageRange::Days30, now_jan)
    );
}

#[test]
fn schema_v3_and_v4_null_display_name_rounding_and_opencode_go_canonicalization() {
    let tmp = TempDir::new().expect("tempdir");
    let now = parse_utc("2026-05-15T18:00:00Z");

    // 1. Real v3 DB (has cache_write_tokens + model_display_name, lacks project column).
    let v3_dir = tmp.path().join("v3");
    fs::create_dir_all(&v3_dir).expect("mkdir v3");
    {
        let conn = Connection::open(v3_dir.join(USAGE_DB_FILENAME)).expect("open v3");
        conn.execute_batch(
            "PRAGMA user_version = 3;
             CREATE TABLE usage_events (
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
                 cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                 model_display_name TEXT
             );
             INSERT INTO usage_events (
                 timestamp_utc, request_id, provider, model, input_tokens, output_tokens,
                 cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens, model_display_name
             ) VALUES
                 ('2026-05-15T10:00:00Z', 'v3-1', 'opencode-go', 'ocgo-glm-5.4-high', 100, 10, 5, 1, 10, 'proxy', 20, 'GLM-5.4 Alpha'),
                 ('2026-05-15T10:01:00Z', 'v3-2', 'opencode-go', 'glm-5.4', 200, 20, 10, 2, 11, 'proxy', 30, 'GLM-5.4 Zeta'),
                 ('2026-05-15T10:02:00Z', 'v3-3', 'opencode-go', 'ocgo--glm-5.4~emax', 300, 30, 15, 3, 12, 'proxy', 40, NULL);",
        )
        .expect("seed v3");
    }
    let v3_sum = query_usage_summary_at(&v3_dir, UsageRange::Today, now).expect("query v3");
    assert_eq!(v3_sum.totals.requests, 3);
    assert_eq!(v3_sum.totals.cache_write_tokens, 90);
    assert_eq!(v3_sum.by_model.len(), 1);
    assert_eq!(v3_sum.by_model[0].key, "glm-5.4");
    // UTF-8 byte MAX('GLM-5.4 Alpha', 'GLM-5.4 Zeta', NULL) == 'GLM-5.4 Zeta'
    assert_eq!(
        v3_sum.by_model[0].model_display_name.as_deref(),
        Some("GLM-5.4 Zeta")
    );
    // (10 + 11 + 12) / 3 = 11
    assert_eq!(v3_sum.by_model[0].avg_latency_ms, 11);
    assert_eq!(v3_sum.by_provider.len(), 1);
    assert_eq!(v3_sum.by_provider[0].model_count, Some(1));
    assert_eq!(v3_sum.by_project.len(), 1);
    assert_eq!(v3_sum.by_project[0].key, "");
    assert_eq!(v3_sum.by_project[0].model_count, Some(1));
    assert_eq!(v3_sum.by_project_models.len(), 1);
    assert_eq!(v3_sum.by_project_models[0].model, "glm-5.4");

    // 2. v4 DB testing NULL tokens/latency, avg_f64_to_u64 half-up rounding, and UTF-8 MAX(model_display_name).
    let v4_dir = tmp.path().join("v4-nulls");
    fs::create_dir_all(&v4_dir).expect("mkdir v4");
    {
        let conn = Connection::open(v4_dir.join(USAGE_DB_FILENAME)).expect("open v4");
        conn.execute_batch(
            "PRAGMA user_version = 4;
             CREATE TABLE usage_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 timestamp_utc TEXT NOT NULL,
                 request_id TEXT NOT NULL UNIQUE,
                 provider TEXT NOT NULL,
                 model TEXT NOT NULL,
                 input_tokens INTEGER,
                 output_tokens INTEGER,
                 cached_tokens INTEGER,
                 reasoning_tokens INTEGER,
                 latency_ms INTEGER,
                 source TEXT NOT NULL,
                 cache_write_tokens INTEGER,
                 model_display_name TEXT,
                 project TEXT
             );
             INSERT INTO usage_events (
                 timestamp_utc, request_id, provider, model, input_tokens, output_tokens,
                 cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens, model_display_name, project
             ) VALUES
                 -- model A: latencies 10, 11, NULL -> avg 10.5 -> rounds to 11; NULL tokens -> 0
                 ('2026-05-15T10:00:00Z', 'r-a1', 'gemini', 'm-round-up', 100, NULL, NULL, NULL, 10, 'proxy', NULL, 'Model \u{00e9}', NULL),
                 ('2026-05-15T10:01:00Z', 'r-a2', 'gemini', 'm-round-up', NULL, 20, 5, 1, 11, 'proxy', 3, 'Model Z', NULL),
                 ('2026-05-15T10:02:00Z', 'r-a3', 'gemini', 'm-round-up', 50, 5, 0, 0, NULL, 'proxy', 0, NULL, ''),
                 -- model B: latencies 10, 10, 11 -> avg 10.333... -> rounds to 10
                 ('2026-05-15T10:03:00Z', 'r-b1', 'gemini', 'm-round-dn', 10, 1, 0, 0, 10, 'proxy', 0, NULL, '/workspace/p1'),
                 ('2026-05-15T10:04:00Z', 'r-b2', 'gemini', 'm-round-dn', 10, 1, 0, 0, 10, 'proxy', 0, NULL, '/workspace/p1'),
                 ('2026-05-15T10:05:00Z', 'r-b3', 'gemini', 'm-round-dn', 10, 1, 0, 0, 11, 'proxy', 0, NULL, '/workspace/p1');",
        )
        .expect("seed v4 nulls");
    }
    let v4_sum = query_usage_summary_at(&v4_dir, UsageRange::Today, now).expect("query v4");
    assert_eq!(v4_sum.totals.requests, 6);
    assert_eq!(v4_sum.totals.input_tokens, 180);
    assert_eq!(v4_sum.totals.output_tokens, 28);
    assert_eq!(v4_sum.totals.cached_tokens, 5);
    assert_eq!(v4_sum.totals.cache_write_tokens, 3);
    assert_eq!(v4_sum.by_model[0].key, "m-round-up");
    // UTF-8 byte order: 'Model \xc3\xa9' (0xc3 > 'Z' 0x5a) > 'Model Z'
    assert_eq!(
        v4_sum.by_model[0].model_display_name.as_deref(),
        Some("Model \u{00e9}")
    );
    assert_eq!(v4_sum.by_model[0].avg_latency_ms, 11);
    assert_eq!(v4_sum.by_model[1].key, "m-round-dn");
    assert_eq!(v4_sum.by_model[1].model_display_name, None);
    assert_eq!(v4_sum.by_model[1].avg_latency_ms, 10);
    // by_provider avg across (10, 11, 10, 10, 11) = 52 / 5 = 10.4 -> 10
    assert_eq!(v4_sum.by_provider[0].avg_latency_ms, 10);
    assert_eq!(v4_sum.by_project.len(), 2);
    assert_eq!(v4_sum.by_project[0].key, "");
    assert_eq!(v4_sum.by_project[0].avg_latency_ms, 11);
}

#[test]
fn breakdown_truncation_and_deterministic_tie_breaking() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink");
    let now = parse_utc("2026-05-15T18:00:00Z");

    let mut events = Vec::new();
    // 1. Seed 35 providers (> MAX_BREAKDOWN_PROVIDERS = 32), with tied top tokens/requests.
    for i in 0..35usize {
        let provider = format!("prov-{i:02}");
        let (input_per_req, reqs) = if i < 2 {
            // Ties on total input=100_000, requests=2 -> tie-break by provider ASC ('prov-00', 'prov-01')
            (50_000, 2)
        } else if i == 2 {
            // Same total input=100_000, fewer requests=1 -> ranks after prov-00 & prov-01
            (100_000, 1)
        } else {
            (1000 - i as u64, 1)
        };
        for r in 0..reqs {
            let mut ev = make_event(
                "2026-05-15T10:00:00Z",
                &format!("p-{i}-{r}"),
                &provider,
                "proxy",
                "model-a",
                input_per_req,
                0,
                10,
                0,
                50,
            );
            ev.project = Some(format!("/ws/proj-{i:02}"));
            events.push(ev);
        }
    }

    // 2. Seed enough distinct models (>64), projects (>64), and project_models (>512).
    // 70 projects x 8 models = 560 project_models, 70 projects, 70 models.
    // Keep gemini's total input_tokens below 100_000 so prov-00..02 stay top-3 providers.
    for p in 0..70usize {
        for m in 0..8usize {
            let model_idx = (p + m) % 70;
            let mut ev = make_event(
                "2026-05-15T11:00:00Z",
                &format!("pm-{p}-{m}"),
                "gemini",
                if m % 2 == 0 { "proxy" } else { "builtin" },
                &format!("mdl-{model_idx:02}"),
                10 + (70 - p) as u64,
                0,
                1,
                0,
                20,
            );
            ev.project = Some(format!("/ws/big-{p:02}"));
            events.push(ev);
        }
    }

    sink.record_batch_checked(&events, None)
        .expect("record batch");

    let summary = query_usage_summary_at(tmp.path(), UsageRange::Today, now).expect("summary");
    assert_eq!(summary.by_provider.len(), 32);
    assert_eq!(summary.by_provider[0].provider, "prov-00");
    assert_eq!(summary.by_provider[1].provider, "prov-01");
    assert_eq!(summary.by_provider[2].provider, "prov-02");
    assert_eq!(summary.by_provider[2].requests, 1);

    assert_eq!(summary.by_model.len(), 64);
    assert_eq!(summary.by_project.len(), 64);
    assert_eq!(summary.by_project_models.len(), 512);

    // Verify monotonic non-increasing sort keys across truncated outputs.
    for w in summary.by_model.windows(2) {
        let ord = w[1]
            .input_tokens
            .cmp(&w[0].input_tokens)
            .then_with(|| w[1].requests.cmp(&w[0].requests))
            .then_with(|| w[0].key.cmp(&w[1].key))
            .then_with(|| w[0].provider.cmp(&w[1].provider))
            .then_with(|| w[0].source.cmp(&w[1].source));
        assert!(
            ord.is_le(),
            "by_model out of order: {:?} vs {:?}",
            w[0],
            w[1]
        );
    }
    for w in summary.by_project.windows(2) {
        let a_tot = w[0].input_tokens.saturating_add(w[0].output_tokens);
        let b_tot = w[1].input_tokens.saturating_add(w[1].output_tokens);
        let ord = b_tot
            .cmp(&a_tot)
            .then_with(|| w[1].requests.cmp(&w[0].requests))
            .then_with(|| w[0].key.cmp(&w[1].key));
        assert!(
            ord.is_le(),
            "by_project out of order: {:?} vs {:?}",
            w[0],
            w[1]
        );
    }
    for w in summary.by_project_models.windows(2) {
        let a_tot = w[0].input_tokens.saturating_add(w[0].output_tokens);
        let b_tot = w[1].input_tokens.saturating_add(w[1].output_tokens);
        let ord = b_tot
            .cmp(&a_tot)
            .then_with(|| w[0].project.cmp(&w[1].project))
            .then_with(|| w[0].provider.cmp(&w[1].provider))
            .then_with(|| w[0].source.cmp(&w[1].source))
            .then_with(|| w[0].model.cmp(&w[1].model));
        assert!(
            ord.is_le(),
            "by_project_models out of order: {:?} vs {:?}",
            w[0],
            w[1]
        );
    }
}

#[test]
fn unexpected_sqlite_column_types_fail_closed_with_usage_database_error() {
    let now = parse_utc("2026-05-15T12:00:00Z");

    // Table without strict column affinity/NOT NULL constraints to inject mismatched dynamic types.
    let ddl = "PRAGMA user_version = 4;
        CREATE TABLE usage_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp_utc TEXT NOT NULL,
            request_id TEXT NOT NULL UNIQUE,
            provider BLOB,
            model BLOB,
            input_tokens BLOB,
            output_tokens BLOB,
            cached_tokens BLOB,
            reasoning_tokens BLOB,
            latency_ms BLOB,
            source BLOB,
            cache_write_tokens BLOB,
            model_display_name BLOB,
            project BLOB
        );";

    let bad_rows = [
        // Numeric columns holding TEXT / REAL / BLOB must fail closed (never coerce to 0).
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens)
         VALUES ('2026-05-15T10:00:00Z', 'bad-in-text', 'gemini', 'm', 'not-a-num', 0, 0, 0, 10, 'proxy', 0)",
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens)
         VALUES ('2026-05-15T10:00:00Z', 'bad-lat-real', 'gemini', 'm', 10, 0, 0, 0, 12.5, 'proxy', 0)",
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens)
         VALUES ('2026-05-15T10:00:00Z', 'bad-cw-blob', 'gemini', 'm', 10, 0, 0, 0, 10, 'proxy', X'0102')",
        // Required NOT NULL text columns (provider, model, source) holding INTEGER or NULL.
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens)
         VALUES ('2026-05-15T10:00:00Z', 'bad-prov-int', 123, 'm', 10, 0, 0, 0, 10, 'proxy', 0)",
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens)
         VALUES ('2026-05-15T10:00:00Z', 'bad-model-null', 'gemini', NULL, 10, 0, 0, 0, 10, 'proxy', 0)",
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens)
         VALUES ('2026-05-15T10:00:00Z', 'bad-src-blob', 'gemini', 'm', 10, 0, 0, 0, 10, X'deadbeef', 0)",
        // Optional text columns (model_display_name, project) holding INTEGER or BLOB.
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens, model_display_name)
         VALUES ('2026-05-15T10:00:00Z', 'bad-disp-int', 'gemini', 'm', 10, 0, 0, 0, 10, 'proxy', 0, 42)",
        "INSERT INTO usage_events (timestamp_utc, request_id, provider, model, input_tokens, output_tokens, cached_tokens, reasoning_tokens, latency_ms, source, cache_write_tokens, project)
         VALUES ('2026-05-15T10:00:00Z', 'bad-proj-blob', 'gemini', 'm', 10, 0, 0, 0, 10, 'proxy', 0, X'cafe')",
    ];

    for (idx, insert_sql) in bad_rows.iter().enumerate() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join(format!("case-{idx}"));
        fs::create_dir_all(&dir).expect("mkdir");
        let conn = Connection::open(dir.join(USAGE_DB_FILENAME)).expect("open");
        conn.execute_batch(ddl).expect("ddl");
        conn.execute(insert_sql, []).expect("insert bad row");
        drop(conn);

        let err = query_usage_summary_at(&dir, UsageRange::Today, now)
            .expect_err("mismatched column type must fail closed");
        assert!(
            matches!(err, CoreError::UsageDatabase { .. }),
            "case {idx} ({insert_sql}) returned unexpected error: {err:?}"
        );
    }
}

#[test]
fn query_usage_summary_with_projects_and_summaries_attributes_via_conv_and_root_when_v2_or_higher()
{
    let tmp = TempDir::new().expect("tempdir");
    let now = parse_utc("2026-05-15T18:00:00Z");

    // 1. v4 DB: unattributed row (conversation_id), sub-agent row (root_conversation_id),
    // raw-path row upgraded to agy:, existing agy: preserved, and unmapped row kept raw.
    let v4_dir = tmp.path().join("v4");
    let sink = SqliteUsageSink::new(&v4_dir).expect("sink");

    let mut ev_conv = make_event(
        "2026-05-15T10:00:00Z",
        "req-conv",
        "gemini",
        "proxy",
        "m1",
        100,
        0,
        10,
        0,
        20,
    );
    ev_conv.conversation_id = Some("conv_cli_main".to_string());
    ev_conv.project = None;

    let mut ev_root = make_event(
        "2026-05-15T10:01:00Z",
        "req-root",
        "gemini",
        "proxy",
        "m1",
        200,
        0,
        20,
        0,
        30,
    );
    ev_root.conversation_id = Some("conv_cli_sub".to_string());
    ev_root.root_conversation_id = Some("conv_cli_main".to_string());
    ev_root.project = Some("/workspace/cli-repo".to_string());

    let mut ev_keep = make_event(
        "2026-05-15T10:02:00Z",
        "req-keep",
        "gemini",
        "proxy",
        "m1",
        50,
        0,
        5,
        0,
        10,
    );
    ev_keep.conversation_id = Some("conv_cli_main".to_string());
    ev_keep.project = Some("agy:proj-explicit".to_string());

    let mut ev_other = make_event(
        "2026-05-15T10:03:00Z",
        "req-other",
        "gemini",
        "proxy",
        "m1",
        25,
        0,
        5,
        0,
        10,
    );
    ev_other.conversation_id = Some("conv_unmapped".to_string());
    ev_other.project = Some("/workspace/unmapped".to_string());

    sink.record_batch_checked(&[ev_conv, ev_root, ev_keep, ev_other], None)
        .expect("record v4");

    let projects_dir = tmp.path().join("projects");
    fs::create_dir_all(&projects_dir).expect("mkdir projects");
    fs::write(
        projects_dir.join("proj-cli-app.json"),
        r#"{"id":"proj-cli-app","name":"CLI App"}"#,
    )
    .expect("write project json");

    let summaries_cli = tmp.path().join("cli_summaries.db");
    {
        let conn = Connection::open(&summaries_cli).expect("open cli summaries");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, project_id TEXT NOT NULL);
             INSERT INTO conversation_summaries VALUES ('conv_cli_main', 'proj-cli-app');",
        )
        .expect("seed cli summaries");
    }

    let summary = super::query_usage_summary_with_projects_and_summaries(
        &v4_dir,
        UsageRange::Today,
        now,
        Some(&projects_dir),
        std::slice::from_ref(&summaries_cli),
    )
    .expect("query with summaries");

    let find_proj = |key: &str| {
        summary
            .by_project
            .iter()
            .find(|r| r.key == key)
            .expect("missing project row")
    };
    let cli_row = find_proj("agy:proj-cli-app");
    assert_eq!(cli_row.requests, 2);
    assert_eq!(cli_row.input_tokens, 300);
    assert_eq!(cli_row.project_display_name.as_deref(), Some("CLI App"));
    assert_eq!(find_proj("agy:proj-explicit").requests, 1);
    assert_eq!(find_proj("/workspace/unmapped").requests, 1);
    assert!(
        summary
            .by_project
            .iter()
            .all(|r| r.key != "/workspace/cli-repo")
    );
    assert!(
        summary
            .by_project_models
            .iter()
            .any(|pm| pm.project == "agy:proj-cli-app" && pm.input_tokens == 300)
    );

    // 2. v1 DB (< schema_version 2) has no conversation_id / root_conversation_id columns and skips summaries DBs.
    let v1_dir = tmp.path().join("v1");
    fs::create_dir_all(&v1_dir).expect("mkdir v1");
    {
        let conn = Connection::open(v1_dir.join(USAGE_DB_FILENAME)).expect("open v1");
        conn.execute_batch(
            "PRAGMA user_version = 1;
             CREATE TABLE usage_events (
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
                 timestamp_utc, request_id, provider, model, input_tokens, output_tokens,
                 cached_tokens, reasoning_tokens, latency_ms, source
             ) VALUES ('2026-05-15T10:00:00Z', 'v1-1', 'gemini', 'm1', 100, 10, 0, 0, 10, 'proxy');",
        )
        .expect("seed v1");
    }
    let v1_sum = super::query_usage_summary_with_projects_and_summaries(
        &v1_dir,
        UsageRange::Today,
        now,
        Some(&projects_dir),
        &[summaries_cli],
    )
    .expect("v1 query succeeds without conversation_id columns");
    assert_eq!(v1_sum.totals.requests, 1);
    assert_eq!(v1_sum.by_project.len(), 1);
    assert_eq!(v1_sum.by_project[0].key, "");
}
