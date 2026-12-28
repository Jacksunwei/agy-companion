use std::sync::Arc;
use std::thread;

use super::*;

#[test]
fn computes_cache_hit_ratio_accurately() {
    let stats = ProxyStats::new();
    stats.record(&GeminiUsageMetadata {
        prompt_token_count: 1000,
        candidates_token_count: 200,
        cached_content_token_count: 750,
        thoughts_token_count: 50,
    });
    stats.record(&GeminiUsageMetadata {
        prompt_token_count: 1000,
        candidates_token_count: 100,
        cached_content_token_count: 250,
        thoughts_token_count: 25,
    });

    let snap = stats.snapshot();
    assert_eq!(snap.usage.requests, 2);
    assert_eq!(snap.usage.prompt_tokens, 2000);
    assert_eq!(snap.usage.cached_tokens, 1000);
    assert_eq!(snap.usage.output_tokens, 300);
    assert_eq!(snap.usage.reasoning_tokens, 75);
    assert!((snap.usage.cache_hit_ratio - 0.5).abs() < 1e-12);

    // Verify exact serialized JSON structure.
    let value = serde_json::to_value(snap).expect("serialize snapshot");
    let obj = value.as_object().expect("json object");
    assert_eq!(obj.len(), 6);
    assert!(obj.contains_key("proxy_rss_bytes"));
    assert!(obj.contains_key("max_context_tokens"));
    assert!(obj.contains_key("recent_calls"));
    assert!(obj.contains_key("by_model"));
    let usage = obj
        .get("usage")
        .and_then(|v| v.as_object())
        .expect("usage object");
    assert_eq!(usage.len(), 6);
    assert!(usage.contains_key("requests"));
    assert!(usage.contains_key("prompt_tokens"));
    assert!(usage.contains_key("cached_tokens"));
    assert!(usage.contains_key("output_tokens"));
    assert!(usage.contains_key("reasoning_tokens"));
    assert!(usage.contains_key("cache_hit_ratio"));
    let cloudcode = obj
        .get("cloudcode")
        .and_then(|v| v.as_object())
        .expect("cloudcode object");
    assert_eq!(cloudcode.len(), 4);
    assert!(cloudcode.contains_key("mode"));
    assert!(cloudcode.contains_key("resolved_upstream"));
    assert!(cloudcode.contains_key("last_catalog_refresh_at_ms"));
    assert!(cloudcode.contains_key("last_catalog_included_proxy_models"));
}

#[test]
fn records_catalog_refresh_and_deserializes_partial_usage_only_snapshot() {
    let stats = ProxyStats::new();
    let initial = stats.snapshot_with_cloudcode("auto", None);
    assert_eq!(initial.cloudcode.last_catalog_refresh_at_ms, None);
    assert_eq!(initial.cloudcode.last_catalog_included_proxy_models, None);
    assert_eq!(initial.cloudcode.mode, "auto");
    assert_eq!(initial.cloudcode.resolved_upstream, None);

    stats.record_catalog_refresh(1_700_000_000_123, false);
    let day0 = stats.snapshot_with_cloudcode(
        "auto",
        Some("https://daily-cloudcode-pa.googleapis.com".to_string()),
    );
    assert_eq!(
        day0.cloudcode.last_catalog_refresh_at_ms,
        Some(1_700_000_000_123)
    );
    assert_eq!(
        day0.cloudcode.last_catalog_included_proxy_models,
        Some(false)
    );
    assert_eq!(day0.cloudcode.mode, "auto");
    assert_eq!(
        day0.cloudcode.resolved_upstream.as_deref(),
        Some("https://daily-cloudcode-pa.googleapis.com")
    );

    stats.record_catalog_refresh(1_700_000_005_000, true);
    let merged = stats.snapshot_with_cloudcode(
        "fixed",
        Some("https://cloudcode-pa.googleapis.com".to_string()),
    );
    assert_eq!(
        merged.cloudcode.last_catalog_refresh_at_ms,
        Some(1_700_000_005_000)
    );
    assert_eq!(
        merged.cloudcode.last_catalog_included_proxy_models,
        Some(true)
    );
    assert_eq!(merged.cloudcode.mode, "fixed");
    assert_eq!(
        merged.cloudcode.resolved_upstream.as_deref(),
        Some("https://cloudcode-pa.googleapis.com")
    );

    // Minimal structured JSON payload omitting `cloudcode` must deserialize via #[serde(default)].
    let partial: StatsSnapshot = serde_json::from_str(
        r#"{
            "usage": {
                "requests": 3,
                "prompt_tokens": 300,
                "cached_tokens": 150,
                "output_tokens": 45,
                "reasoning_tokens": 10,
                "cache_hit_ratio": 0.5
            }
        }"#,
    )
    .expect("partial usage-only snapshot must deserialize");
    assert_eq!(partial.usage.requests, 3);
    assert_eq!(partial.cloudcode, CloudCodeStatsSnapshot::default());
}

