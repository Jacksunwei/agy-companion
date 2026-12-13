use std::path::PathBuf;

use tempfile::TempDir;

use super::*;
use crate::usage::{SqliteUsageSink, TelemetrySource, UsageEvent};

const ROOT: &str = "00000000-0000-0000-0000-000000000001";
const CHILD: &str = "00000000-0000-0000-0000-000000000002";
const GRANDCHILD: &str = "00000000-0000-0000-0000-000000000003";
const UNRELATED: &str = "00000000-0000-0000-0000-000000000004";
const MODEL: &str = "deepseek-v4.1-flash:1017";

fn parse_utc(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts)
        .expect("valid rfc3339")
        .with_timezone(&Utc)
}

#[allow(clippy::too_many_arguments)]
fn make_event(
    request_id: &str,
    model: &str,
    conversation_id: Option<&str>,
    root_conversation_id: Option<&str>,
    parent_conversation_id: Option<&str>,
    input: u64,
    cached: u64,
    output: u64,
    reasoning: u64,
) -> UsageEvent {
    UsageEvent {
        timestamp_utc: "2026-05-15T10:00:00Z".to_string(),
        request_id: request_id.to_string(),
        provider: "ollama".to_string(),
        model: model.to_string(),
        input_tokens: input,
        output_tokens: output,
        cached_tokens: cached,
        reasoning_tokens: reasoning,
        latency_ms: 1_000,
        source: "proxy".to_string(),
        response_id: None,
        conversation_id: conversation_id.map(str::to_string),
        root_conversation_id: root_conversation_id.map(str::to_string),
        parent_conversation_id: parent_conversation_id.map(str::to_string),
        cache_write_tokens: 0,
        ttft_ms: None,
        model_display_name: None,
        telemetry_source: TelemetrySource::Proxy,
        cascade_step_index: None,
        project: None,
    }
}

fn usage_dir(tmp: &TempDir) -> PathBuf {
    tmp.path().join("usage")
}

fn record(sink: &SqliteUsageSink, event: UsageEvent) {
    sink.record_checked(&event).expect("record usage event");
}

fn query(dir: &Path, conversation_id: &str) -> SessionUsage {
    query_session_usage_at(dir, conversation_id, parse_utc("2026-05-15T12:00:00Z"))
        .expect("query session usage")
}

fn assert_totals_match_rows(usage: &SessionUsage) {
    let requests: u64 = usage.by_model.iter().map(|row| row.requests).sum();
    let input: u64 = usage.by_model.iter().map(|row| row.input_tokens).sum();
    let cached: u64 = usage.by_model.iter().map(|row| row.cached_tokens).sum();
    let cache_write: u64 = usage
        .by_model
        .iter()
        .map(|row| row.cache_write_tokens)
        .sum();
    let output: u64 = usage.by_model.iter().map(|row| row.output_tokens).sum();
    let reasoning: u64 = usage.by_model.iter().map(|row| row.reasoning_tokens).sum();
    assert_eq!(
        usage.totals.requests, requests,
        "requests: totals vs Σ rows"
    );
    assert_eq!(usage.totals.input, input, "input: totals vs Σ rows");
    assert_eq!(usage.totals.cached, cached, "cached: totals vs Σ rows");
    assert_eq!(
        usage.totals.cache_write, cache_write,
        "cache_write: totals vs Σ rows"
    );
    assert_eq!(usage.totals.output, output, "output: totals vs Σ rows");
    assert_eq!(
        usage.totals.reasoning, reasoning,
        "reasoning: totals vs Σ rows"
    );
}

#[test]
fn missing_log_is_no_calls_and_creates_nothing() {
    let tmp = TempDir::new().expect("tempdir");
    let missing_dir = tmp.path().join("does-not-exist");

    // A fresh install has no log: that is "no calls yet", not "unavailable".
    let usage = query(&missing_dir, ROOT);
    assert_eq!(
        usage.scope.as_ref().map(|s| s.conversation_id.as_str()),
        Some(ROOT)
    );
    assert_eq!(usage.totals, SessionUsageTotals::default());
    assert!(usage.by_model.is_empty());
    assert!(!missing_dir.exists(), "must not create the usage dir");

    let empty_dir = tmp.path().join("empty");
    std::fs::create_dir_all(&empty_dir).expect("mkdir");
    let usage = query(&empty_dir, ROOT);
    assert_eq!(usage.totals.requests, 0);
    assert!(
        !empty_dir.join(USAGE_DB_FILENAME).exists(),
        "must not create usage.db"
    );
}

