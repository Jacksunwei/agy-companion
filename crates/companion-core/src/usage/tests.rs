use std::path::PathBuf;

use super::*;
use crate::config::CoreError;

#[test]
fn parses_gemini_usage_metadata_with_cached_and_thoughts() {
    let payload = br#"{
        "candidates": [{"content": {"parts": [{"text": "hello"}]}}],
        "usageMetadata": {
            "promptTokenCount": 1200,
            "candidatesTokenCount": 350,
            "cachedContentTokenCount": 900,
            "thoughtsTokenCount": 120,
            "totalTokenCount": 1670,
            "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 1200}],
            "serviceTier": "STANDARD"
        }
    }"#;

    let parsed = GeminiUsageMetadata::parse_from_json(payload).expect("parsed usageMetadata");
    assert_eq!(parsed.prompt_token_count, 1200);
    assert_eq!(parsed.candidates_token_count, 350);
    assert_eq!(parsed.cached_content_token_count, 900);
    assert_eq!(parsed.thoughts_token_count, 120);
}

#[test]
fn parses_usage_from_array_handles_missing_and_null_fields() {
    let array_payload = br#"[
        {"candidates": [{"content": {"parts": [{"text": "part1"}]}}], "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 10}},
        {"candidates": [{"content": {"parts": [{"text": "part2"}]}}], "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 42, "cachedContentTokenCount": null, "thoughtsTokenCount": null}}
    ]"#;
    let parsed = GeminiUsageMetadata::parse_from_json(array_payload).expect("array usage");
    assert_eq!(parsed.prompt_token_count, 100);
    assert_eq!(parsed.candidates_token_count, 42);
    assert_eq!(parsed.cached_content_token_count, 0);
    assert_eq!(parsed.thoughts_token_count, 0);

    let partial = br#"{"usageMetadata": {"promptTokenCount": 50}}"#;
    let parsed_partial = GeminiUsageMetadata::parse_from_json(partial).expect("partial usage");
    assert_eq!(parsed_partial.prompt_token_count, 50);
    assert_eq!(parsed_partial.candidates_token_count, 0);

    assert_eq!(
        GeminiUsageMetadata::parse_from_json(br#"{"error": {"code": 400, "message": "bad"}}"#),
        None
    );
    assert_eq!(
        GeminiUsageMetadata::parse_from_json(br#"{"candidates": []}"#),
        None
    );
    assert_eq!(
        GeminiUsageMetadata::parse_from_json(br#"{"usageMetadata": null}"#),
        None
    );
    assert_eq!(GeminiUsageMetadata::parse_from_json(b"not-json"), None);
}

#[test]
fn noop_sink_accepts_events() {
    let sink: Box<dyn UsageSink> = Box::new(NoopUsageSink);
    let usage = GeminiUsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 5,
        cached_content_token_count: 2,
        thoughts_token_count: 1,
    };
    let event = UsageEvent::from_gemini("gemini-4-hydrogen", &usage, 123)
        .with_response_id(Some("  resp-abc_123  ".to_string()))
        .with_conversation_id(Some("conv_123456".to_string()))
        .with_cache_write_tokens(42);
    assert!(event.request_id.starts_with("proxy:"));
    assert_eq!(event.provider, "gemini");
    assert_eq!(event.source, "proxy");
    assert_eq!(event.telemetry_source, TelemetrySource::Proxy);
    assert_eq!(event.response_id.as_deref(), Some("resp-abc_123"));
    assert_eq!(event.conversation_id.as_deref(), Some("conv_123456"));
    assert_eq!(event.cache_write_tokens, 42);
    assert_eq!(event.ttft_ms, None);
    assert_eq!(event.cascade_step_index, None);
    assert_eq!(event.input_tokens, 10);
    assert_eq!(event.output_tokens, 5);
    assert_eq!(event.cached_tokens, 2);
    assert_eq!(event.reasoning_tokens, 1);
    assert_eq!(event.latency_ms, 123);
    let builtin = UsageEvent::from_antigravity_builtin("gemini-3.8-pro", &usage, 456);
    assert!(builtin.request_id.starts_with("proxy:"));
    assert_eq!(builtin.provider, "antigravity");
    assert_eq!(builtin.source, "builtin");
    assert_eq!(builtin.telemetry_source, TelemetrySource::Proxy);
    assert_eq!(builtin.model, "gemini-3.8-pro");
    assert_eq!(builtin.input_tokens, 10);
    assert_eq!(builtin.output_tokens, 5);
    assert_eq!(builtin.cached_tokens, 2);
    assert_eq!(builtin.reasoning_tokens, 1);
    assert_eq!(builtin.latency_ms, 456);
    let codex = UsageEvent::from_codex("gpt-6.2-sol", &usage, 789);
    assert_eq!(codex.provider, "openai-codex");
    assert_eq!(codex.source, "proxy");
    assert_eq!(codex.model, "gpt-6.2-sol");
    assert_eq!(codex.input_tokens, 10);
    assert_eq!(codex.output_tokens, 5);
    assert_eq!(codex.cached_tokens, 2);
    assert_eq!(codex.reasoning_tokens, 1);
    assert_eq!(codex.latency_ms, 789);
    let ollama = UsageEvent::from_ollama("gemma4:31b", &usage, 321);
    assert!(ollama.request_id.starts_with("proxy:"));
    assert_eq!(ollama.provider, "ollama");
    assert_eq!(ollama.source, "proxy");
    assert_eq!(ollama.telemetry_source, TelemetrySource::Proxy);
    assert_eq!(ollama.model, "gemma4:31b");
    assert_eq!(ollama.input_tokens, 10);
    assert_eq!(ollama.output_tokens, 5);
    assert_eq!(ollama.cached_tokens, 2);
    assert_eq!(ollama.reasoning_tokens, 1);
    assert_eq!(ollama.latency_ms, 321);
    sink.record(event);
    sink.record(codex);
    sink.record(ollama);
    sink.record(builtin);
}

#[test]
fn sanitization_helpers_and_response_id_extraction_enforce_bounds() {
    assert_eq!(
        normalize_utc_timestamp("2026-05-15T10:30:45.987654-07:00"),
        Some("2026-05-15T17:30:45Z".to_string())
    );
    assert_eq!(
        normalize_utc_timestamp(" 2026-05-15T00:00:00+00:00 "),
        Some("2026-05-15T00:00:00Z".to_string())
    );
    assert_eq!(normalize_utc_timestamp("0000-01-01T00:00:00+05:00"), None);
    assert_eq!(normalize_utc_timestamp("not-a-timestamp"), None);

    assert_eq!(
        sanitize_response_id("  G4EIa_test-123  "),
        Some("G4EIa_test-123".to_string())
    );
    assert_eq!(sanitize_response_id("   "), None);
    assert_eq!(sanitize_response_id("has space"), None);
    assert_eq!(sanitize_response_id("bad\nctrl"), None);
    assert_eq!(sanitize_response_id("café"), None);
    assert_eq!(
        sanitize_response_id(&"a".repeat(MAX_RESPONSE_ID_LEN)),
        Some("a".repeat(MAX_RESPONSE_ID_LEN))
    );
    assert_eq!(
        sanitize_response_id(&"a".repeat(MAX_RESPONSE_ID_LEN + 1)),
        None
    );

    assert_eq!(
        sanitize_conversation_id("a1262862-1234_abcd"),
        Some("a1262862-1234_abcd".to_string())
    );
    assert_eq!(sanitize_conversation_id("short"), None);
    assert_eq!(sanitize_conversation_id("../etc/passwd"), None);
    assert_eq!(
        sanitize_conversation_id(&"c".repeat(MAX_CONVERSATION_ID_LEN + 1)),
        None
    );

    assert_eq!(
        sanitize_model_display_name("  Gemini\x00 3.8\t Pro \n "),
        Some("Gemini 3.8 Pro".to_string())
    );
    assert_eq!(sanitize_model_display_name("\x00\x07  "), None);
    let long_name = "M".repeat(MAX_MODEL_DISPLAY_NAME_LEN + 20);
    assert_eq!(
        sanitize_model_display_name(&long_name).map(|s| s.len()),
        Some(MAX_MODEL_DISPLAY_NAME_LEN)
    );

    for (variant, wire) in [
        (TelemetrySource::Proxy, "proxy"),
        (TelemetrySource::Ls, "ls"),
        (TelemetrySource::Reconciled, "reconciled"),
    ] {
        assert_eq!(variant.as_str(), wire);
        assert_eq!(variant.to_string(), wire);
        assert_eq!(TelemetrySource::parse(wire), Some(variant));
        let json = serde_json::to_string(&variant).expect("serialize");
        assert_eq!(json, format!("\"{wire}\""));
        assert_eq!(
            serde_json::from_str::<TelemetrySource>(&json).expect("deserialize"),
            variant
        );
    }
    assert_eq!(TelemetrySource::parse("unknown"), None);

    // Top-level responseId + usageMetadata
    let (usage, rid) = GeminiUsageMetadata::parse_usage_and_response_id_from_json(
        br#"{"responseId":"G4EIa123","usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":3}}"#,
    );
    assert_eq!(usage.map(|u| u.prompt_token_count), Some(12));
    assert_eq!(rid.as_deref(), Some("G4EIa123"));

    // Wrapped CloudCode response.responseId without usageMetadata
    let (usage2, rid2) = GeminiUsageMetadata::parse_usage_and_response_id_from_json(
        br#"{"response":{"responseId":"AJ8Ia456","candidates":[]}}"#,
    );
    assert_eq!(usage2, None);
    assert_eq!(rid2.as_deref(), Some("AJ8Ia456"));

    // Array payload picks last valid responseId and usageMetadata
    let (usage3, rid3) = GeminiUsageMetadata::parse_usage_and_response_id_from_json(
        br#"[{"responseId":"first_id"},{"response":{"responseId":"  ","usageMetadata":{"promptTokenCount":9}}}]"#,
    );
    assert_eq!(usage3.map(|u| u.prompt_token_count), Some(9));
    assert_eq!(rid3.as_deref(), Some("first_id"));
}

#[test]
fn parses_wrapped_cloudcode_usage_metadata_envelopes() {
    let wrapped = br#"{
        "response": {
            "candidates": [{"content": {"parts": [{"text": "ok"}]}}],
            "usageMetadata": {
                "promptTokenCount": 2000,
                "candidatesTokenCount": 400,
                "cachedContentTokenCount": 1500,
                "thoughtsTokenCount": 90
            }
        }
    }"#;
    let parsed = GeminiUsageMetadata::parse_from_json(wrapped).expect("wrapped usageMetadata");
    assert_eq!(parsed.prompt_token_count, 2000);
    assert_eq!(parsed.candidates_token_count, 400);
    assert_eq!(parsed.cached_content_token_count, 1500);
    assert_eq!(parsed.thoughts_token_count, 90);

    let wrapped_array = br#"[
        {"response": {"candidates": []}},
        {"response": {"usageMetadata": {"promptTokenCount": 300, "candidatesTokenCount": 50}}}
    ]"#;
    let parsed_arr =
        GeminiUsageMetadata::parse_from_json(wrapped_array).expect("wrapped array usage");
    assert_eq!(parsed_arr.prompt_token_count, 300);
    assert_eq!(parsed_arr.candidates_token_count, 50);

    // Top-level null falls through to wrapped response.usageMetadata
    let fallthrough = br#"{
        "usageMetadata": null,
        "response": {"usageMetadata": {"promptTokenCount": 77, "candidatesTokenCount": 11}}
    }"#;
    let parsed_ft = GeminiUsageMetadata::parse_from_json(fallthrough).expect("fallthrough usage");
    assert_eq!(parsed_ft.prompt_token_count, 77);
    assert_eq!(parsed_ft.candidates_token_count, 11);

    // Wrapped null returns None
    assert_eq!(
        GeminiUsageMetadata::parse_from_json(br#"{"response": {"usageMetadata": null}}"#),
        None
    );
}

#[test]
fn usage_range_serde_and_since_utc_math() {
    for (variant, expected) in [
        (UsageRange::Today, "\"1d\""),
        (UsageRange::Days7, "\"7d\""),
        (UsageRange::Days30, "\"30d\""),
    ] {
        let json = serde_json::to_string(&variant).expect("serialize range");
        assert_eq!(json, expected);
        let parsed: UsageRange = serde_json::from_str(&json).expect("deserialize range");
        assert_eq!(parsed, variant);
    }
    assert!(serde_json::from_str::<UsageRange>("\"90d\"").is_err());

    let now = DateTime::parse_from_rfc3339("2026-05-15T14:32:10Z")
        .expect("rfc3339")
        .with_timezone(&Utc);
    assert_eq!(UsageRange::Today.since_utc_at(now), "2026-05-15T00:00:00Z");
    assert_eq!(UsageRange::Days7.since_utc_at(now), "2026-05-09T00:00:00Z");
    assert_eq!(UsageRange::Days30.since_utc_at(now), "2026-04-16T00:00:00Z");

    let empty = UsageSummary::empty_at(UsageRange::Days7, now);
    assert_eq!(empty.range, UsageRange::Days7);
    assert_eq!(empty.since_utc, "2026-05-09T00:00:00Z");
    assert_eq!(empty.totals, UsageBucket::default());
    assert!(empty.buckets.is_empty());
    assert!(empty.by_model.is_empty());
    assert!(empty.by_provider.is_empty());

    // PST (-08:00) on 2026-12-13T18:11:13-08:00 (2026-12-14T02:11:13Z)
    let pst_now = DateTime::parse_from_rfc3339("2026-12-13T18:11:13-08:00").expect("pst");
    assert_eq!(
        UsageRange::Today.start_date_at(pst_now),
        chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap()
    );
    assert_eq!(
        UsageRange::Today.since_utc_at(pst_now),
        "2026-12-13T08:00:00Z"
    );
    assert_eq!(
        UsageRange::Days7.since_utc_at(pst_now),
        "2026-12-07T08:00:00Z"
    );

    // +08:00 and +05:30 offsets
    let plus8_now = DateTime::parse_from_rfc3339("2026-12-14T02:11:13+08:00").expect("+08:00");
    assert_eq!(
        UsageRange::Today.since_utc_at(plus8_now),
        "2026-12-13T16:00:00Z"
    );
    let ist_now = DateTime::parse_from_rfc3339("2026-12-13T23:50:00+05:30").expect("+05:30");
    assert_eq!(
        UsageRange::Today.since_utc_at(ist_now),
        "2026-12-12T18:30:00Z"
    );
    assert!(empty.by_project.is_empty());
    assert!(empty.by_project_models.is_empty());
}

#[test]
fn sanitize_project_path_normalizes_uris_separators_and_enforces_s6_bounds() {
    assert_eq!(
        sanitize_project_path("file:///workspace/acme-web/"),
        Some("/workspace/acme-web".to_string())
    );
    assert_eq!(
        sanitize_project_path("FILE://localhost/workspace/acme%20web///"),
        Some("/workspace/acme web".to_string())
    );
    assert_eq!(
        sanitize_project_path("file:///C:/workspace/acme-api/"),
        Some("C:/workspace/acme-api".to_string())
    );
    assert_eq!(
        sanitize_project_path("file:///C%3A/workspace/acme-api"),
        Some("C:/workspace/acme-api".to_string())
    );
    assert_eq!(
        sanitize_project_path(r"C:\workspace\acme-web\"),
        Some("C:/workspace/acme-web".to_string())
    );
    assert_eq!(sanitize_project_path(r"C:\"), Some("C:/".to_string()));
    assert_eq!(sanitize_project_path("/"), Some("/".to_string()));
    assert_eq!(sanitize_project_path("///"), Some("/".to_string()));
    assert_eq!(
        sanitize_project_path("  /workspace/acme\x00-web\r\n "),
        Some("/workspace/acme-web".to_string())
    );
    assert_eq!(sanitize_project_path(""), None);
    assert_eq!(sanitize_project_path("   \x00\n "), None);
    assert_eq!(sanitize_project_path("file://"), None);
    assert_eq!(sanitize_project_path("/workspace/../etc/passwd"), None);
    assert_eq!(sanitize_project_path("file:///workspace/%2e%2e/etc"), None);
    assert_eq!(sanitize_project_path(r"C:\workspace\..\secret"), None);
    assert_eq!(sanitize_project_path(".."), None);
    // Invalid UTF-8 percent-encoding fails closed.
    assert_eq!(sanitize_project_path("file:///workspace/%FF%FE"), None);
    // Length cap at MAX_PROJECT_PATH_LEN chars.
    let long_path = format!("/workspace/{}", "a".repeat(MAX_PROJECT_PATH_LEN + 40));
    let sanitized = sanitize_project_path(&long_path).expect("capped path");
    assert_eq!(sanitized.chars().count(), MAX_PROJECT_PATH_LEN);

    // UsageEvent::with_project builder sanitizes and rejects invalid paths.
    let usage = GeminiUsageMetadata::default();
    let ev = UsageEvent::from_gemini("gemini-4-carbon", &usage, 10)
        .with_project(Some("file:///workspace/acme-web/".to_string()));
    assert_eq!(ev.project.as_deref(), Some("/workspace/acme-web"));
    let ev_bad = UsageEvent::from_gemini("gemini-4-carbon", &usage, 10)
        .with_project(Some("/workspace/../escape".to_string()));
    assert_eq!(ev_bad.project, None);
}

#[test]
fn canonicalize_project_path_resolves_live_worktrees_and_enforces_s6() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let main_repo = tmp.path().join("acme-web");
    std::fs::create_dir_all(main_repo.join(".git").join("worktrees")).expect("main .git dir");
    let main_repo_norm = sanitize_project_path(&main_repo.to_string_lossy()).expect("main");

    // 1. Main checkout (.git is a directory) -> unchanged.
    assert_eq!(
        canonicalize_project_path(&main_repo.to_string_lossy()),
        Some(main_repo_norm.clone())
    );

    // 2. Live named agy worktree -> resolves to main repo root.
    let named_wt = tmp
        .path()
        .join(".gemini")
        .join("antigravity")
        .join("worktrees")
        .join("acme-web")
        .join("feat-x");
    std::fs::create_dir_all(&named_wt).expect("named wt dir");
    std::fs::write(
        named_wt.join(".git"),
        format!("gitdir: {main_repo_norm}/.git/worktrees/feat-x\n"),
    )
    .expect("named wt .git");
    assert_eq!(
        canonicalize_project_path(&named_wt.to_string_lossy()),
        Some(main_repo_norm.clone())
    );

    // 3. Live UUID swarm worktree -> resolves to main repo root.
    let uuid_wt = tmp
        .path()
        .join(".gemini")
        .join("antigravity")
        .join("worktrees")
        .join("123e4567-e89b-12d3-a456-426614174000")
        .join("worker-1");
    std::fs::create_dir_all(&uuid_wt).expect("uuid wt dir");
    std::fs::write(
        uuid_wt.join(".git"),
        format!("gitdir: {main_repo_norm}/.git/worktrees/worker-1\n"),
    )
    .expect("uuid wt .git");
    assert_eq!(
        canonicalize_project_path(&uuid_wt.to_string_lossy()),
        Some(main_repo_norm.clone())
    );

    // 4. Standard `git worktree add` outside `.gemini/antigravity/worktrees/` (with relative gitdir).
    let std_wt = tmp.path().join("wt-outside").join("branch-a");
    std::fs::create_dir_all(&std_wt).expect("std wt dir");
    std::fs::write(
        std_wt.join(".git"),
        "gitdir: ../../acme-web/.git/worktrees/branch-a\n",
    )
    .expect("std wt .git");
    assert_eq!(
        canonicalize_project_path(&std_wt.to_string_lossy()),
        Some(main_repo_norm.clone())
    );

    // 5. Symlink `.git` file is rejected (S6) -> returns sanitized worktree path unchanged.
    #[cfg(unix)]
    {
        let sym_wt = tmp.path().join("sym-wt");
        std::fs::create_dir_all(&sym_wt).expect("sym wt dir");
        let real_pointer = tmp.path().join("real-git-pointer");
        std::fs::write(
            &real_pointer,
            format!("gitdir: {main_repo_norm}/.git/worktrees/sym\n"),
        )
        .expect("real pointer");
        std::os::unix::fs::symlink(&real_pointer, sym_wt.join(".git")).expect("symlink .git");
        let sym_wt_norm = sanitize_project_path(&sym_wt.to_string_lossy()).expect("sym norm");
        assert_eq!(
            canonicalize_project_path(&sym_wt.to_string_lossy()),
            Some(sym_wt_norm)
        );
    }

    // 6. Non-existent / deleted worktree -> returns sanitized path unchanged.
    let deleted_wt = "/home/dev/.gemini/antigravity/worktrees/acme-web/deleted-branch";
    assert_eq!(
        canonicalize_project_path(deleted_wt),
        Some(deleted_wt.to_string())
    );

    // 7. Helper predicates for agy worktree paths and fallback project name.
    assert!(is_agy_worktree_path(deleted_wt));
    assert!(is_agy_worktree_path(
        "/home/dev/.gemini/antigravity/worktrees/acme-web/feat-x/subdir"
    ));
    assert!(is_agy_worktree_path(
        r"C:\Users\dev\.gemini\antigravity\worktrees\acme-web\feat-x"
    ));
    assert!(!is_agy_worktree_path("/home/dev/acme-web"));
    assert!(!is_agy_worktree_path(
        "/home/dev/.gemini/antigravity/worktrees/only-one-seg"
    ));

    assert_eq!(
        fallback_agy_worktree_project_name(deleted_wt),
        Some("acme-web".to_string())
    );
    assert_eq!(
        fallback_agy_worktree_project_name(
            "/home/dev/.gemini/antigravity/worktrees/123e4567-e89b-12d3-a456-426614174000/worker-1"
        ),
        None
    );
    assert_eq!(
        fallback_agy_worktree_project_name("/home/dev/acme-web"),
        None
    );
}

#[test]
fn agy_project_key_formatting_and_path_preservation() {
    assert_eq!(
        format_agy_project_key("  proj-acme_web.1  "),
        Some("agy:proj-acme_web.1".to_string())
    );
    assert_eq!(
        format_agy_project_key("default-cli-project"),
        Some("agy:default-cli-project".to_string())
    );
    assert_eq!(format_agy_project_key(""), None);
    assert_eq!(format_agy_project_key("   "), None);
    assert_eq!(format_agy_project_key(".."), None);
    assert_eq!(format_agy_project_key("foo..bar"), None);
    assert_eq!(format_agy_project_key("foo/bar"), None);
    assert_eq!(format_agy_project_key("foo bar"), None);
    assert_eq!(format_agy_project_key("foo\0bar"), None);
    assert_eq!(format_agy_project_key("foo\nbar"), None);
    assert_eq!(format_agy_project_key(&"a".repeat(129)), None);
    assert_eq!(
        format_agy_project_key(&"a".repeat(128)),
        Some(format!("agy:{}", "a".repeat(128)))
    );

    assert!(is_agy_project_key("agy:proj-acme-web"));
    assert!(!is_agy_project_key("agy:"));
    assert!(!is_agy_project_key("agy:../escape"));
    assert!(!is_agy_project_key("/workspace/acme-web"));

    // sanitize_project_path and canonicalize_project_path preserve valid agy: keys verbatim
    // and reject malformed agy: keys.
    assert_eq!(
        sanitize_project_path("  agy:proj-acme-web  "),
        Some("agy:proj-acme-web".to_string())
    );
    assert_eq!(
        canonicalize_project_path("agy:proj-acme-web"),
        Some("agy:proj-acme-web".to_string())
    );
    assert_eq!(sanitize_project_path("agy:../bad"), None);
    assert_eq!(canonicalize_project_path("agy:"), None);
}

#[test]
fn usage_database_error_display_is_unconditional() {
    let db_err = CoreError::UsageDatabase {
        path: PathBuf::from("/tmp/usage.db"),
        reason: "boom".to_string(),
    };
    assert_eq!(
        db_err.to_string(),
        "usage database error at '/tmp/usage.db': boom"
    );
}

#[test]
fn usage_event_constructors_canonicalize_model_ids() {
    let usage = GeminiUsageMetadata::default();
    assert_eq!(
        UsageEvent::from_antigravity_builtin("gemini-helium-tiered-high", &usage, 10).model,
        "gemini-helium"
    );
    assert_eq!(
        UsageEvent::from_gemini("companion/gemini-helium-xhigh", &usage, 10).model,
        "gemini-helium"
    );
    assert_eq!(
        UsageEvent::from_antigravity_builtin("gemini-4-hydrogen-tiered-high", &usage, 10).model,
        "gemini-4-hydrogen"
    );
    assert_eq!(
        UsageEvent::from_gemini("models/gemini-4-neon-medium", &usage, 10).model,
        "gemini-4-neon"
    );
    assert_eq!(
        UsageEvent::from_codex("companion/gpt-6.2-sol-xhigh", &usage, 10).model,
        "gpt-6.2-sol"
    );
    assert_eq!(
        UsageEvent::from_ollama("gemma4:31b-on", &usage, 10).model,
        "gemma4:31b"
    );
    assert_eq!(
        UsageEvent::from_ollama("qwen3-max", &usage, 10).model,
        "qwen3-max"
    );
    let or_ev = UsageEvent::from_openrouter(
        "or--anthropic~sclaude-sonnet-4.6~ehigh",
        &GeminiUsageMetadata {
            prompt_token_count: 100,
            candidates_token_count: 50,
            cached_content_token_count: 25,
            thoughts_token_count: 10,
        },
        42,
    );
    assert_eq!(or_ev.provider, "openrouter");
    assert_eq!(or_ev.source, "proxy");
    assert_eq!(or_ev.model, "anthropic/claude-sonnet-4.6");
    assert_eq!(or_ev.input_tokens, 100);
    assert_eq!(or_ev.output_tokens, 50);
    assert_eq!(or_ev.cached_tokens, 25);
    assert_eq!(or_ev.reasoning_tokens, 10);
    assert_eq!(or_ev.latency_ms, 42);
    assert_eq!(
        UsageEvent::from_openrouter("openai/o3-mini-high", &usage, 10).model,
        "openai/o3-mini-high"
    );
    assert_eq!(USAGE_DB_SCHEMA_VERSION, 4);
    assert_eq!(
        UsageEvent::from_antigravity_builtin("Gemini 5 Nova (High)", &usage, 10).model,
        "Gemini 5 Nova (High)"
    );
    assert_eq!(
        UsageEvent::from_antigravity_builtin("  Gemini 5 Nova (High)\n\x00 ", &usage, 10).model,
        "Gemini 5 Nova (High)"
    );
    assert_eq!(
        UsageEvent::from_antigravity_builtin("\x07 \x08", &usage, 10).model,
        "unknown"
    );

    // OpenCode Go bare IDs preserve `-max`/`-high`/`-low` while canonical/legacy prefixes strip cleanly.
    assert_eq!(
        UsageEvent::from_opencode_go("ocgo--deepseek-v4.1-flash~emax", &usage, 10).model,
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        UsageEvent::from_opencode_go("qwen4-max", &usage, 10).model,
        "qwen4-max"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("opencode-go", "gemini-api://ocgo--qwen4-max~ehigh"),
        "qwen4-max"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider(
            "opencode-go",
            "companion/ocgo-deepseek-v4.1-flash-max"
        ),
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("opencode-go", "ocgo-glm-5.4"),
        "glm-5.4"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("opencode-go", "ocgo-qwen4-max"),
        "qwen4-max"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("opencode-go", "custom-model-high"),
        "custom-model-high"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("opencode-go", "OCGO--glm-5.4"),
        "OCGO--glm-5.4"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("opencode-go", "ocgo--bad~ebogus"),
        "ocgo--bad~ebogus"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("gemini", "models/gemini-4-neon-medium"),
        "gemini-4-neon"
    );

    // Custom OpenAI endpoints decode custom--<id>--<escaped>[~e<effort>] and preserve raw IDs verbatim
    let custom_ev = UsageEvent::from_custom_openai(
        "deepseek",
        "custom--deepseek--deepseek-reasoner~ehigh",
        &usage,
        12,
    );
    assert_eq!(custom_ev.provider, "custom:deepseek");
    assert_eq!(custom_ev.model, "deepseek-reasoner");
    assert_eq!(
        canonicalize_usage_model_for_provider(
            "custom:my-vllm",
            "gemini-api://companion/custom--my-vllm--meta-llama~sLlama-3.3-70B~cfree~emax"
        ),
        "meta-llama/Llama-3.3-70B:free"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("custom:gw", "custom--gw--deepseek-r1~c70b~ehigh"),
        "deepseek-r1:70b"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider(
            "custom:gw",
            "gemini-api://companion/custom--gw--deepseek-r1~c70b~ehigh"
        ),
        "deepseek-r1:70b"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("custom:gw", "qwen4-max"),
        "qwen4-max"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("custom", "deepseek-chat-high"),
        "deepseek-chat-high"
    );
    assert_eq!(
        canonicalize_usage_model_for_provider("custom:gw", "gpt-4o-2024-11-20"),
        "gpt-4o-2024-11-20"
    );
}