#[test]
fn zero_prompt_tokens_returns_zero_ratio_without_nan_or_inf() {
    let stats = ProxyStats::new();
    let initial = stats.snapshot();
    assert_eq!(initial.usage.requests, 0);
    assert_eq!(initial.usage.cache_hit_ratio, 0.0);
    assert!(initial.usage.cache_hit_ratio.is_finite());

    stats.record(&GeminiUsageMetadata {
        prompt_token_count: 0,
        candidates_token_count: 10,
        cached_content_token_count: 5,
        thoughts_token_count: 2,
    });
    let after_zero_prompt = stats.snapshot();
    assert_eq!(after_zero_prompt.usage.requests, 1);
    assert_eq!(after_zero_prompt.usage.cache_hit_ratio, 0.0);
    assert!(after_zero_prompt.usage.cache_hit_ratio.is_finite());

    // Saturating arithmetic on u64::MAX must never wrap or overflow.
    stats.record(&GeminiUsageMetadata {
        prompt_token_count: u64::MAX,
        candidates_token_count: u64::MAX,
        cached_content_token_count: u64::MAX,
        thoughts_token_count: u64::MAX,
    });
    stats.record(&GeminiUsageMetadata {
        prompt_token_count: 10,
        candidates_token_count: 10,
        cached_content_token_count: 10,
        thoughts_token_count: 10,
    });
    let saturated = stats.snapshot();
    assert_eq!(saturated.usage.requests, 3);
    assert_eq!(saturated.usage.prompt_tokens, u64::MAX);
    assert_eq!(saturated.usage.cached_tokens, u64::MAX);
    assert_eq!(saturated.usage.output_tokens, u64::MAX);
    assert_eq!(saturated.usage.reasoning_tokens, u64::MAX);
    assert!(saturated.usage.cache_hit_ratio.is_finite());
    assert!((saturated.usage.cache_hit_ratio - 1.0).abs() < 1e-12);
}

#[test]
fn concurrent_updates_and_snapshots_stay_consistent() {
    let stats = Arc::new(ProxyStats::new());
    let mut writers = Vec::new();
    for _ in 0..8 {
        let s = Arc::clone(&stats);
        writers.push(thread::spawn(move || {
            for _ in 0..200 {
                s.record(&GeminiUsageMetadata {
                    prompt_token_count: 100,
                    candidates_token_count: 20,
                    cached_content_token_count: 50,
                    thoughts_token_count: 5,
                });
            }
        }));
    }

    let mut readers = Vec::new();
    for _ in 0..4 {
        let s = Arc::clone(&stats);
        readers.push(thread::spawn(move || {
            for _ in 0..400 {
                let snap = s.snapshot();
                // Atomic point-in-time snapshot invariants: never torn!
                assert_eq!(snap.usage.prompt_tokens, snap.usage.requests * 100);
                assert_eq!(snap.usage.cached_tokens, snap.usage.requests * 50);
                assert_eq!(snap.usage.output_tokens, snap.usage.requests * 20);
                assert_eq!(snap.usage.reasoning_tokens, snap.usage.requests * 5);
                if snap.usage.requests > 0 {
                    assert!((snap.usage.cache_hit_ratio - 0.5).abs() < 1e-12);
                } else {
                    assert_eq!(snap.usage.cache_hit_ratio, 0.0);
                }
            }
        }));
    }

    for handle in writers {
        handle.join().expect("writer join");
    }
    for handle in readers {
        handle.join().expect("reader join");
    }

    let final_snap = stats.snapshot();
    assert_eq!(final_snap.usage.requests, 1600);
    assert_eq!(final_snap.usage.prompt_tokens, 160_000);
    assert_eq!(final_snap.usage.cached_tokens, 80_000);
    assert_eq!(final_snap.usage.output_tokens, 32_000);
    assert_eq!(final_snap.usage.reasoning_tokens, 8_000);
    assert!((final_snap.usage.cache_hit_ratio - 0.5).abs() < 1e-12);
}