#[test]
fn invalid_conversation_id_is_not_bound_to_sql() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
    record(
        &sink,
        make_event("req-1", MODEL, Some(ROOT), Some(ROOT), None, 10, 0, 1, 0),
    );

    // `'` and over-long ids cannot reach the query.
    for id in ["", "short", "bad'id", &"x".repeat(65)] {
        assert_eq!(query(&usage_dir(&tmp), id).scope, None);
    }
    assert_eq!(query(&usage_dir(&tmp), ROOT).totals.requests, 1);
}

#[test]
fn includes_depth_two_descendant_whose_root_fell_back_to_its_parent() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    // Root rows.
    record(
        &sink,
        make_event(
            "req-root-1",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            None,
            1_000,
            900,
            100,
            0,
        ),
    );
    record(
        &sink,
        make_event(
            "req-root-2",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            None,
            1_000,
            900,
            100,
            0,
        ),
    );
    // Direct child, correctly stamped with the session root.
    record(
        &sink,
        make_event(
            "req-child",
            MODEL,
            Some(CHILD),
            Some(ROOT),
            Some(ROOT),
            2_000,
            1_900,
            200,
            0,
        ),
    );
    // Depth-2 child whose `root_conversation_id` fell back to its *direct parent*.
    // A `WHERE root_conversation_id = ?` query drops this row; the parent walk keeps it.
    record(
        &sink,
        make_event(
            "req-grandchild",
            MODEL,
            Some(GRANDCHILD),
            Some(CHILD),
            Some(CHILD),
            4_000,
            3_900,
            400,
            0,
        ),
    );

    let usage = query(&usage_dir(&tmp), ROOT);
    let scope = usage.scope.as_ref().expect("scope");
    assert_eq!(scope.conversation_id.as_str(), ROOT);
    assert_eq!(scope.root_conversation_id.as_str(), ROOT);
    assert!(!scope.is_subagent);
    assert_eq!(scope.conversation_count, 3, "root + child + grandchild");
    assert!(
        scope.since_utc.is_none(),
        "session totals are never windowed"
    );

    assert_eq!(usage.totals.requests, 4);
    assert_eq!(usage.totals.input, 8_000);
    assert_eq!(usage.totals.cached, 7_600);
    assert_eq!(usage.totals.output, 800);
    assert_eq!(usage.by_model.len(), 1, "one model, one folded row");
    let row = &usage.by_model[0];
    assert_eq!(row.requests, 4);
    assert_eq!(row.input_tokens, 8_000);
    // Root rows are the "main" slice; child + grandchild are the sub-agent slice.
    let sub = row.subagent.as_ref().expect("subagent slice");
    assert_eq!(sub.requests, 2);
    assert_eq!(sub.input_tokens, 6_000);
    assert_eq!(sub.output_tokens, 600);
    assert_totals_match_rows(&usage);
}

#[test]
fn nested_focus_scopes_to_its_own_subtree_and_reports_the_true_root() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
    record(
        &sink,
        make_event(
            "req-root",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            None,
            1_000,
            0,
            10,
            0,
        ),
    );
    // `root_conversation_id` records the direct parent, not the session root.
    record(
        &sink,
        make_event(
            "req-child",
            MODEL,
            Some(CHILD),
            Some(ROOT),
            Some(ROOT),
            2_000,
            0,
            20,
            0,
        ),
    );
    record(
        &sink,
        make_event(
            "req-grandchild",
            MODEL,
            Some(GRANDCHILD),
            Some(CHILD),
            Some(CHILD),
            4_000,
            0,
            40,
            0,
        ),
    );

    let usage = query(&usage_dir(&tmp), GRANDCHILD);
    let scope = usage.scope.as_ref().expect("scope");
    assert_eq!(scope.conversation_id.as_str(), GRANDCHILD);
    assert_eq!(
        scope.root_conversation_id.as_str(),
        ROOT,
        "root resolved by walking parents, not by trusting root_conversation_id"
    );
    assert!(scope.is_subagent);
    assert_eq!(
        scope.conversation_count, 1,
        "a leaf focus has no descendants"
    );
    assert_eq!(usage.totals.requests, 1);
    assert_eq!(usage.totals.input, 4_000);
    assert!(
        usage.by_model[0].subagent.is_none(),
        "the sub-agent slice is `calls below the focus`; the focus's own calls are its main slice"
    );
}