#[test]
fn tracks_cold_start_cache_break_ring_buffer_and_sorted_by_model_caps() {
    let stats = ProxyStats::new();
    let u = |prompt, cached, out, think| GeminiUsageMetadata {
        prompt_token_count: prompt,
        cached_content_token_count: cached,
        candidates_token_count: out,
        thoughts_token_count: think,
    };

    // Call 1 on model A with cached=0 -> cold_start=true, cache_break=false
    stats.record_call(
        "gemini",
        "proxy",
        "gemini-4-carbon",
        &u(1000, 0, 100, 10),
        200,
    );
    // Call 2 on model A with cached=500 -> cold_start=false, cache_break=false
    stats.record_call(
        "gemini",
        "proxy",
        "gemini-4-carbon",
        &u(1000, 500, 100, 10),
        150,
    );
    // Call 3 on model A with prompt=1000, cached=0 -> cold_start=false, cache_break=true
    stats.record_call(
        "gemini",
        "proxy",
        "gemini-4-carbon",
        &u(1000, 0, 100, 10),
        180,
    );
    // Call 4 on model A with prompt=0, cached=0 -> cold_start=false, cache_break=false
    stats.record_call("gemini", "proxy", "gemini-4-carbon", &u(0, 0, 50, 0), 90);
    // Call 1 on model B (antigravity/builtin) with cached=0 -> cold_start=true, cache_break=false
    stats.record_call(
        "antigravity",
        "builtin",
        "gemini-3.8-pro",
        &u(500, 0, 80, 0),
        120,
    );

    let snap = stats.snapshot_with_cloudcode_and_rss("auto", None, Some(12_345_678));
    assert_eq!(snap.proxy_rss_bytes, Some(12_345_678));
    assert_eq!(snap.recent_calls.len(), 5);
    assert_eq!(
        (
            snap.recent_calls[0].cold_start,
            snap.recent_calls[0].cache_break
        ),
        (true, false)
    );
    assert_eq!(
        (
            snap.recent_calls[1].cold_start,
            snap.recent_calls[1].cache_break
        ),
        (false, false)
    );
    assert_eq!(
        (
            snap.recent_calls[2].cold_start,
            snap.recent_calls[2].cache_break
        ),
        (false, true)
    );
    assert_eq!(
        (
            snap.recent_calls[3].cold_start,
            snap.recent_calls[3].cache_break
        ),
        (false, false)
    );
    assert_eq!(
        (
            snap.recent_calls[4].cold_start,
            snap.recent_calls[4].cache_break
        ),
        (true, false)
    );
    assert_eq!(snap.recent_calls[4].provider, "antigravity");
    assert_eq!(snap.recent_calls[4].source, "builtin");

    // Ring buffer caps at MAX_RECENT_CALLS (32), evicting oldest chronologically.
    let ring = ProxyStats::new();
    for i in 0..40u64 {
        ring.record_call(
            "gemini",
            "proxy",
            &format!("model-{i:02}"),
            &u(100 + i, 10, 5, 0),
            i,
        );
    }
    let ring_snap = ring.snapshot();
    assert_eq!(ring_snap.recent_calls.len(), MAX_RECENT_CALLS);
    assert_eq!(ring_snap.recent_calls[0].model, "model-08");
    assert_eq!(
        ring_snap.recent_calls[MAX_RECENT_CALLS - 1].model,
        "model-39"
    );

    // by_model caps at MAX_SESSION_MODELS (32), sorted descending by (input_tokens, requests).
    assert_eq!(ring_snap.by_model.len(), MAX_SESSION_MODELS);
    assert_eq!(ring_snap.by_model[0].model, "model-39");
    assert_eq!(ring_snap.by_model[0].input_tokens, 139);
    assert_eq!(ring_snap.by_model[MAX_SESSION_MODELS - 1].model, "model-08");
}

#[test]
fn record_call_sanitizes_and_caps_model_ids_to_stay_under_probe_budget_and_sorts_by_source() {
    let stats = ProxyStats::new();
    let usage = GeminiUsageMetadata {
        prompt_token_count: 1000,
        cached_content_token_count: 500,
        candidates_token_count: 100,
        thoughts_token_count: 10,
    };

    // 32 distinct 1200+ char model IDs must be truncated to <= 128 chars so /api/stats stays < 64 KiB.
    for i in 0..32 {
        let huge = format!("gemini-4-{i:02}-{}", "a".repeat(1200));
        stats.record_call("gemini", "proxy", &huge, &usage, 50);
    }
    let snap = stats.snapshot();
    assert_eq!(snap.recent_calls.len(), 32);
    assert_eq!(snap.by_model.len(), 32);
    for call in &snap.recent_calls {
        assert!(
            call.model.len() <= 128,
            "expected model len <= 128, got {}",
            call.model.len()
        );
    }
    for entry in &snap.by_model {
        assert!(
            entry.model.len() <= 128,
            "expected by_model len <= 128, got {}",
            entry.model.len()
        );
    }
    let json_bytes = serde_json::to_vec(&snap).expect("serialize snapshot");
    assert!(
        json_bytes.len() < companion_providers::MAX_PROBE_BODY_BYTES,
        "stats snapshot must stay below 64 KiB probe cap, got {} bytes",
        json_bytes.len()
    );

    // Control chars, quotes, backslashes, and non-ASCII stripped; empty falls back to "unknown".
    let sanitized = ProxyStats::new();
    sanitized.record_call("gemini", "proxy", "mod\"el\\\n\r\t\x00🌍-ok", &usage, 10);
    sanitized.record_call("gemini", "proxy", " \n\t\"\\", &usage, 10);
    let san_snap = sanitized.snapshot();
    assert_eq!(san_snap.recent_calls[0].model, "model-ok");
    assert_eq!(san_snap.recent_calls[1].model, "unknown");

    // Tie-breaker sorts deterministically by source when (input_tokens, requests, model, provider) tie.
    let tie = ProxyStats::new();
    tie.record_call("gemini", "z-source", "gemini-4-carbon", &usage, 10);
    tie.record_call("gemini", "a-source", "gemini-4-carbon", &usage, 10);
    let tie_snap = tie.snapshot();
    assert_eq!(tie_snap.by_model.len(), 2);
    assert_eq!(tie_snap.by_model[0].source, "a-source");
    assert_eq!(tie_snap.by_model[1].source, "z-source");
}