#[test]
fn excludes_unrelated_conversation_sharing_the_log() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
    record(
        &sink,
        make_event(
            "req-root",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            None,
            1_000,
            0,
            10,
            0,
        ),
    );
    // Another session entirely: no parent, its own root.
    record(
        &sink,
        make_event(
            "req-other",
            MODEL,
            Some(UNRELATED),
            Some(UNRELATED),
            None,
            9_000,
            0,
            90,
            0,
        ),
    );

    let usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(usage.scope.as_ref().expect("scope").conversation_count, 1);
    assert_eq!(usage.totals.requests, 1);
    assert_eq!(usage.totals.input, 1_000);
    assert_totals_match_rows(&usage);
}

#[test]
fn reconciled_proxy_and_ls_pair_counts_once() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    // Proxy saw the call but had no conversation attribution.
    let mut proxy = make_event("req-proxy", MODEL, None, None, None, 1_000, 900, 100, 0);
    proxy.response_id = Some("resp-shared-1".to_string());
    record(&sink, proxy);

    // The LS collector later reconciles the same response id and stamps the tree.
    let mut ls = make_event(
        "req-ls",
        MODEL,
        Some(CHILD),
        Some(ROOT),
        Some(ROOT),
        1_000,
        900,
        100,
        0,
    );
    ls.response_id = Some("resp-shared-1".to_string());
    ls.source = "ls".to_string();
    ls.telemetry_source = TelemetrySource::Ls;
    record(&sink, ls);

    let usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(usage.totals.requests, 1, "one call, one row");
    assert_eq!(usage.totals.input, 1_000);
    assert_eq!(usage.totals.output, 100);
    assert_eq!(usage.scope.as_ref().expect("scope").conversation_count, 2);
    assert_totals_match_rows(&usage);
}

#[test]
fn totals_equal_the_sum_of_by_model_rows_across_models_and_subagents() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    record(
        &sink,
        make_event(
            "req-root-a",
            "model-a",
            Some(ROOT),
            Some(ROOT),
            None,
            1_000,
            500,
            100,
            10,
        ),
    );
    record(
        &sink,
        make_event(
            "req-root-b",
            "model-b",
            Some(ROOT),
            Some(ROOT),
            None,
            2_000,
            1_000,
            200,
            20,
        ),
    );
    // Sub-agent only ever used model-b, plus model-c that the root never touched.
    record(
        &sink,
        make_event(
            "req-sub-b",
            "model-b",
            Some(CHILD),
            Some(ROOT),
            Some(ROOT),
            4_000,
            3_000,
            400,
            40,
        ),
    );
    record(
        &sink,
        make_event(
            "req-sub-c",
            "model-c",
            Some(GRANDCHILD),
            Some(CHILD),
            Some(CHILD),
            8_000,
            7_000,
            800,
            80,
        ),
    );

    let usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(usage.totals.requests, 4);
    assert_eq!(usage.totals.input, 15_000);
    assert_eq!(usage.totals.cached, 11_500);
    assert_eq!(usage.totals.output, 1_500);
    assert_eq!(usage.totals.reasoning, 150);
    assert_totals_match_rows(&usage);

    // Rows are ordered by input tokens, descending.
    let models: Vec<&str> = usage
        .by_model
        .iter()
        .map(|row| row.model.as_str())
        .collect();
    assert_eq!(models, vec!["model-c", "model-b", "model-a"]);

    let model_b = usage
        .by_model
        .iter()
        .find(|row| row.model == "model-b")
        .expect("model-b row");
    assert_eq!(model_b.requests, 2);
    assert_eq!(model_b.input_tokens, 6_000);
    let sub = model_b.subagent.as_ref().expect("model-b subagent slice");
    assert_eq!(sub.requests, 1);
    assert_eq!(sub.input_tokens, 4_000);

    let model_c = usage
        .by_model
        .iter()
        .find(|row| row.model == "model-c")
        .expect("model-c row");
    assert_eq!(model_c.requests, 1);
    assert_eq!(
        model_c.subagent.as_ref().map(|sub| sub.requests),
        Some(1),
        "sub-agent-only model carries its whole row on the sub-agent slice"
    );

    let model_a = usage
        .by_model
        .iter()
        .find(|row| row.model == "model-a")
        .expect("model-a row");
    assert!(
        model_a.subagent.is_none(),
        "root-only row has no sub-agent slice"
    );

    let expected_ratio = 11_500.0 / 15_000.0;
    assert!(
        (usage.totals.cache_hit_ratio - expected_ratio).abs() < f64::EPSILON,
        "cache hit ratio = cached / input"
    );
}

#[test]
fn cache_hit_ratio_is_clamped_and_zero_input_is_safe() {
    assert_eq!(cache_hit_ratio(0, 0), 0.0);
    assert_eq!(cache_hit_ratio(0, 500), 0.0);
    assert_eq!(cache_hit_ratio(1_000, 250), 0.25);
    assert_eq!(
        cache_hit_ratio(1_000, 5_000),
        1.0,
        "cached > input is clamped, matching the pricing rule"
    );
}

#[test]
fn unknown_conversation_reports_zero_totals_rather_than_failing() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
    record(
        &sink,
        make_event(
            "req-other",
            MODEL,
            Some(UNRELATED),
            Some(UNRELATED),
            None,
            5,
            0,
            1,
            0,
        ),
    );

    let usage = query(&usage_dir(&tmp), ROOT);
    let scope = usage.scope.as_ref().expect("scope");
    assert_eq!(scope.conversation_count, 0);
    assert_eq!(usage.totals, SessionUsageTotals::default());
    assert!(usage.by_model.is_empty());
}

#[test]
fn subagent_focus_sees_only_its_own_subtree() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    record(
        &sink,
        make_event(
            "req-root",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            None,
            1_000,
            0,
            10,
            0,
        ),
    );
    record(
        &sink,
        make_event(
            "req-child",
            MODEL,
            Some(CHILD),
            Some(ROOT),
            Some(ROOT),
            2_000,
            0,
            20,
            0,
        ),
    );
    record(
        &sink,
        make_event(
            "req-sibling",
            MODEL,
            Some(UNRELATED),
            Some(ROOT),
            Some(ROOT),
            8_000,
            0,
            80,
            0,
        ),
    );

    // A sub-agent focus is its own subtree: the parent conversation and the sibling
    // sub-agent never leak into it, whichever way the session is labelled.
    let usage = query(&usage_dir(&tmp), CHILD);
    let scope = usage.scope.as_ref().expect("scope");
    assert_eq!(scope.root_conversation_id.as_str(), ROOT);
    assert!(scope.is_subagent);
    assert_eq!(scope.conversation_count, 1);
    assert_eq!(usage.totals.requests, 1);
    assert_eq!(usage.totals.input, 2_000);
    assert_totals_match_rows(&usage);

    // The session-root scope reaches all three by parent edges, exactly once each.
    let root_usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(
        root_usage.scope.as_ref().expect("scope").conversation_count,
        3
    );
    assert_eq!(root_usage.totals.requests, 3);
    assert_eq!(root_usage.totals.input, 11_000);
    assert_totals_match_rows(&root_usage);
}

#[test]
fn excludes_rows_that_carry_no_conversation_id() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    record(
        &sink,
        make_event(
            "req-root",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            None,
            1_000,
            0,
            10,
            0,
        ),
    );
    // A proxy row before reconciliation: it names the session by root but has no
    // conversation id, so the parent walk cannot place it. It must be excluded rather
    // than counted, and above all not silently classified as a sub-agent.
    record(
        &sink,
        make_event(
            "req-unattributed",
            MODEL,
            None,
            Some(ROOT),
            None,
            9_000,
            0,
            90,
            0,
        ),
    );

    let usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(usage.totals.requests, 1, "unattributed row is out of scope");
    assert_eq!(usage.totals.input, 1_000);
    assert_eq!(usage.scope.as_ref().expect("scope").conversation_count, 1);
    let row = &usage.by_model[0];
    assert_eq!(row.requests, 1);
    assert!(
        row.subagent.is_none(),
        "an in-scope row can no longer be a NULL-conversation row, so nothing              out-of-scope may appear on the sub-agent slice"
    );
    assert_totals_match_rows(&usage);
}

#[test]
fn cyclic_parent_pointers_terminate_and_count_each_conversation_once() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    // A -> B -> A: `UNION` dedups on cid, so the walk stops instead of looping.
    record(
        &sink,
        make_event(
            "req-a",
            MODEL,
            Some(ROOT),
            Some(ROOT),
            Some(CHILD),
            1_000,
            0,
            10,
            0,
        ),
    );
    record(
        &sink,
        make_event(
            "req-b",
            MODEL,
            Some(CHILD),
            Some(ROOT),
            Some(ROOT),
            2_000,
            0,
            20,
            0,
        ),
    );

    let usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(usage.scope.as_ref().expect("scope").conversation_count, 2);
    assert_eq!(usage.totals.requests, 2);
    assert_eq!(usage.totals.input, 3_000);
    assert_totals_match_rows(&usage);
}