#[test]
fn isolates_per_conversation_stats_while_preserving_global_and_lru_cap() {
    let stats = ProxyStats::new();
    stats.record_catalog_refresh(1_700_000_000_000, true);
    let usage_a = GeminiUsageMetadata {
        prompt_token_count: 1000,
        candidates_token_count: 100,
        cached_content_token_count: 800,
        thoughts_token_count: 20,
    };
    let usage_b = GeminiUsageMetadata {
        prompt_token_count: 500,
        candidates_token_count: 50,
        cached_content_token_count: 0,
        thoughts_token_count: 10,
    };

    stats.record_call_for_session(
        "gemini",
        "proxy",
        "gemini-4-neon",
        &usage_a,
        100,
        Some("conv-session-aaaaaa"),
    );
    stats.record_call_for_session(
        "gemini",
        "proxy",
        "gemini-4-carbon",
        &usage_b,
        200,
        Some("conv-session-bbbbbb"),
    );

    let global = stats.snapshot_for_session(
        None,
        "auto",
        Some("https://cloudcode-pa.googleapis.com".to_string()),
        Some(20_000_000),
    );
    assert_eq!(global.usage.requests, 2);
    assert_eq!(global.recent_calls.len(), 2);
    assert_eq!(global.proxy_rss_bytes, Some(20_000_000));

    let snap_a = stats.snapshot_for_session(
        Some("conv-session-aaaaaa"),
        "auto",
        Some("https://cloudcode-pa.googleapis.com".to_string()),
        Some(20_000_000),
    );
    assert_eq!(snap_a.usage.requests, 1);
    assert_eq!(snap_a.usage.prompt_tokens, 1000);
    assert_eq!(snap_a.recent_calls.len(), 1);
    assert_eq!(snap_a.recent_calls[0].model, "gemini-4-neon");
    assert_eq!(snap_a.proxy_rss_bytes, Some(20_000_000));
    assert_eq!(
        snap_a.cloudcode.last_catalog_included_proxy_models,
        Some(true)
    );

    let snap_unknown = stats.snapshot_for_session(
        Some("conv-session-empty1"),
        "auto",
        Some("https://cloudcode-pa.googleapis.com".to_string()),
        Some(20_000_000),
    );
    assert_eq!(snap_unknown.usage.requests, 0);
    assert!(snap_unknown.recent_calls.is_empty());
    assert!(snap_unknown.by_model.is_empty());
    assert_eq!(snap_unknown.proxy_rss_bytes, Some(20_000_000));

    // Eviction past MAX_TRACKED_SESSIONS drops oldest session cleanly.
    for i in 0..(MAX_TRACKED_SESSIONS + 5) {
        let id = format!("conv-lru-{i:04}");
        stats.record_call_for_session("gemini", "proxy", "gemini-4-neon", &usage_b, 10, Some(&id));
    }
    let evicted = stats.snapshot_for_session(Some("conv-session-aaaaaa"), "auto", None, None);
    assert_eq!(evicted.usage.requests, 0);
    let newest = stats.snapshot_for_session(
        Some(&format!("conv-lru-{:04}", MAX_TRACKED_SESSIONS + 4)),
        "auto",
        None,
        None,
    );
    assert_eq!(newest.usage.requests, 1);
}

#[test]
fn folds_model_variants_into_single_canonical_by_model_row() {
    let stats = ProxyStats::new();
    let usage = GeminiUsageMetadata {
        prompt_token_count: 100,
        candidates_token_count: 20,
        cached_content_token_count: 50,
        thoughts_token_count: 5,
    };
    for raw in [
        "gemini-4-hydrogen",
        "gemini-4-hydrogen-tiered-high",
        "gemini-4-hydrogen-medium",
    ] {
        stats.record_call_for_session(
            "antigravity",
            "builtin",
            raw,
            &usage,
            30,
            Some("conv-fold-001"),
        );
    }
    stats.record_call("ollama", "proxy", "gemma4:31b-on", &usage, 20);
    stats.record_call("ollama", "proxy", "qwen3-max", &usage, 20);

    let snap = stats.snapshot_for_session(Some("conv-fold-001"), "auto", None, None);
    assert_eq!(snap.by_model.len(), 1);
    assert_eq!(snap.by_model[0].model, "gemini-4-hydrogen");
    assert_eq!(snap.by_model[0].requests, 3);
    assert_eq!(snap.by_model[0].input_tokens, 300);

    let global = stats.snapshot();
    let models: Vec<&str> = global.by_model.iter().map(|m| m.model.as_str()).collect();
    assert!(models.contains(&"gemini-4-hydrogen"));
    assert!(models.contains(&"gemma4:31b"));
    assert!(models.contains(&"qwen3-max"));
    assert_eq!(global.by_model.len(), 3);
}