fn explain_plan(conn: &Connection, sql: &str, conversation_id: &str) -> String {
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("prepare explain");
    let details: Vec<String> = stmt
        .query_map(params![conversation_id], |row| row.get::<_, String>(3))
        .expect("explain")
        .map(|row| row.expect("plan row"))
        .collect();
    details.join("\n")
}

#[test]
fn both_statements_plan_through_the_parent_conversation_index() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
    // The read-write open creates `idx_usage_events_parent_conv`; without it SQLite
    // silently substitutes an AUTOMATIC PARTIAL COVERING INDEX and this test would
    // assert the wrong plan.
    record(
        &sink,
        make_event(
            "req-child",
            MODEL,
            Some(CHILD),
            Some(ROOT),
            Some(ROOT),
            1_000,
            0,
            10,
            0,
        ),
    );

    let conn = Connection::open(usage_dir(&tmp).join(USAGE_DB_FILENAME)).expect("open db");
    let statements = [
        (
            "tree size",
            format!("{SESSION_TREE_CTE} SELECT COUNT(*) FROM tree"),
        ),
        ("by_model", by_model_sql(true)),
    ];
    for (label, sql) in statements {
        let plan = explain_plan(&conn, &sql, ROOT);
        assert!(
            plan.contains("idx_usage_events_parent_conv"),
            "{label} must plan through the session-tree index. Without it SQLite builds\n\
             an AUTOMATIC PARTIAL COVERING INDEX per query and a lost index stays\n\
             invisible. Plan was:\n{plan}"
        );
        assert!(
            !plan.contains("SCAN usage_events"),
            "{label} must never scan the whole log: cost would then track DB size\n\
             instead of session size. Plan was:\n{plan}"
        );
    }
}

#[test]
fn last_persisted_at_is_the_newest_row_in_scope() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    let mut oldest = make_event("req-root", MODEL, Some(ROOT), Some(ROOT), None, 1, 0, 1, 0);
    oldest.timestamp_utc = "2026-05-15T09:00:00Z".to_string();
    record(&sink, oldest);
    let mut newest = make_event(
        "req-child",
        MODEL,
        Some(CHILD),
        Some(ROOT),
        Some(ROOT),
        1,
        0,
        1,
        0,
    );
    newest.timestamp_utc = "2026-05-15T11:30:00Z".to_string();
    record(&sink, newest);
    // Outside the scope, and newer than anything in it: must not win.
    let mut other = make_event(
        "req-other",
        MODEL,
        Some(UNRELATED),
        Some(UNRELATED),
        None,
        1,
        0,
        1,
        0,
    );
    other.timestamp_utc = "2026-05-15T23:00:00Z".to_string();
    record(&sink, other);

    let usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(
        usage.last_persisted_at_utc.as_deref(),
        Some("2026-05-15T11:30:00Z"),
        "freshness is per scope, not per log"
    );
}

#[test]
fn a_missing_log_and_an_empty_one_both_report_no_calls() {
    let tmp = TempDir::new().expect("tempdir");

    // Missing log: a readable answer with nothing in it, not an outage.
    let missing = query(&tmp.path().join("missing"), ROOT);
    assert_eq!(missing.totals.requests, 0);
    assert!(missing.clone().into_available().is_some());

    // Readable log, conversation never seen: a real zero, not an unavailable log.
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");
    record(
        &sink,
        make_event(
            "req-other",
            MODEL,
            Some(UNRELATED),
            Some(UNRELATED),
            None,
            5,
            0,
            1,
            0,
        ),
    );
    let empty_scope = query(&usage_dir(&tmp), ROOT);
    let available = empty_scope.clone().into_available().expect("available");
    assert_eq!(available.totals.requests, 0);
    assert_eq!(empty_scope.scope.expect("scope").conversation_count, 0);
}

#[test]
fn sums_more_than_four_hundred_descendants() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    let mut events = vec![make_event(
        "req-root",
        MODEL,
        Some(ROOT),
        Some(ROOT),
        None,
        10,
        5,
        1,
        0,
    )];
    for index in 0..420u32 {
        events.push(make_event(
            &format!("req-child-{index}"),
            MODEL,
            Some(&format!("child-{index:04}-conversation")),
            Some(ROOT),
            Some(ROOT),
            1_000,
            900,
            100,
            0,
        ));
    }
    sink.record_batch_checked(&events, None).expect("seed");

    let usage = query(&usage_dir(&tmp), ROOT);
    let scope = usage.scope.as_ref().expect("scope");
    assert_eq!(scope.conversation_count, 421);
    assert_eq!(usage.totals.requests, 421);
    assert_eq!(usage.totals.input, 420_000 + 10);
    assert_eq!(usage.totals.output, 42_000 + 1);
    assert_totals_match_rows(&usage);
}