#[test]
fn preserves_opencode_go_bare_model_and_normalizes_legacy_ocgo_prefix() {
    let stats = ProxyStats::new();
    let usage = GeminiUsageMetadata {
        prompt_token_count: 100,
        candidates_token_count: 20,
        cached_content_token_count: 50,
        thoughts_token_count: 5,
    };

    stats.record_call("opencode-go", "proxy", "qwen4-max", &usage, 15);
    stats.record_call(
        "opencode-go",
        "proxy",
        "ocgo-deepseek-v4.1-flash",
        &usage,
        25,
    );
    stats.record_call("opencode-go", "proxy", "deepseek-v4.1-flash", &usage, 35);

    let snap = stats.snapshot();
    assert_eq!(snap.recent_calls.len(), 3);
    assert_eq!(snap.recent_calls[0].model, "qwen4-max");
    assert_eq!(snap.recent_calls[1].model, "deepseek-v4.1-flash");
    assert_eq!(snap.recent_calls[2].model, "deepseek-v4.1-flash");

    assert_eq!(snap.by_model.len(), 2);
    let ds = snap
        .by_model
        .iter()
        .find(|m| m.model == "deepseek-v4.1-flash")
        .expect("folded deepseek row");
    assert_eq!(ds.requests, 2);
    assert_eq!(ds.input_tokens, 200);
    let qwen = snap
        .by_model
        .iter()
        .find(|m| m.model == "qwen4-max")
        .expect("preserved qwen4-max row");
    assert_eq!(qwen.requests, 1);
    assert_eq!(qwen.input_tokens, 100);
}

#[test]
fn records_cache_write_tokens_in_usage_recent_calls_and_by_model() {
    let stats = ProxyStats::new();
    let usage = GeminiUsageMetadata {
        prompt_token_count: 6003,
        candidates_token_count: 79,
        cached_content_token_count: 0,
        thoughts_token_count: 20,
    };
    for raw_model in [
        "ocgo--claude-haiku-5-5~ehigh",
        "ocgo-claude-haiku-5-5-high",
        "claude-haiku-5-5",
    ] {
        stats.record_call_for_session_with_cache_write(
            "opencode-go",
            "proxy",
            raw_model,
            &usage,
            5983,
            140,
            Some("conv-cache-write-1"),
        );
    }

    let snap = stats.snapshot_for_session(Some("conv-cache-write-1"), "auto", None, None);
    assert_eq!(snap.usage.requests, 3);
    assert_eq!(snap.usage.cache_write_tokens, 5983 * 3);
    assert_eq!(snap.recent_calls.len(), 3);
    for call in &snap.recent_calls {
        assert_eq!(call.model, "claude-haiku-5-5");
        assert_eq!(call.cache_write_tokens, 5983);
    }
    assert_eq!(snap.by_model.len(), 1);
    assert_eq!(snap.by_model[0].model, "claude-haiku-5-5");
    assert_eq!(snap.by_model[0].requests, 3);
    assert_eq!(snap.by_model[0].cache_write_tokens, 5983 * 3);

    let val = serde_json::to_value(&snap).expect("serialize snapshot");
    assert_eq!(val["usage"]["cache_write_tokens"], 5983 * 3);
    assert_eq!(val["recent_calls"][0]["model"], "claude-haiku-5-5");
    assert_eq!(val["recent_calls"][0]["cache_write_tokens"], 5983);
    assert_eq!(val["by_model"][0]["model"], "claude-haiku-5-5");
    assert_eq!(val["by_model"][0]["cache_write_tokens"], 5983 * 3);
}