#[test]
fn sums_cache_write_tokens_across_root_and_subagent_and_omits_zero_from_json() {
    let tmp = TempDir::new().expect("tempdir");
    let sink = SqliteUsageSink::new(usage_dir(&tmp)).expect("sink");

    let zero_totals_json =
        serde_json::to_value(SessionUsageTotals::default()).expect("serialize zero totals");
    assert!(
        zero_totals_json.get("cache_write").is_none(),
        "zero cache_write must be omitted for golden JSON compatibility"
    );

    let root_ev = make_event(
        "req-cw-root",
        "claude-haiku-5-5",
        Some(ROOT),
        Some(ROOT),
        None,
        6_003,
        0,
        79,
        20,
    )
    .with_cache_write_tokens(5_983);
    let child_ev = make_event(
        "req-cw-child",
        "claude-haiku-5-5",
        Some(CHILD),
        Some(ROOT),
        Some(ROOT),
        2_000,
        1_000,
        50,
        10,
    )
    .with_cache_write_tokens(500);
    record(&sink, root_ev);
    record(&sink, child_ev);

    let usage = query(&usage_dir(&tmp), ROOT);
    assert_eq!(usage.totals.cache_write, 6_483);
    assert_eq!(usage.by_model.len(), 1);
    assert_eq!(usage.by_model[0].cache_write_tokens, 6_483);
    assert_eq!(
        usage.by_model[0]
            .subagent
            .as_ref()
            .map(|s| s.cache_write_tokens),
        Some(500)
    );
    assert_totals_match_rows(&usage);

    let totals_json = serde_json::to_value(&usage.totals).expect("serialize totals");
    assert_eq!(totals_json["cache_write"], 6_483);
    let roundtrip: SessionUsageTotals =
        serde_json::from_value(totals_json).expect("roundtrip totals");
    assert_eq!(roundtrip, usage.totals);
}

#[test]
fn legacy_v2_preserves_cache_write_tokens_and_v1_falls_back_to_zero() {
    let tmp = TempDir::new().expect("tempdir");

    // Real legacy v2 database (cache_write_tokens was added in MIGRATE_V1_TO_V2_DDL).
    let v2_dir = tmp.path().join("v2");
    std::fs::create_dir_all(&v2_dir).unwrap();
    let v2_db = v2_dir.join(USAGE_DB_FILENAME);
    let conn_v2 = Connection::open(&v2_db).unwrap();
    conn_v2
        .execute_batch(&format!(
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
                 cached_tokens, reasoning_tokens, latency_ms, source,
                 conversation_id, root_conversation_id, parent_conversation_id, cache_write_tokens
             ) VALUES (
                 'req-v2-root', '2026-05-15T10:00:00Z', 'opencode-go', 'claude-haiku-5-5',
                 600, 70, 0, 10, 100, 'proxy', '{ROOT}', '{ROOT}', NULL, 420
             ), (
                 'req-v2-child', '2026-05-15T10:01:00Z', 'opencode-go', 'claude-haiku-5-5',
                 300, 30, 100, 5, 80, 'proxy', '{CHILD}', '{ROOT}', '{ROOT}', 80
             );"
        ))
        .unwrap();
    drop(conn_v2);

    let v2_usage = query(&v2_dir, ROOT);
    assert_eq!(v2_usage.totals.requests, 2);
    assert_eq!(v2_usage.totals.cache_write, 500);
    assert_eq!(v2_usage.by_model[0].cache_write_tokens, 500);
    assert_eq!(
        v2_usage.by_model[0]
            .subagent
            .as_ref()
            .map(|s| s.cache_write_tokens),
        Some(80)
    );
    assert_totals_match_rows(&v2_usage);

    // Real legacy v1 database (pre-conversation & pre-cache_write_tokens) returns 0 cleanly.
    let v1_dir = tmp.path().join("v1");
    std::fs::create_dir_all(&v1_dir).unwrap();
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

    let v1_usage = query(&v1_dir, ROOT);
    assert_eq!(v1_usage.totals.requests, 0);
    assert_eq!(v1_usage.totals.cache_write, 0);
    assert!(v1_usage.by_model.is_empty());
}