#[test]
fn tracks_provider_429_5xx_cooldowns_and_clears_on_success() {
    let stats = ProxyStats::new();
    let t0 = 1_700_000_000_000u64;

    // 429 without Retry-After defaults to 15s cooldown.
    stats.record_provider_error_at(TelemetryProvider::Gemini, 429, None, t0);
    let snap = stats.provider_error_snapshot_at(TelemetryProvider::Gemini, t0 + 1_000);
    assert_eq!(snap.cooldown_until_utc, Some((t0 + 15_000).div_ceil(1_000)));
    assert_eq!(snap.last_error_status, Some(429));

    // 429 with huge Retry-After clamps to 300s (5m).
    stats.record_provider_error_at(TelemetryProvider::OpenRouter, 429, Some(999_000), t0);
    let or_snap = stats.provider_error_snapshot_at(TelemetryProvider::OpenRouter, t0 + 1_000);
    assert_eq!(
        or_snap.cooldown_until_utc,
        Some((t0 + 300_000).div_ceil(1_000))
    );

    // 503 with Retry-After clamps to 1s..=60s; 500 without Retry-After records status with no cooldown.
    stats.record_provider_error_at(TelemetryProvider::Ollama, 503, Some(120_000), t0);
    let ol_snap = stats.provider_error_snapshot_at(TelemetryProvider::Ollama, t0 + 1_000);
    assert_eq!(
        ol_snap.cooldown_until_utc,
        Some((t0 + 60_000).div_ceil(1_000))
    );
    assert_eq!(ol_snap.last_error_status, Some(503));

    stats.record_provider_error_at(TelemetryProvider::Antigravity, 500, None, t0);
    let agy_active = stats.provider_error_snapshot_at(TelemetryProvider::Antigravity, t0 + 10_000);
    assert_eq!(agy_active.cooldown_until_utc, None);
    assert_eq!(agy_active.last_error_status, Some(500));
    // Transient 5xx clears after 60s TTL.
    let agy_expired = stats.provider_error_snapshot_at(TelemetryProvider::Antigravity, t0 + 61_000);
    assert_eq!(agy_expired.last_error_status, None);

    // Successful call clears cooldown and last_error_status for that provider.
    stats.record_provider_error_at(TelemetryProvider::OpenAiCodex, 429, Some(30_000), t0);
    assert!(
        stats
            .provider_error_snapshot_at(TelemetryProvider::OpenAiCodex, t0 + 1_000)
            .cooldown_until_utc
            .is_some()
    );
    stats.record_call(
        "openai-codex",
        "proxy",
        "gpt-6.3-astra",
        &GeminiUsageMetadata::default(),
        10,
    );
    let cleared = stats.provider_error_snapshot_at(TelemetryProvider::OpenAiCodex, t0 + 1_000);
    assert_eq!(cleared.cooldown_until_utc, None);
    assert_eq!(cleared.last_error_status, None);
}

#[test]
fn active_conversation_id_tracks_latest_call_clears_on_none_and_scopes_active_snapshot() {
    let stats = ProxyStats::new();
    let usage = GeminiUsageMetadata {
        prompt_token_count: 100,
        candidates_token_count: 20,
        cached_content_token_count: 40,
        thoughts_token_count: 5,
    };

    // Initially None: scope=active falls back to global.
    let initial = stats.snapshot_for_scope(None, Some("active"), "auto", None, None);
    assert_eq!(initial.active_conversation_id, None);
    assert_eq!(initial.usage.requests, 0);

    // Call with session A sets active_conversation_id = A.
    stats.record_call_for_session(
        "gemini",
        "proxy",
        "gemini-4-neon",
        &usage,
        10,
        Some("conv-active-aaaaaa"),
    );
    // Call with session B switches active_conversation_id = B.
    stats.record_call_for_session(
        "gemini",
        "proxy",
        "gemini-4-carbon",
        &usage,
        20,
        Some("conv-active-bbbbbb"),
    );

    let active_b = stats.snapshot_for_scope(None, Some("active"), "auto", None, None);
    assert_eq!(
        active_b.active_conversation_id.as_deref(),
        Some("conv-active-bbbbbb")
    );
    assert_eq!(active_b.usage.requests, 1);
    assert_eq!(active_b.by_model[0].model, "gemini-4-carbon");

    // Global snapshot still reports active_conversation_id while returning global totals.
    let global = stats.snapshot();
    assert_eq!(
        global.active_conversation_id.as_deref(),
        Some("conv-active-bbbbbb")
    );
    assert_eq!(global.usage.requests, 2);

    // Unscoped call (e.g. `agyc -p`) clears active_conversation_id to None and scope=active falls back to global!
    stats.record_call_for_session("gemini", "proxy", "gemini-4-helium", &usage, 30, None);
    let after_unscoped = stats.snapshot_for_scope(None, Some("active"), "auto", None, None);
    assert_eq!(after_unscoped.active_conversation_id, None);
    assert_eq!(after_unscoped.usage.requests, 3);
}
