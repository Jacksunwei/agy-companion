use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use companion_core::{CsrfToken, LsEndpoint};
use companion_providers::{
    LsModelInfo, LsModelOrAlias, LsResponseHeaderFingerprint, LsRetryInfo, LsTrajectoryMetadata,
};
use tempfile::TempDir;
use tokio::net::TcpListener;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use companion_core::{
    LsSyncWatermark, MAX_RECENT_CALLS, SqliteUsageSink, SubagentModelStats, TelemetrySource,
    UsageEvent, canonicalize_model_id,
};
use companion_providers::{
    LsClient, LsGeneratorMetadata, LsModelConfig, LsModelUsage, LsStepMetadata, LsSummaryDelta,
    LsTrajectoryStep, LsTrajectorySummary,
};
use tokio::sync::watch;

use super::catalog::{generator_metadata_model_enum, resolve_generator_metadata_model};
use super::hydrate::{
    MAX_GEN_META_TAIL_SEEK_RPCS, resolve_unknown_model_enum_via_generator_metadata,
};
use super::state::CollectorState;
use super::steps::{
    STEP_TYPE_CHECKPOINT, STEP_TYPE_PLANNER_RESPONSE, process_steps_slice_with_project,
    resolve_root_conversation,
};
use super::*;

mod watermark_recovery;

pub(super) const TEST_CSRF: &str = "csrf-ls-collector-unit-test-token-1234";

pub(super) fn encode_connect_frame(flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(flags);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

pub(super) fn make_catalog() -> ModelCatalog {
    let mut catalog = ModelCatalog::default();
    catalog.update(
        vec![
            LsModelConfig {
                label: Some("Gemini 4 Hydrogen (Medium)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M335".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gemini-4-hydrogen".to_string()),
                model_id: Some("companion/gemini-4-hydrogen-medium".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Gemini 4 Hydrogen (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M336".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gemini-4-hydrogen".to_string()),
                model_id: Some("companion/gemini-4-hydrogen-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Gemini 4 Neon (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M467".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: None,
                model_id: Some("gemini-4-neon-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Claude Opus 5.5 (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M501".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_ANTHROPIC".to_string()),
                model_url: None,
                model_id: Some("claude-opus-5-5-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("GPT-5.2 (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M601".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_OPENAI".to_string()),
                model_url: None,
                model_id: Some("gpt-5.2-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
        ],
        Instant::now(),
    );
    catalog
}

#[allow(clippy::too_many_arguments)]
pub(super) fn make_planner_step(
    status: &str,
    generator_model: &str,
    usage: Option<LsModelUsage>,
    retry_infos: Vec<LsRetryInfo>,
    created_at: &str,
    viewable_at: Option<&str>,
    finished_at: Option<&str>,
    completed_at: Option<&str>,
) -> LsTrajectoryStep {
    LsTrajectoryStep {
        step_type: Some(STEP_TYPE_PLANNER_RESPONSE.to_string()),
        status: Some(status.to_string()),
        metadata: Some(LsStepMetadata {
            created_at: Some(created_at.to_string()),
            viewable_at: viewable_at.map(str::to_string),
            finished_generating_at: finished_at.map(str::to_string),
            completed_at: completed_at.map(str::to_string),
            started_at: None,
            generator_model: Some(generator_model.to_string()),
            model_usage: usage,
            retry_infos,
            model_info: None,
        }),
    }
}

#[test]
fn token_and_latency_normalization_matches_golden_fixture() {
    let catalog = make_catalog();
    let usage = LsModelUsage {
        model: Some("MODEL_PLACEHOLDER_M335".to_string()),
        input_tokens: 2_177,
        output_tokens: 335,
        cache_read_tokens: 32_952,
        cache_write_tokens: 0,
        response_output_tokens: 283,
        thinking_output_tokens: 52,
        api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
        response_id: Some("G4EIa_golden_1".to_string()),
        response_header: Some(LsResponseHeaderFingerprint {
            response_id: Some("G4EIa_golden_1".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };

    let step = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M335",
        Some(usage),
        Vec::new(),
        "2026-11-26T10:00:00.000000Z",
        Some("2026-11-26T10:00:00.410000Z"),
        Some("2026-11-26T10:00:02.811000-00:00"),
        Some("2026-11-26T10:00:02.820000Z"),
    );

    let batch = process_steps_slice(
        "a1262862-root",
        None,
        0,
        &[step],
        &catalog,
        None,
        Utc::now(),
    );
    assert_eq!(batch.new_step_offset, 1);
    assert!(!batch.hit_non_terminal);
    assert_eq!(batch.entries.len(), 1);
    let NormalizedStepEntry::Planner { calls, .. } = &batch.entries[0] else {
        panic!("expected planner entry");
    };
    assert_eq!(calls.len(), 1);
    let ev = &calls[0].event;
    assert_eq!(ev.input_tokens, 35_129);
    assert_eq!(ev.cached_tokens, 32_952);
    assert_eq!(ev.cache_write_tokens, 0);
    assert_eq!(ev.output_tokens, 283);
    assert_eq!(ev.reasoning_tokens, 52);
    assert_eq!(ev.ttft_ms, Some(410));
    assert_eq!(ev.latency_ms, 2_811);
    assert_eq!(ev.timestamp_utc, "2026-11-26T10:00:02Z");
    assert_eq!(ev.provider, "gemini");
    assert_eq!(ev.source, "proxy");
    assert_eq!(ev.model, "gemini-4-hydrogen");
    assert_eq!(ev.request_id, "ls:a1262862-root:0:0:1795687200000000");
    assert_eq!(ev.response_id.as_deref(), Some("G4EIa_golden_1"));
    assert_eq!(ev.telemetry_source, TelemetrySource::Ls);

    // Fallback when response_output_tokens == 0: output_tokens = output - thinking.
    let fallback_usage = LsModelUsage {
        input_tokens: 1_000,
        cache_read_tokens: 500,
        cache_write_tokens: 250,
        output_tokens: 335,
        response_output_tokens: 0,
        thinking_output_tokens: 52,
        ..Default::default()
    };
    let fallback_step = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M467",
        Some(fallback_usage),
        Vec::new(),
        "2026-11-26T10:01:00Z",
        None,
        None,
        Some("2026-11-26T10:01:01.500Z"),
    );
    let b2 = process_steps_slice(
        "a1262862-root",
        None,
        1,
        &[fallback_step],
        &catalog,
        None,
        Utc::now(),
    );
    let NormalizedStepEntry::Planner { calls, .. } = &b2.entries[0] else {
        panic!("expected planner");
    };
    assert_eq!(calls[0].event.input_tokens, 1_750);
    assert_eq!(calls[0].event.cache_write_tokens, 250);
    assert_eq!(calls[0].event.output_tokens, 283);
    assert_eq!(calls[0].event.latency_ms, 1_500);
    assert_eq!(calls[0].event.ttft_ms, None);
}

#[test]
fn retry_infos_billing_emits_nonzero_retries_without_double_counting_model_usage() {
    let catalog = make_catalog();
    let final_usage = LsModelUsage {
        input_tokens: 1_000,
        output_tokens: 200,
        response_output_tokens: 200,
        response_id: Some("resp-retry-final".to_string()),
        ..Default::default()
    };
    let partial_failed_retry = LsModelUsage {
        input_tokens: 1_000,
        output_tokens: 40,
        response_output_tokens: 40,
        response_id: Some("resp-retry-partial".to_string()),
        ..Default::default()
    };
    let zero_retry = LsModelUsage::default();

    let step = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M467",
        Some(final_usage.clone()),
        vec![
            LsRetryInfo {
                usage: Some(zero_retry),
                retry_reason: Some("TIMEOUT".to_string()),
            },
            LsRetryInfo {
                usage: Some(partial_failed_retry),
                retry_reason: Some("MID_STREAM_RESET".to_string()),
            },
            LsRetryInfo {
                usage: Some(final_usage),
                retry_reason: None,
            },
        ],
        "2026-11-26T10:00:00Z",
        None,
        Some("2026-11-26T10:00:02Z"),
        None,
    );

    let batch = process_steps_slice(
        "conv-retries-1",
        None,
        4,
        &[step],
        &catalog,
        None,
        Utc::now(),
    );
    let NormalizedStepEntry::Planner { calls, .. } = &batch.entries[0] else {
        panic!("expected planner");
    };
    // Only the 2 non-zero retryInfos entries are emitted — NEVER summed with modelUsage.
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].event.request_id,
        "ls:conv-retries-1:4:1:1795687200000000"
    );
    assert_eq!(calls[0].event.output_tokens, 40);
    assert_eq!(
        calls[1].event.request_id,
        "ls:conv-retries-1:4:2:1795687200000000"
    );
    assert_eq!(calls[1].event.output_tokens, 200);
}

#[test]
fn three_tier_attribution_covers_catalog_response_header_and_providers() {
    let catalog = make_catalog();

    // 1. Companion BYOM via catalog
    let byom = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M335".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("r1".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(byom.source, "proxy");
    assert_eq!(byom.provider, "gemini");
    assert_eq!(byom.model, "gemini-4-hydrogen");
    assert_eq!(byom.variant_key, "MODEL_PLACEHOLDER_M335");

    // 2. Built-in Vertex Claude (26) with capital sessionID
    let claude = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M501".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_ANTHROPIC_VERTEX".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("sess-upper".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(claude.source, "builtin");
    assert_eq!(claude.provider, "antigravity");
    assert_eq!(claude.model, "claude-opus-5-5");

    // 3. Built-in Vertex OpenAI (31/32)
    let openai = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M601".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("32".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("sess-upper".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(openai.source, "builtin");
    assert_eq!(openai.provider, "antigravity");
    assert_eq!(openai.model, "gpt-5.2");

    // 3b. Built-in Claude/OpenAI without api_provider (fallback via MODEL_PROVIDER_* / model name)
    // must still resolve to antigravity/builtin.
    let claude_no_ap = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M501".to_string()),
            ..Default::default()
        },
        &LsModelUsage::default(),
        &catalog,
    );
    assert_eq!(claude_no_ap.source, "builtin");
    assert_eq!(claude_no_ap.provider, "antigravity");
    assert_eq!(claude_no_ap.model, "claude-opus-5-5");

    let openai_no_ap = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M601".to_string()),
            ..Default::default()
        },
        &LsModelUsage::default(),
        &catalog,
    );
    assert_eq!(openai_no_ap.source, "builtin");
    assert_eq!(openai_no_ap.provider, "antigravity");
    assert_eq!(openai_no_ap.model, "gpt-5.2");

    // 4. Consumer built-in: API_PROVIDER_GOOGLE_GEMINI (24) + capital sessionID -> builtin/antigravity!
    let consumer_builtin = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M467".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("24".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("sess-consumer".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(consumer_builtin.source, "builtin");
    assert_eq!(consumer_builtin.provider, "antigravity");
    assert_eq!(consumer_builtin.model, "gemini-4-neon");

    // 5. Direct public AI Studio: responseId + lowercase sessionId -> direct/gemini
    let direct = resolve_attribution(
        &LsStepMetadata {
            model_info: Some(LsModelInfo {
                model_name: Some("gemini-3.8-pro".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("r-direct".to_string()),
                session_id_lower: Some("lower-d".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(direct.source, "direct");
    assert_eq!(direct.provider, "gemini");
    assert_eq!(direct.model, "gemini-3.8-pro");

    // 6. Internal BYOM (326) with proxy fingerprint -> proxy/gemini
    let internal_byom = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_GOOGLE_GEMINI_INTERNAL_BYOM".to_string()),
            model_info: Some(LsModelInfo {
                model_url: Some("gemini-api://gemini-4-carbon".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_INTERNAL".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("r-byom".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(internal_byom.source, "proxy");
    assert_eq!(internal_byom.provider, "gemini");
    assert_eq!(internal_byom.model, "gemini-4-carbon");
}

#[test]
fn status_generating_locks_watermark_until_terminal() {
    let catalog = make_catalog();
    let done_step = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M467",
        Some(LsModelUsage {
            input_tokens: 100,
            output_tokens: 20,
            response_output_tokens: 20,
            ..Default::default()
        }),
        Vec::new(),
        "2026-11-26T10:00:00Z",
        None,
        Some("2026-11-26T10:00:01Z"),
        None,
    );
    let generating_step = make_planner_step(
        "CORTEX_STEP_STATUS_GENERATING",
        "MODEL_PLACEHOLDER_M467",
        None,
        Vec::new(),
        "2026-11-26T10:00:02Z",
        None,
        None,
        None,
    );
    let done_without_usage_or_completed = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M467",
        None,
        Vec::new(),
        "2026-11-26T10:00:03Z",
        None,
        None,
        None,
    );

    let batch = process_steps_slice(
        "conv-inflight-1",
        None,
        5,
        &[done_step.clone(), generating_step],
        &catalog,
        None,
        Utc::now(),
    );
    assert_eq!(batch.new_step_offset, 6);
    assert!(batch.hit_non_terminal);
    assert_eq!(batch.entries.len(), 1);

    let batch2 = process_steps_slice(
        "conv-inflight-1",
        None,
        6,
        &[done_without_usage_or_completed],
        &catalog,
        None,
        Utc::now(),
    );
    assert_eq!(batch2.new_step_offset, 6);
    assert!(batch2.hit_non_terminal);
    assert!(batch2.entries.is_empty());

    // Once step 6 completes, watermark advances cleanly to 7.
    let batch3 = process_steps_slice(
        "conv-inflight-1",
        None,
        6,
        std::slice::from_ref(&done_step),
        &catalog,
        None,
        Utc::now(),
    );
    assert_eq!(batch3.new_step_offset, 7);
    assert!(!batch3.hit_non_terminal);
    assert_eq!(batch3.entries.len(), 1);

    // CANCELED and ERROR planner steps without completed_at / model_usage (or metadata)
    // must be immediately terminal so they NEVER pin step_offset in an infinite loop.
    let canceled_step = make_planner_step(
        "CORTEX_STEP_STATUS_CANCELED",
        "MODEL_PLACEHOLDER_M467",
        None,
        Vec::new(),
        "2026-11-26T10:00:04Z",
        None,
        None,
        None,
    );
    let error_step = make_planner_step(
        "CORTEX_STEP_STATUS_ERROR",
        "MODEL_PLACEHOLDER_M467",
        None,
        Vec::new(),
        "2026-11-26T10:00:05Z",
        None,
        None,
        None,
    );
    let numeric_canceled_no_meta = LsTrajectoryStep {
        step_type: Some(STEP_TYPE_PLANNER_RESPONSE.to_string()),
        status: Some("5".to_string()),
        metadata: None,
    };
    let numeric_error_no_meta = LsTrajectoryStep {
        step_type: Some(STEP_TYPE_PLANNER_RESPONSE.to_string()),
        status: Some("4".to_string()),
        metadata: None,
    };
    let done_with_finished_at = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M467",
        None,
        Vec::new(),
        "2026-11-26T10:00:06Z",
        None,
        Some("2026-11-26T10:00:07Z"),
        None,
    );

    let batch4 = process_steps_slice(
        "conv-inflight-1",
        None,
        7,
        &[
            canceled_step,
            error_step,
            numeric_canceled_no_meta,
            numeric_error_no_meta,
            done_with_finished_at,
            done_step,
        ],
        &catalog,
        None,
        Utc::now(),
    );
    assert_eq!(batch4.new_step_offset, 13);
    assert!(!batch4.hit_non_terminal);
    assert_eq!(batch4.entries.len(), 1);
}

#[test]
fn checkpoint_compaction_and_effort_switch_and_subagent_fold_independently() {
    let catalog = make_catalog();
    let mk_usage = |uncached: u64, cached: u64, out: u64| {
        Some(LsModelUsage {
            input_tokens: uncached,
            cache_read_tokens: cached,
            output_tokens: out,
            response_output_tokens: out,
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some(format!("resp-{uncached}-{cached}-{out}")),
                ..Default::default()
            }),
            ..Default::default()
        })
    };

    let root_steps = vec![
        // 0: first turn M335 (Medium) -> cold_start=true, cache_break=false
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(1000, 0, 100),
            Vec::new(),
            "2026-11-26T10:00:00Z",
            None,
            Some("2026-11-26T10:00:01Z"),
            None,
        ),
        // 1: second turn M335 cached=0 (no checkpoint!) -> cold_start=false, cache_break=true
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(1200, 0, 100),
            Vec::new(),
            "2026-11-26T10:00:02Z",
            None,
            Some("2026-11-26T10:00:03Z"),
            None,
        ),
        // 2: CHECKPOINT compaction with its own summarizer usage
        LsTrajectoryStep {
            step_type: Some(STEP_TYPE_CHECKPOINT.to_string()),
            status: Some("CORTEX_STEP_STATUS_DONE".to_string()),
            metadata: Some(LsStepMetadata {
                created_at: Some("2026-11-26T10:00:04Z".to_string()),
                finished_generating_at: Some("2026-11-26T10:00:05Z".to_string()),
                generator_model: Some("MODEL_PLACEHOLDER_M467".to_string()),
                model_usage: Some(LsModelUsage {
                    input_tokens: 500,
                    output_tokens: 80,
                    response_output_tokens: 80,
                    api_provider: Some("API_PROVIDER_GOOGLE_VERTEX".to_string()),
                    response_header: Some(LsResponseHeaderFingerprint {
                        session_id_upper: Some("sess-cp".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        },
        // 3: post-compaction M335 cached=0 -> cold_start=true, cache_break=false!
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(800, 0, 90),
            Vec::new(),
            "2026-11-26T10:00:06Z",
            None,
            Some("2026-11-26T10:00:07Z"),
            None,
        ),
        // 4: effort-level switch M335 (Medium) -> M336 (High) cached=0 -> cold_start=true, cache_break=false!
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M336",
            mk_usage(900, 0, 110),
            Vec::new(),
            "2026-11-26T10:00:08Z",
            None,
            Some("2026-11-26T10:00:09Z"),
            None,
        ),
    ];

    let root_batch = process_steps_slice(
        "conv-root-001",
        None,
        0,
        &root_steps,
        &catalog,
        None,
        Utc::now(),
    );
    let mut root_fold = CascadeFoldState::new("traj-root".to_string(), 0);
    root_fold.apply_batch(&root_batch);

    assert_eq!(root_fold.recent_calls.len(), 5);
    assert_eq!(
        (
            root_fold.recent_calls[0].cold_start,
            root_fold.recent_calls[0].cache_break
        ),
        (true, false)
    );
    assert_eq!(
        (
            root_fold.recent_calls[1].cold_start,
            root_fold.recent_calls[1].cache_break
        ),
        (false, true)
    );
    // Checkpoint call
    assert_eq!(
        (
            root_fold.recent_calls[2].cold_start,
            root_fold.recent_calls[2].cache_break
        ),
        (false, false)
    );
    // Post-compaction turn -> cold_start, NOT cache_break
    assert_eq!(
        (
            root_fold.recent_calls[3].cold_start,
            root_fold.recent_calls[3].cache_break
        ),
        (true, false)
    );
    // Effort-level switch -> cold_start, NOT cache_break
    assert_eq!(
        (
            root_fold.recent_calls[4].cold_start,
            root_fold.recent_calls[4].cache_break
        ),
        (true, false)
    );

    // Subagent starts fresh on M335 with cached=0 -> cold_start=true, never triggers parent cache_break!
    let sub_step = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M335",
        mk_usage(600, 0, 70),
        Vec::new(),
        "2026-11-26T10:00:03Z",
        None,
        Some("2026-11-26T10:00:04Z"),
        None,
    );
    let sub_batch = process_steps_slice(
        "conv-sub-001",
        Some(&LsTrajectorySummary {
            trajectory_metadata: Some(LsTrajectoryMetadata {
                parent_conversation_id: Some("conv-root-001".to_string()),
                root_conversation_id: Some("conv-root-001".to_string()),
                nesting_depth: 1,
                project_id: None,
            }),
            ..Default::default()
        }),
        0,
        &[sub_step],
        &catalog,
        None,
        Utc::now(),
    );
    let mut sub_fold = CascadeFoldState::new("traj-sub".to_string(), 0);
    sub_fold.apply_batch(&sub_batch);
    assert!(sub_fold.recent_calls[0].cold_start);
    assert!(!sub_fold.recent_calls[0].cache_break);

    let merged = merge_cascade_folds(&[&root_fold, &sub_fold]);
    // Live telemetry (usage & recent_calls) is scoped strictly to the focused root fold.
    assert_eq!(merged.usage.requests, 5);
    assert_eq!(merged.usage.prompt_tokens, 4400);
    assert_eq!(merged.recent_calls.len(), 5);
    // Chronological timestamp_ms ordering preserved for focused root calls.
    for pair in merged.recent_calls.windows(2) {
        assert!(pair[0].timestamp_ms <= pair[1].timestamp_ms);
    }
    // Effort variants M335 & M336 aggregate into canonical base model "gemini-4-hydrogen",
    // rolling up both root and subagent calls into by_model.
    let hydrogen = merged
        .by_model
        .iter()
        .find(|m| m.model == "gemini-4-hydrogen")
        .expect("hydrogen rollup");
    assert_eq!(hydrogen.requests, 5);
    assert_eq!(
        hydrogen.subagent,
        Some(SubagentModelStats {
            requests: 1,
            input_tokens: 600,
            cached_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 70,
            reasoning_tokens: 0,
        })
    );
}

#[test]
fn merge_cascade_folds_tracks_root_only_subagent_only_and_mixed_subagent_stats() {
    let mut catalog = ModelCatalog::default();
    catalog.update(
        vec![
            LsModelConfig {
                label: Some("Gemini 4 Hydrogen".to_string()),
                model_id: Some("gemini-4-hydrogen".to_string()),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M335".to_string()),
                    alias: None,
                }),
                model_url: None,
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Gemini 4 Neon".to_string()),
                model_id: Some("gemini-4-neon".to_string()),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M338".to_string()),
                    alias: None,
                }),
                model_url: None,
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Gemini 4 Carbon".to_string()),
                model_id: Some("gemini-4-carbon".to_string()),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M339".to_string()),
                    alias: None,
                }),
                model_url: None,
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
        ],
        Instant::now(),
    );

    let mk_usage_cw =
        |total_input: u64, cache: u64, cache_write: u64, total_output: u64, reasoning: u64| {
            Some(LsModelUsage {
                input_tokens: total_input
                    .saturating_sub(cache)
                    .saturating_sub(cache_write),
                output_tokens: total_output,
                response_output_tokens: total_output.saturating_sub(reasoning),
                thinking_output_tokens: reasoning,
                cache_read_tokens: cache,
                cache_write_tokens: cache_write,
                api_provider: Some("API_PROVIDER_GOOGLE_VERTEX".to_string()),
                ..Default::default()
            })
        };
    let mk_usage = |total_input: u64, cache: u64, total_output: u64, reasoning: u64| {
        mk_usage_cw(total_input, cache, 0, total_output, reasoning)
    };

    // Root cascade uses Hydrogen (mixed) and Neon (root-only).
    let root_steps = vec![
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage_cw(1000, 400, 100, 120, 20),
            Vec::new(),
            "2026-11-26T10:00:00Z",
            None,
            Some("2026-11-26T10:00:01Z"),
            None,
        ),
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M338",
            mk_usage(500, 100, 50, 0),
            Vec::new(),
            "2026-11-26T10:00:02Z",
            None,
            Some("2026-11-26T10:00:03Z"),
            None,
        ),
    ];
    let root_batch = process_steps_slice(
        "conv-root-split",
        None,
        0,
        &root_steps,
        &catalog,
        None,
        Utc::now(),
    );
    let mut root_fold = CascadeFoldState::new("traj-root-split".to_string(), 0);
    root_fold.apply_batch(&root_batch);

    // Root-only snapshot: subagent must be None on all rows.
    let root_only = merge_cascade_folds(&[&root_fold]);
    assert_eq!(root_only.by_model.len(), 2);
    for row in &root_only.by_model {
        assert_eq!(row.subagent, None, "root-only row must have subagent=None");
    }

    // Subagent 1 uses Hydrogen (mixed) and Carbon (subagent-only).
    let sub_summary_1 = LsTrajectorySummary {
        trajectory_metadata: Some(LsTrajectoryMetadata {
            parent_conversation_id: Some("conv-root-split".to_string()),
            root_conversation_id: Some("conv-root-split".to_string()),
            nesting_depth: 1,
            project_id: None,
        }),
        ..Default::default()
    };
    let sub_steps_1 = vec![
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage_cw(2000, 1500, 250, 200, 50),
            Vec::new(),
            "2026-11-26T10:00:04Z",
            None,
            Some("2026-11-26T10:00:05Z"),
            None,
        ),
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M339",
            mk_usage(800, 600, 90, 10),
            Vec::new(),
            "2026-11-26T10:00:06Z",
            None,
            Some("2026-11-26T10:00:07Z"),
            None,
        ),
    ];
    let sub_batch_1 = process_steps_slice(
        "conv-sub-split-1",
        Some(&sub_summary_1),
        0,
        &sub_steps_1,
        &catalog,
        None,
        Utc::now(),
    );
    let mut sub_fold_1 = CascadeFoldState::new("traj-sub-split-1".to_string(), 0);
    sub_fold_1.apply_batch(&sub_batch_1);

    // Subagent-only snapshot: subagent equals top-level totals.
    let sub_only = merge_cascade_folds(&[&sub_fold_1]);
    let sub_only_carbon = sub_only
        .by_model
        .iter()
        .find(|m| m.model == "gemini-4-carbon")
        .expect("carbon row");
    assert_eq!(sub_only_carbon.requests, 1);
    assert_eq!(
        sub_only_carbon.subagent,
        Some(SubagentModelStats {
            requests: 1,
            input_tokens: 800,
            cached_tokens: 600,
            cache_write_tokens: 0,
            output_tokens: 80,
            reasoning_tokens: 10,
        })
    );

    // Subagent 2 also uses Hydrogen so we test multi-subagent accumulation.
    let sub_steps_2 = vec![make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M335",
        mk_usage(3000, 2500, 300, 40),
        Vec::new(),
        "2026-11-26T10:00:08Z",
        None,
        Some("2026-11-26T10:00:09Z"),
        None,
    )];
    let sub_batch_2 = process_steps_slice(
        "conv-sub-split-2",
        Some(&sub_summary_1),
        0,
        &sub_steps_2,
        &catalog,
        None,
        Utc::now(),
    );
    let mut sub_fold_2 = CascadeFoldState::new("traj-sub-split-2".to_string(), 0);
    sub_fold_2.apply_batch(&sub_batch_2);

    // Mixed merge: root + sub1 + sub2.
    let merged = merge_cascade_folds(&[&root_fold, &sub_fold_1, &sub_fold_2]);
    assert_eq!(merged.by_model.len(), 3);
    assert_eq!(merged.usage.cache_write_tokens, 100);

    // 1. Mixed same-model row (Hydrogen): total = root + sub1 + sub2, subagent = sub1 + sub2.
    let hydrogen = merged
        .by_model
        .iter()
        .find(|m| m.model == "gemini-4-hydrogen")
        .expect("hydrogen row");
    assert_eq!(hydrogen.requests, 3);
    assert_eq!(hydrogen.input_tokens, 6000);
    assert_eq!(hydrogen.cached_tokens, 4400);
    assert_eq!(hydrogen.cache_write_tokens, 350);
    assert_eq!(hydrogen.output_tokens, 510);
    assert_eq!(hydrogen.reasoning_tokens, 110);
    assert_eq!(
        hydrogen.subagent,
        Some(SubagentModelStats {
            requests: 2,
            input_tokens: 5000,
            cached_tokens: 4000,
            cache_write_tokens: 250,
            output_tokens: 410,
            reasoning_tokens: 90,
        })
    );

    // 2. Root-only row (Neon): subagent remains None.
    let neon = merged
        .by_model
        .iter()
        .find(|m| m.model == "gemini-4-neon")
        .expect("neon row");
    assert_eq!(neon.requests, 1);
    assert_eq!(neon.subagent, None);

    // 3. Subagent-only row (Carbon): subagent equals total.
    let carbon = merged
        .by_model
        .iter()
        .find(|m| m.model == "gemini-4-carbon")
        .expect("carbon row");
    assert_eq!(carbon.requests, 1);
    assert_eq!(
        carbon.subagent,
        Some(SubagentModelStats {
            requests: 1,
            input_tokens: 800,
            cached_tokens: 600,
            cache_write_tokens: 0,
            output_tokens: 80,
            reasoning_tokens: 10,
        })
    );
}

#[test]
fn revert_to_step_resets_watermark_and_invalidates_monitor_fold() {
    let boot = Utc::now();
    let mut state = CollectorState::new(
        boot,
        vec![LsSyncWatermark {
            cascade_id: "conv-revert-1".to_string(),
            trajectory_id: "traj-v1".to_string(),
            step_offset: 12,
            last_modified_utc: boot.to_rfc3339_opts(SecondsFormat::Secs, true),
            updated_at_utc: boot.to_rfc3339_opts(SecondsFormat::Secs, true),
        }],
        Vec::new(),
        None,
    );
    state.boot_settled = true;
    state.monitor_cache.insert(
        "conv-revert-1".to_string(),
        CascadeFoldState::new("traj-v1".to_string(), 12),
    );

    // Revert changes trajectory_id and shrinks step_count from 12 -> 6.
    let mut updates = HashMap::new();
    updates.insert(
        "conv-revert-1".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-v2".to_string()),
            step_count: 6,
            ..Default::default()
        },
    );
    let enqueued = state.apply_live_delta(
        LsSummaryDelta {
            updates,
            deletes: Vec::new(),
        },
        5,
        false,
    );
    assert_eq!(enqueued, 1);
    assert!(
        !state.monitor_cache.contains_key("conv-revert-1"),
        "revert must invalidate monitor fold cache"
    );
    let dirty = state
        .dirty_cascades
        .get("conv-revert-1")
        .expect("enqueued dirty");
    assert_eq!(dirty.start_offset, 0);
    assert!(dirty.reset_fold);
}

#[test]
fn revert_to_step_without_response_id_avoids_duplicates_and_persists_new_turn() {
    let catalog = make_catalog();
    let tmp = TempDir::new().expect("tmp");
    let sink = SqliteUsageSink::new(tmp.path().join("usage")).expect("sink");
    let cid = "conv-revert-no-respid-1";

    let make_vertex_claude_step = |created_at: &str, finished_at: &str, inp: u64, out: u64| {
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M501",
            Some(LsModelUsage {
                model: Some("MODEL_PLACEHOLDER_M501".to_string()),
                input_tokens: inp,
                output_tokens: out,
                response_output_tokens: out,
                api_provider: Some("API_PROVIDER_ANTHROPIC_VERTEX".to_string()),
                // Intentionally omit response_id (e.g., Vertex Claude / CHECKPOINT with sessionID only).
                response_id: None,
                response_header: Some(LsResponseHeaderFingerprint {
                    session_id_upper: Some("sess-claude-vertex".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            Vec::new(),
            created_at,
            None,
            Some(finished_at),
            Some(finished_at),
        )
    };

    let collect_events = |batch: &ProcessedStepsBatch| -> Vec<UsageEvent> {
        batch
            .entries
            .iter()
            .flat_map(|entry| match entry {
                NormalizedStepEntry::Checkpoint { calls, .. }
                | NormalizedStepEntry::Planner { calls, .. } => {
                    calls.iter().map(|c| c.event.clone()).collect::<Vec<_>>()
                }
            })
            .collect()
    };

    let pre_step0 =
        make_vertex_claude_step("2026-11-26T10:00:00Z", "2026-11-26T10:00:01Z", 1_000, 100);
    let pre_step1 =
        make_vertex_claude_step("2026-11-26T10:01:00Z", "2026-11-26T10:01:01Z", 1_500, 150);

    let summary_v1 = LsTrajectorySummary {
        trajectory_id: Some("traj-v1".to_string()),
        step_count: 2,
        ..Default::default()
    };
    let batch_v1 = process_steps_slice(
        cid,
        Some(&summary_v1),
        0,
        &[pre_step0.clone(), pre_step1],
        &catalog,
        None,
        Utc::now(),
    );
    let events_v1 = collect_events(&batch_v1);
    assert_eq!(events_v1.len(), 2);
    assert!(events_v1.iter().all(|e| e.response_id.is_none()));
    let affected_v1 = sink
        .record_batch_checked(&events_v1, None)
        .expect("persist v1");
    assert_eq!(affected_v1, 2);

    // Case 1: RevertToStep creates a new trajectory_id ("traj-v2") and replays unchanged pre_step0
    // alongside a brand-new post-revert step at reused index 1 (both lacking response_id).
    let post_step1_v2 =
        make_vertex_claude_step("2026-11-26T10:02:00Z", "2026-11-26T10:02:01Z", 2_000, 200);
    let summary_v2 = LsTrajectorySummary {
        trajectory_id: Some("traj-v2".to_string()),
        step_count: 2,
        ..Default::default()
    };
    let batch_v2 = process_steps_slice(
        cid,
        Some(&summary_v2),
        0,
        &[pre_step0.clone(), post_step1_v2],
        &catalog,
        None,
        Utc::now(),
    );
    let events_v2 = collect_events(&batch_v2);
    assert_eq!(events_v2[0].request_id, events_v1[0].request_id);
    assert_ne!(events_v2[1].request_id, events_v1[1].request_id);
    let affected_v2 = sink
        .record_batch_checked(&events_v2, None)
        .expect("persist v2");
    assert_eq!(
        affected_v2, 1,
        "unchanged pre-revert step 0 must not duplicate; only new step 1 must insert"
    );

    // Case 2: In-place revert keeps the SAME trajectory_id ("traj-v2") while replacing step 1
    // with a newer turn at the same step index.
    let post_step1_inplace =
        make_vertex_claude_step("2026-11-26T10:03:00Z", "2026-11-26T10:03:01Z", 2_500, 250);
    let batch_v3 = process_steps_slice(
        cid,
        Some(&summary_v2),
        0,
        &[pre_step0, post_step1_inplace],
        &catalog,
        None,
        Utc::now(),
    );
    let events_v3 = collect_events(&batch_v3);
    assert_eq!(events_v3[0].request_id, events_v1[0].request_id);
    assert_ne!(events_v3[1].request_id, events_v2[1].request_id);
    let affected_v3 = sink
        .record_batch_checked(&events_v3, None)
        .expect("persist v3");
    assert_eq!(
        affected_v3, 1,
        "in-place revert with unchanged trajectory_id must still persist new post-revert step"
    );

    let all_rows = sink.read_all_events().expect("read_all_events");
    assert_eq!(all_rows.len(), 4);
    let total_input: u64 = all_rows.iter().map(|e| e.input_tokens).sum();
    let total_output: u64 = all_rows.iter().map(|e| e.output_tokens).sum();
    assert_eq!(total_input, 7_000);
    assert_eq!(total_output, 700);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_frame_initial_snapshot_settle_issues_zero_cold_backfill_step_calls() {
    let steps_calls = Arc::new(AtomicUsize::new(0));
    let steps_calls_srv = Arc::clone(&steps_calls);

    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async { axum::Json(serde_json::json!({ "clientModelConfigs": [] })) }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move || {
                let count = Arc::clone(&steps_calls_srv);
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({ "steps": [] }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(|| async move {
                let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(8);
                tokio::spawn(async move {
                    // Send 3 separate multi-frame snapshot chunks (simulating 12x100 live LS frames).
                    for frame_idx in 0..3 {
                        let payload = serde_json::json!({
                            "updates": {
                                format!("hist-conv-{frame_idx:04}"): {
                                    "trajectoryId": format!("traj-hist-{frame_idx}"),
                                    "stepCount": 40,
                                    "createdTime": "2026-01-01T00:00:00Z",
                                    "lastModifiedTime": "2026-01-01T00:05:00Z"
                                }
                            }
                        });
                        let bytes =
                            encode_connect_frame(0x00, &serde_json::to_vec(&payload).unwrap());
                        if tx.send(Ok(bytes)).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    // Keep stream open quietly past the idle settle window.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                });

                let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                });
                let mut resp = Response::new(Body::from_stream(stream));
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/connect+json"),
                );
                resp
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let cfg = LsCollectorConfig {
        snapshot_settle_idle: Duration::from_millis(60),
        snapshot_settle_max: Duration::from_millis(400),
        cascade_debounce: Duration::from_millis(20),
        ..Default::default()
    };
    let handle = spawn_ls_collector(client, sink, cfg, shutdown_rx);

    // Wait until settled (3 frames * 10ms + 60ms idle ~ 90ms).
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if handle.inner.state.lock().await.boot_settled {
            break;
        }
        assert!(Instant::now() < deadline, "collector failed to settle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // All 3 historical cascades seeded in boot_baselines with ZERO Steps RPC calls!
    {
        let guard = handle.inner.state.lock().await;
        assert_eq!(guard.boot_baselines.len(), 3);
        assert!(guard.dirty_cascades.is_empty());
    }
    assert_eq!(steps_calls.load(Ordering::SeqCst), 0);

    let _ = shutdown_tx.send(true);
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn circuit_breaker_ignores_single_steps_404_but_trips_on_discovery_permission_denied() {
    // Case 1: Single GetCascadeTrajectorySteps 404 MUST NOT trip circuit breaker.
    let router_steps_404 = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async { axum::Json(serde_json::json!({ "clientModelConfigs": [] })) }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(|| async { StatusCode::NOT_FOUND }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(|| async {
                let mut resp = Response::new(Body::from(encode_connect_frame(0x00, b"{}")));
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/connect+json"),
                );
                resp
            }),
        );

    let l1 = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let p1 = l1.local_addr().expect("addr").port();
    let s1 = tokio::spawn(async move {
        let _ = axum::serve(l1, router_steps_404).await;
    });
    tokio::task::yield_now().await;

    let tmp1 = TempDir::new().expect("tmp1");
    let sink1 = Arc::new(SqliteUsageSink::new(tmp1.path().join("usage")).expect("sink1"));
    let c1 = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{p1}")).expect("ep1"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("c1");
    let (tx1, rx1) = watch::channel(false);
    let h1 = spawn_ls_collector(c1, sink1, LsCollectorConfig::default(), rx1);
    let snap1 = h1.session_stats(Some("deleted-cascade-999")).await;
    assert!(
        snap1.is_some(),
        "single Steps 404 must NOT trip circuit breaker"
    );
    assert!(h1.is_active().await);
    let _ = tx1.send(true);
    s1.abort();

    // Case 2: Discovery/Catalog PermissionDenied MUST trip circuit breaker and fail open.
    let router_denied = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async { StatusCode::FORBIDDEN }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(|| async { StatusCode::FORBIDDEN }),
        );

    let l2 = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let p2 = l2.local_addr().expect("addr").port();
    let s2 = tokio::spawn(async move {
        let _ = axum::serve(l2, router_denied).await;
    });
    tokio::task::yield_now().await;

    let tmp2 = TempDir::new().expect("tmp2");
    let sink2 = Arc::new(SqliteUsageSink::new(tmp2.path().join("usage")).expect("sink2"));
    let c2 = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{p2}")).expect("ep2"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("c2");
    let (tx2, rx2) = watch::channel(false);
    let h2 = spawn_ls_collector(c2, sink2, LsCollectorConfig::default(), rx2);
    let deadline = Instant::now() + Duration::from_secs(2);
    while h2.is_active().await {
        assert!(
            Instant::now() < deadline,
            "circuit breaker did not trip on PermissionDenied"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        h2.session_stats(Some("any-conv-123456")).await.is_none(),
        "session_stats must fail open (None) when circuit breaker is open"
    );
    let _ = tx2.send(true);
    s2.abort();
}

#[test]
fn per_port_advisory_lock_blocks_second_holder_without_unlinking() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    let lock1 = PerPortCollectorLock::try_acquire(&usage_dir, 64482)
        .expect("lock1")
        .expect("first lock acquired");
    assert!(lock1.path().exists());

    let lock2 = PerPortCollectorLock::try_acquire(&usage_dir, 64482).expect("lock2");
    assert!(lock2.is_none(), "second holder for same port must get None");

    let lock_other_port = PerPortCollectorLock::try_acquire(&usage_dir, 64483)
        .expect("other port")
        .expect("distinct port lock acquired");
    drop(lock_other_port);

    let lock_path = lock1.path().to_path_buf();
    drop(lock1);
    assert!(lock_path.exists(), "lock file must not be unlinked on drop");

    let lock3 = PerPortCollectorLock::try_acquire(&usage_dir, 64482)
        .expect("lock3")
        .expect("re-acquired after drop");
    drop(lock3);
}

#[test]
fn merge_cascade_folds_uses_focused_fold_max_context_tokens_only() {
    let mut focused = CascadeFoldState::new("traj-root".to_string(), 1);
    focused.max_context_tokens = Some(512_000);
    let mut descendant = CascadeFoldState::new("traj-sub".to_string(), 1);
    descendant.max_context_tokens = Some(200_000);

    let merged = merge_cascade_folds(&[&focused, &descendant]);
    assert_eq!(merged.max_context_tokens, Some(512_000));

    focused.max_context_tokens = None;
    let merged_none = merge_cascade_folds(&[&focused, &descendant]);
    assert_eq!(merged_none.max_context_tokens, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn focused_cascade_generator_metadata_incremental_offset_model_switch_and_subagent_isolation()
{
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct MockState {
        root_steps: Vec<serde_json::Value>,
        sub_steps: Vec<serde_json::Value>,
        root_gen_meta: Vec<serde_json::Value>,
        gen_meta_calls: Vec<(String, u32)>,
    }

    let mk_step = |tokens: u64, sid: &str| {
        serde_json::json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "createdAt": "2026-11-26T10:00:00Z",
                "finishedGeneratingAt": "2026-11-26T10:00:01Z",
                "generatorModel": "MODEL_PLACEHOLDER_M501",
                "modelUsage": {
                    "inputTokens": tokens.to_string(),
                    "cacheReadTokens": "0",
                    "outputTokens": "100",
                    "responseOutputTokens": "100",
                    "apiProvider": "API_PROVIDER_ANTHROPIC_VERTEX",
                    "responseHeader": { "sessionID": sid }
                }
            }
        })
    };

    let mk_gen = |max_ctx: Option<u64>| match max_ctx {
        Some(n) => serde_json::json!({
            "chatModel": {
                "chatStartMetadata": {
                    "contextWindowMetadata": { "maxContextTokens": n.to_string() }
                }
            }
        }),
        None => serde_json::json!({ "chatModel": {} }),
    };

    let state = Arc::new(StdMutex::new(MockState {
        root_steps: vec![mk_step(1000, "s1")],
        sub_steps: vec![mk_step(500, "sub1")],
        root_gen_meta: vec![mk_gen(Some(512_000))],
        gen_meta_calls: Vec::new(),
    }));
    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let delta_rx = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let send_summaries = |tx: &tokio::sync::mpsc::UnboundedSender<Vec<u8>>, root_count: u32| {
        let payload = serde_json::json!({
            "updates": {
                "root-conv": {
                    "trajectoryId": "traj-root",
                    "stepCount": root_count,
                    "status": "CASCADE_RUN_STATUS_IDLE"
                },
                "sub-conv": {
                    "trajectoryId": "traj-sub",
                    "stepCount": 1,
                    "status": "CASCADE_RUN_STATUS_IDLE",
                    "trajectoryMetadata": {
                        "parentConversationId": "root-conv"
                    }
                }
            }
        });
        let _ = tx.send(encode_connect_frame(0x00, payload.to_string().as_bytes()));
    };
    send_summaries(&delta_tx, 1);

    let st_steps = Arc::clone(&state);
    let st_gen = Arc::clone(&state);
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "Gemini 4 Neon",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelId": "gemini-4-neon"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&st_steps);
                async move {
                    let cid = req["cascadeId"].as_str().unwrap_or("");
                    let off = req["stepOffset"].as_u64().unwrap_or(0) as usize;
                    let guard = st.lock().unwrap();
                    let src = if cid == "root-conv" {
                        &guard.root_steps
                    } else {
                        &guard.sub_steps
                    };
                    let slice = if off < src.len() { &src[off..] } else { &[] };
                    axum::Json(serde_json::json!({ "steps": slice }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&st_gen);
                async move {
                    let cid = req["cascadeId"].as_str().unwrap_or("").to_string();
                    let off = req["generatorMetadataOffset"].as_u64().unwrap_or(0) as u32;
                    let mut guard = st.lock().unwrap();
                    guard.gen_meta_calls.push((cid.clone(), off));
                    let off_usize = off as usize;
                    let slice = if cid == "root-conv" && off_usize < guard.root_gen_meta.len() {
                        guard.root_gen_meta[off_usize..].to_vec()
                    } else {
                        Vec::new()
                    };
                    axum::Json(serde_json::json!({ "generatorMetadata": slice }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(move || {
                let rx_slot = Arc::clone(&delta_rx);
                async move {
                    let rx = rx_slot.lock().await.take().expect("single stream");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|frame| {
                            (Ok::<_, std::io::Error>(axum::body::Bytes::from(frame)), rx)
                        })
                    });
                    let mut resp = Response::new(Body::from_stream(stream));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (tx, rx) = watch::channel(false);
    let handle = spawn_ls_collector(client, sink, LsCollectorConfig::default(), rx);

    // Wait until initial summary frame is processed so sub-conv is known as a descendant.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = handle
            .session_stats(Some("root-conv"))
            .await
            .expect("stats");
        let total_model_reqs: u64 = snap.by_model.iter().map(|m| m.requests).sum();
        if snap.usage.requests == 1 {
            assert_eq!(snap.usage.prompt_tokens, 1000);
            assert_eq!(snap.recent_calls.len(), 1);
            assert_eq!(snap.max_context_tokens, Some(512_000));
            assert_eq!(
                total_model_reqs, 1,
                "the focused cascade is the only one hydrated"
            );
            assert_eq!(snap.by_model[0].subagent, None);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the focused cascade"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Only root-conv was queried for generator metadata (never sub-conv), at offset 0.
    assert_eq!(
        state.lock().unwrap().gen_meta_calls,
        vec![("root-conv".to_string(), 0)]
    );

    // Idle poll issues zero extra generator metadata RPCs.
    let idle_snap = handle
        .session_stats(Some("root-conv"))
        .await
        .expect("idle stats");
    assert_eq!(idle_snap.max_context_tokens, Some(512_000));
    assert_eq!(state.lock().unwrap().gen_meta_calls.len(), 1);

    // Global session_stats(None) must return None for max_context_tokens.
    let global_snap = handle.session_stats(None).await.expect("global stats");
    assert_eq!(global_snap.max_context_tokens, None);

    // Turn 2: model switch to 200K + a trailing entry with missing/zero maxContextTokens (must not clobber).
    {
        let mut guard = state.lock().unwrap();
        guard.root_steps.push(mk_step(2000, "s2"));
        guard.root_gen_meta.push(mk_gen(Some(200_000)));
        guard.root_gen_meta.push(mk_gen(Some(0)));
        guard.root_gen_meta.push(mk_gen(None));
    }
    send_summaries(&delta_tx, 2);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = handle
            .session_stats(Some("root-conv"))
            .await
            .expect("turn2 stats");
        if snap.max_context_tokens == Some(200_000) {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for 200K");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        state.lock().unwrap().gen_meta_calls,
        vec![("root-conv".to_string(), 0), ("root-conv".to_string(), 1)]
    );

    // RevertToStep: step_count drops from 2 -> 1; offset resets to 0 and window reverts to 512K.
    {
        let mut guard = state.lock().unwrap();
        guard.root_steps.truncate(1);
        guard.root_gen_meta.truncate(1);
    }
    send_summaries(&delta_tx, 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = handle
            .session_stats(Some("root-conv"))
            .await
            .expect("reverted stats");
        if snap.max_context_tokens == Some(512_000) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for revert to 512K"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        state.lock().unwrap().gen_meta_calls.last(),
        Some(&("root-conv".to_string(), 0))
    );

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[test]
fn merge_cascade_folds_excludes_subagent_from_usage_and_recent_calls_and_prevents_eviction() {
    let catalog = make_catalog();
    let mk_usage = |uncached: u64, cached: u64, out: u64, id: &str| {
        Some(LsModelUsage {
            input_tokens: uncached,
            cache_read_tokens: cached,
            output_tokens: out,
            response_output_tokens: out,
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some(id.to_string()),
                ..Default::default()
            }),
            ..Default::default()
        })
    };

    let root_steps = vec![
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(1000, 0, 100, "root-1"),
            Vec::new(),
            "2026-11-26T10:00:00Z",
            None,
            Some("2026-11-26T10:00:01Z"),
            None,
        ),
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(200, 800, 150, "root-2"),
            Vec::new(),
            "2026-11-26T10:00:02Z",
            None,
            Some("2026-11-26T10:00:03Z"),
            None,
        ),
    ];
    let root_batch = process_steps_slice(
        "conv-root-evict",
        None,
        0,
        &root_steps,
        &catalog,
        None,
        Utc::now(),
    );
    let mut root_fold = CascadeFoldState::new("traj-root-evict".to_string(), 0);
    root_fold.apply_batch(&root_batch);

    // Sub-agent produces more than MAX_RECENT_CALLS later uncached calls (which would evict
    // every root call and trigger cache_break if interleaved into recent_calls).
    let sub_call_count = MAX_RECENT_CALLS + 5;
    let sub_steps: Vec<LsTrajectoryStep> = (0..sub_call_count)
        .map(|i| {
            let sec = 10 + i;
            let created = format!("2026-11-26T10:{:02}:{:02}Z", sec / 60, sec % 60);
            let finished = format!("2026-11-26T10:{:02}:{:02}Z", (sec + 1) / 60, (sec + 1) % 60);
            make_planner_step(
                "CORTEX_STEP_STATUS_DONE",
                "MODEL_PLACEHOLDER_M335",
                mk_usage(500, 0, 50, &format!("sub-{i}")),
                Vec::new(),
                &created,
                None,
                Some(&finished),
                None,
            )
        })
        .collect();
    let sub_summary = LsTrajectorySummary {
        trajectory_metadata: Some(LsTrajectoryMetadata {
            parent_conversation_id: Some("conv-root-evict".to_string()),
            root_conversation_id: Some("conv-root-evict".to_string()),
            nesting_depth: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    let sub_batch = process_steps_slice(
        "conv-sub-evict",
        Some(&sub_summary),
        0,
        &sub_steps,
        &catalog,
        None,
        Utc::now(),
    );
    let mut sub_fold = CascadeFoldState::new("traj-sub-evict".to_string(), 0);
    sub_fold.apply_batch(&sub_batch);

    let merged = merge_cascade_folds(&[&root_fold, &sub_fold]);

    // Usage and recent_calls must reflect ONLY the focused root fold.
    assert_eq!(merged.usage.requests, 2);
    assert_eq!(merged.usage.prompt_tokens, 2000);
    assert_eq!(merged.usage.cached_tokens, 800);
    assert_eq!(merged.usage.output_tokens, 250);
    assert!((merged.usage.cache_hit_ratio - 0.4).abs() < 1e-9);
    assert_eq!(merged.recent_calls.len(), 2);
    assert!(merged.recent_calls[0].cold_start);
    assert!(!merged.recent_calls[0].cache_break);
    assert!(!merged.recent_calls[1].cold_start);
    assert!(!merged.recent_calls[1].cache_break);
    assert_eq!(merged.recent_calls[1].cached_tokens, 800);

    // by_model must still roll up both main and sub-agent calls.
    let row = merged
        .by_model
        .iter()
        .find(|m| m.model == "gemini-4-hydrogen")
        .expect("hydrogen rollup");
    assert_eq!(row.requests, 2 + sub_call_count as u64);
    assert_eq!(row.input_tokens, 2000 + 500 * sub_call_count as u64);
    assert_eq!(
        row.subagent,
        Some(SubagentModelStats {
            requests: sub_call_count as u64,
            input_tokens: 500 * sub_call_count as u64,
            cached_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 50 * sub_call_count as u64,
            reasoning_tokens: 0,
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_stats_hydrates_only_the_focused_cascade_and_never_rolls_up_descendants() {
    let mk_step =
        |uncached: u64, cached: u64, out: u64, ts_start: &str, ts_end: &str, sid: &str| {
            serde_json::json!({
                "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                "status": "CORTEX_STEP_STATUS_DONE",
                "metadata": {
                    "createdAt": ts_start,
                    "finishedGeneratingAt": ts_end,
                    "generatorModel": "MODEL_PLACEHOLDER_M501",
                    "modelUsage": {
                        "inputTokens": uncached.to_string(),
                        "cacheReadTokens": cached.to_string(),
                        "outputTokens": out.to_string(),
                        "responseOutputTokens": out.to_string(),
                        "apiProvider": "API_PROVIDER_ANTHROPIC_VERTEX",
                        "responseHeader": { "sessionID": sid }
                    }
                }
            })
        };

    let root_steps = Arc::new(vec![mk_step(
        600,
        400,
        120,
        "2026-11-26T10:00:00Z",
        "2026-11-26T10:00:01Z",
        "s-root-1",
    )]);
    let sub_steps = Arc::new(vec![
        mk_step(
            500,
            0,
            60,
            "2026-11-26T10:00:02Z",
            "2026-11-26T10:00:03Z",
            "s-sub-1",
        ),
        mk_step(
            500,
            0,
            70,
            "2026-11-26T10:00:04Z",
            "2026-11-26T10:00:05Z",
            "s-sub-2",
        ),
    ]);

    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let delta_rx = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));
    let init_payload = serde_json::json!({
        "updates": {
            "root-conv": {
                "trajectoryId": "traj-root",
                "stepCount": 1,
                "status": "CASCADE_RUN_STATUS_IDLE"
            },
            "sub-conv": {
                "trajectoryId": "traj-sub",
                "stepCount": 2,
                "status": "CASCADE_RUN_STATUS_IDLE",
                "trajectoryMetadata": {
                    "parentConversationId": "root-conv",
                    "rootConversationId": "root-conv",
                    "nestingDepth": 1
                }
            }
        }
    });
    let _ = delta_tx.send(encode_connect_frame(
        0x00,
        init_payload.to_string().as_bytes(),
    ));

    let root_steps_c = Arc::clone(&root_steps);
    let sub_steps_c = Arc::clone(&sub_steps);
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "Gemini 4 Neon",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelId": "gemini-4-neon"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let root_steps = Arc::clone(&root_steps_c);
                let sub_steps = Arc::clone(&sub_steps_c);
                async move {
                    let cid = req["cascadeId"].as_str().unwrap_or("");
                    let off = req["stepOffset"].as_u64().unwrap_or(0) as usize;
                    let src = if cid == "root-conv" {
                        &root_steps
                    } else {
                        &sub_steps
                    };
                    let slice = if off < src.len() { &src[off..] } else { &[] };
                    axum::Json(serde_json::json!({ "steps": slice }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(|| async { axum::Json(serde_json::json!({ "generatorMetadata": [] })) }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(move || {
                let rx_slot = Arc::clone(&delta_rx);
                async move {
                    let rx = rx_slot.lock().await.take().expect("single stream");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|frame| {
                            (Ok::<_, std::io::Error>(axum::body::Bytes::from(frame)), rx)
                        })
                    });
                    let mut resp = Response::new(Body::from_stream(stream));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (tx, rx) = watch::channel(false);
    let handle = spawn_ls_collector(client, sink, LsCollectorConfig::default(), rx);

    // 1. Focused on root-conv: the live gauges and `by_model` describe that cascade
    //    alone. Descendants are no longer hydrated or summed here — their totals come
    //    from `usage.db`.
    let deadline = Instant::now() + Duration::from_secs(2);
    let root_snap = loop {
        let snap = handle
            .session_stats(Some("root-conv"))
            .await
            .expect("root stats");
        if snap.usage.requests == 1 {
            break snap;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the focused cascade"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };
    assert_eq!(root_snap.usage.requests, 1);
    assert_eq!(root_snap.usage.prompt_tokens, 1000);
    assert_eq!(root_snap.usage.cached_tokens, 400);
    assert_eq!(root_snap.usage.output_tokens, 120);
    assert!((root_snap.usage.cache_hit_ratio - 0.4).abs() < 1e-9);
    assert_eq!(root_snap.recent_calls.len(), 1);
    assert_eq!(root_snap.recent_calls[0].input_tokens, 1000);
    assert_eq!(root_snap.by_model.len(), 1);
    assert_eq!(root_snap.by_model[0].requests, 1);
    assert_eq!(root_snap.by_model[0].input_tokens, 1000);
    assert_eq!(
        root_snap.by_model[0].subagent, None,
        "the fold no longer rolls descendants into the focused row"
    );

    // 2. Unfiltered session_stats(None) with both root and sub-agent cached: the root
    //    folds are the primary ones, and nothing is rolled up into them.
    let global_snap = handle.session_stats(None).await.expect("global stats");
    assert_eq!(global_snap.max_context_tokens, None);
    assert_eq!(global_snap.usage.requests, 1);
    assert_eq!(global_snap.usage.prompt_tokens, 1000);
    assert_eq!(global_snap.recent_calls.len(), 1);
    assert_eq!(global_snap.by_model.len(), 1);
    assert_eq!(global_snap.by_model[0].requests, 1);
    assert_eq!(global_snap.by_model[0].subagent, None);

    // 3. Direct sub-agent focus: usage, recent_calls, and by_model reflect sub-conv only.
    let sub_snap = handle
        .session_stats(Some("sub-conv"))
        .await
        .expect("sub stats");
    assert_eq!(sub_snap.usage.requests, 2);
    assert_eq!(sub_snap.usage.prompt_tokens, 1000);
    assert_eq!(sub_snap.usage.cached_tokens, 0);
    assert_eq!(sub_snap.usage.output_tokens, 130);
    assert_eq!(sub_snap.recent_calls.len(), 2);
    assert_eq!(sub_snap.by_model.len(), 1);
    assert_eq!(sub_snap.by_model[0].requests, 2);
    // Deliberately not asserting the row's `subagent` slice: it is set from the parent
    // edge known at ingestion time, so it is present only when the summary arrived
    // before the step. Nothing reads it for a total any more — the scope contract is
    // the row's own counts and that only this cascade is present.

    // 4. Unfiltered session_stats(None) fallback when ONLY sub-agent folds exist in monitor_cache.
    {
        let mut guard = handle.inner.state.lock().await;
        guard.monitor_cache.remove("root-conv");
    }
    let sub_only_global = handle
        .session_stats(None)
        .await
        .expect("sub-only global stats");
    assert_eq!(sub_only_global.max_context_tokens, None);
    assert_eq!(sub_only_global.usage.requests, 2);
    assert_eq!(sub_only_global.usage.prompt_tokens, 1000);
    assert_eq!(sub_only_global.recent_calls.len(), 2);
    assert_eq!(sub_only_global.by_model.len(), 1);
    assert_eq!(sub_only_global.by_model[0].requests, 2);

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generator_metadata_error_fails_open_without_tripping_circuit_breaker() {
    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        let router = Router::new()
            .route(
                "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
                post(|| async {
                    axum::Json(serde_json::json!({
                        "clientModelConfigs": [{
                            "label": "Gemini 4 Neon",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                            "provider": "MODEL_PROVIDER_GOOGLE",
                            "modelId": "gemini-4-neon"
                        }]
                    }))
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
                post(|| async {
                    axum::Json(serde_json::json!({
                        "steps": [{
                            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                            "status": "CORTEX_STEP_STATUS_DONE",
                            "metadata": {
                                "createdAt": "2026-11-26T10:00:00Z",
                                "finishedGeneratingAt": "2026-11-26T10:00:01Z",
                                "generatorModel": "MODEL_PLACEHOLDER_M501",
                                "modelUsage": {
                                    "inputTokens": "1000",
                                    "cacheReadTokens": "500",
                                    "outputTokens": "100",
                                    "responseOutputTokens": "100",
                                    "apiProvider": "API_PROVIDER_ANTHROPIC_VERTEX",
                                    "responseHeader": { "sessionID": "s-err" }
                                }
                            }
                        }]
                    }))
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
                post(move || async move { status }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
                post(|| async {
                    let mut resp = Response::new(Body::from(encode_connect_frame(0x00, b"{}")));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        let tmp = TempDir::new().expect("tmp");
        let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
        let client = LsClient::new(
            LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
            CsrfToken::parse(TEST_CSRF).expect("csrf"),
        )
        .expect("client");
        let (tx, rx) = watch::channel(false);
        let handle = spawn_ls_collector(client, sink, LsCollectorConfig::default(), rx);

        let snap = handle
            .session_stats(Some("conv-fail-open"))
            .await
            .expect("stats must still succeed on generator metadata error");
        assert_eq!(snap.usage.requests, 1);
        assert_eq!(snap.max_context_tokens, None);
        assert!(
            handle.is_active().await,
            "generator metadata {status} must NOT trip circuit breaker"
        );

        let _ = tx.send(true);
        srv.abort();
    }
}

#[test]
fn consistent_provider_model_normalization_across_builtin_gemini_proxy_and_codex_xhigh() {
    assert_eq!(
        canonicalize_model_id("companion/gpt-6.2-astra-xhigh"),
        "gpt-6.2-astra"
    );
    assert_eq!(
        canonicalize_model_id("companion/gpt-6.2-astra-high"),
        "gpt-6.2-astra"
    );
    assert_eq!(
        canonicalize_model_id("companion/gemini-4-hydrogen-xhigh"),
        "gemini-4-hydrogen"
    );

    let mut catalog = ModelCatalog::default();
    catalog.update(
        vec![
            LsModelConfig {
                label: Some("Gemini 4 Neon".to_string()),
                model_or_alias: Some(companion_providers::LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M501".to_string()),
                    alias: None,
                }),
                model_id: Some("gemini-4-neon".to_string()),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: None,
                ..Default::default()
            },
            LsModelConfig {
                label: Some("Gemini 4 Hydrogen (High)".to_string()),
                model_or_alias: Some(companion_providers::LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M601".to_string()),
                    alias: None,
                }),
                model_id: Some("companion/gemini-4-hydrogen-high".to_string()),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gemini-4-hydrogen".to_string()),
                ..Default::default()
            },
            LsModelConfig {
                label: Some("GPT 6.2 Astra (Extra High)".to_string()),
                model_or_alias: Some(companion_providers::LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M701".to_string()),
                    alias: None,
                }),
                model_id: Some("companion/gpt-6.2-astra-xhigh".to_string()),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gpt-6.2-astra".to_string()),
                ..Default::default()
            },
            LsModelConfig {
                label: Some("GPT 5.2 (Vertex)".to_string()),
                model_or_alias: Some(companion_providers::LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M801".to_string()),
                    alias: None,
                }),
                model_id: Some("gpt-5.2".to_string()),
                provider: Some("MODEL_PROVIDER_OPENAI".to_string()),
                model_url: None,
                ..Default::default()
            },
        ],
        Instant::now(),
    );

    // 1. Built-in Gemini
    let builtin_meta = LsStepMetadata {
        generator_model: Some("MODEL_PLACEHOLDER_M501".to_string()),
        ..Default::default()
    };
    let builtin_usage = LsModelUsage {
        api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
        ..Default::default()
    };
    let builtin_attr = resolve_attribution(&builtin_meta, &builtin_usage, &catalog);
    assert_eq!(
        (builtin_attr.provider.as_str(), builtin_attr.model.as_str()),
        ("antigravity", "gemini-4-neon")
    );

    // 2. Gemini Proxy
    let gemini_proxy_meta = LsStepMetadata {
        generator_model: Some("MODEL_PLACEHOLDER_M601".to_string()),
        ..Default::default()
    };
    let gemini_proxy_usage = LsModelUsage {
        api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
        ..Default::default()
    };
    let gemini_proxy_attr = resolve_attribution(&gemini_proxy_meta, &gemini_proxy_usage, &catalog);
    assert_eq!(
        (
            gemini_proxy_attr.provider.as_str(),
            gemini_proxy_attr.model.as_str()
        ),
        ("gemini", "gemini-4-hydrogen")
    );

    // 3. Injected OpenAI Codex Proxy (modelUrl starts with gemini-api://, modelId ends with -xhigh)
    let codex_meta = LsStepMetadata {
        generator_model: Some("MODEL_PLACEHOLDER_M701".to_string()),
        ..Default::default()
    };
    let codex_usage = LsModelUsage {
        api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
        ..Default::default()
    };
    let codex_attr = resolve_attribution(&codex_meta, &codex_usage, &catalog);
    assert_eq!(
        (
            codex_attr.provider.as_str(),
            codex_attr.source.as_str(),
            codex_attr.model.as_str()
        ),
        ("openai-codex", "proxy", "gpt-6.2-astra")
    );

    // Generator metadata entry resolves to the exact same (provider, model) key!
    let codex_gen_entry = LsGeneratorMetadata {
        chat_model: Some(companion_providers::LsChatModelMetadata {
            model: Some("MODEL_PLACEHOLDER_M701".to_string()),
            usage: Some(codex_usage),
            response_model: None,
            model_display_name: None,
            chat_start_metadata: Some(companion_providers::LsChatStartMetadata {
                context_window_metadata: Some(companion_providers::LsContextWindowMetadata {
                    max_context_tokens: 400_000,
                }),
            }),
        }),
        step_indices: Vec::new(),
    };
    assert_eq!(
        resolve_generator_metadata_model(&codex_gen_entry, &catalog),
        Some(("openai-codex".to_string(), "gpt-6.2-astra".to_string()))
    );

    // 4. Built-in Vertex OpenAI resolves to antigravity/builtin (not reclassified to openai-codex).
    let vertex_openai_meta = LsStepMetadata {
        generator_model: Some("MODEL_PLACEHOLDER_M801".to_string()),
        ..Default::default()
    };
    let vertex_openai_usage = LsModelUsage {
        api_provider: Some("API_PROVIDER_OPENAI_VERTEX".to_string()),
        ..Default::default()
    };
    let vertex_openai_attr =
        resolve_attribution(&vertex_openai_meta, &vertex_openai_usage, &catalog);
    assert_eq!(
        (
            vertex_openai_attr.provider.as_str(),
            vertex_openai_attr.source.as_str(),
            vertex_openai_attr.model.as_str()
        ),
        ("antigravity", "builtin", "gpt-5.2")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_models_persistence_startup_preload_update_on_change_and_global_none() {
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct MockState {
        steps: Vec<serde_json::Value>,
        gen_meta_status: Option<StatusCode>,
        gen_meta: Vec<serde_json::Value>,
    }

    let mk_step = |resp_id: &str| {
        serde_json::json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "createdAt": "2026-11-26T10:00:00Z",
                "finishedGeneratingAt": "2026-11-26T10:00:01Z",
                "generatorModel": "MODEL_PLACEHOLDER_M501",
                "modelUsage": {
                    "inputTokens": "1000",
                    "cacheReadTokens": "500",
                    "outputTokens": "100",
                    "responseOutputTokens": "100",
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                    "responseId": resp_id,
                    "responseHeader": { "sessionID": "builtin-sess-1" }
                }
            }
        })
    };
    let mk_gen = |limit: u64| {
        serde_json::json!({
            "chatModel": {
                "model": "MODEL_PLACEHOLDER_M501",
                "usage": {
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                    "responseHeader": { "sessionID": "builtin-sess-1" }
                },
                "chatStartMetadata": {
                    "contextWindowMetadata": { "maxContextTokens": limit.to_string() }
                }
            }
        })
    };

    let mock_state = Arc::new(StdMutex::new(MockState {
        steps: vec![mk_step("r1")],
        gen_meta_status: None,
        gen_meta: vec![mk_gen(512_000)],
    }));

    let build_router = |st: Arc<StdMutex<MockState>>| {
        let st_steps = Arc::clone(&st);
        let st_gen = Arc::clone(&st);
        Router::new()
            .route(
                "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
                post(|| async {
                    axum::Json(serde_json::json!({
                        "clientModelConfigs": [{
                            "label": "Gemini 4 Neon",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                            "provider": "MODEL_PROVIDER_GOOGLE",
                            "modelId": "gemini-4-neon"
                        }]
                    }))
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
                post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                    let st = Arc::clone(&st_steps);
                    async move {
                        let offset =
                            req.get("stepOffset").and_then(|v| v.as_u64()).unwrap_or(0)
                                as usize;
                        let guard = st.lock().unwrap();
                        let slice = if offset < guard.steps.len() {
                            guard.steps[offset..].to_vec()
                        } else {
                            Vec::new()
                        };
                        axum::Json(serde_json::json!({ "steps": slice }))
                    }
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
                post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                    let st = Arc::clone(&st_gen);
                    async move {
                        let offset = req
                            .get("generatorMetadataOffset")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0) as usize;
                        let guard = st.lock().unwrap();
                        if let Some(code) = guard.gen_meta_status {
                            return (code, axum::Json(serde_json::json!({})));
                        }
                        let slice = if offset < guard.gen_meta.len() {
                            guard.gen_meta[offset..].to_vec()
                        } else {
                            Vec::new()
                        };
                        (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({ "generatorMetadata": slice })),
                        )
                    }
                }),
            )
            .route(
                "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
                post(|| async {
                    let mut resp = Response::new(Body::from(encode_connect_frame(0x00, b"{}")));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }),
            )
    };

    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");

    // --- Collector 1: observes 512_000 and persists to observed_models ---
    let listener1 = TcpListener::bind("127.0.0.1:0").await.expect("bind 1");
    let port1 = listener1.local_addr().expect("addr 1").port();
    let router1 = build_router(Arc::clone(&mock_state));
    let srv1 = tokio::spawn(async move {
        let _ = axum::serve(listener1, router1).await;
    });
    tokio::task::yield_now().await;

    let sink1 = Arc::new(SqliteUsageSink::new(&usage_dir).expect("sink1"));
    let client1 = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port1}")).expect("ep1"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client1");
    let (tx1, rx1) = watch::channel(false);
    let handle1 = spawn_ls_collector(
        client1,
        Arc::clone(&sink1),
        LsCollectorConfig::default(),
        rx1,
    );

    let snap1 = handle1
        .session_stats(Some("conv-obs-1"))
        .await
        .expect("snap1");
    assert_eq!(snap1.max_context_tokens, Some(512_000));

    // Global view (None) MUST remain None.
    let global1 = handle1.session_stats(None).await.expect("global1");
    assert_eq!(global1.max_context_tokens, None);

    // Verify persisted in usage.db.
    let persisted = sink1.load_all_observed_models().expect("load persisted");
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].provider, "antigravity");
    assert_eq!(persisted[0].model, "gemini-4-neon");
    assert_eq!(persisted[0].compaction_limit_tokens, Some(512_000));

    let _ = tx1.send(true);
    srv1.abort();

    // --- Collector 2: starts against same usage.db with LS generator metadata failing (500) ---
    mock_state.lock().unwrap().gen_meta_status = Some(StatusCode::INTERNAL_SERVER_ERROR);

    let listener2 = TcpListener::bind("127.0.0.1:0").await.expect("bind 2");
    let port2 = listener2.local_addr().expect("addr 2").port();
    let router2 = build_router(Arc::clone(&mock_state));
    let srv2 = tokio::spawn(async move {
        let _ = axum::serve(listener2, router2).await;
    });
    tokio::task::yield_now().await;

    let sink2 = Arc::new(SqliteUsageSink::new(&usage_dir).expect("sink2"));
    let client2 = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port2}")).expect("ep2"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client2");
    let (tx2, rx2) = watch::channel(false);
    let handle2 = spawn_ls_collector(
        client2,
        Arc::clone(&sink2),
        LsCollectorConfig::default(),
        rx2,
    );

    // Even though generator metadata returns 500, focused session resolves 512_000 from preloaded observed_models.
    let snap2 = handle2
        .session_stats(Some("conv-obs-2"))
        .await
        .expect("snap2");
    assert_eq!(snap2.max_context_tokens, Some(512_000));
    assert_eq!(
        handle2
            .session_stats(None)
            .await
            .expect("global2")
            .max_context_tokens,
        None
    );

    // Now LS recovers and reports a new compaction limit (256_000) on a new step.
    {
        let mut g = mock_state.lock().unwrap();
        g.gen_meta_status = None;
        g.steps.push(mk_step("r2"));
        g.gen_meta.push(mk_gen(256_000));
    }
    let snap2_updated = handle2
        .session_stats(Some("conv-obs-2"))
        .await
        .expect("snap2 updated");
    assert_eq!(snap2_updated.max_context_tokens, Some(256_000));

    let persisted_after = sink2
        .load_all_observed_models()
        .expect("load persisted after update");
    assert_eq!(persisted_after.len(), 1);
    assert_eq!(persisted_after[0].compaction_limit_tokens, Some(256_000));

    let _ = tx2.send(true);
    srv2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generator_metadata_response_too_large_tail_seeking_recovery_and_pathological_fallback() {
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct TailSeekMock {
        /// Total virtual generator metadata entries.
        total_entries: usize,
        /// Any request with `offset < too_large_below` returns > MAX_LS_RESPONSE_BYTES.
        too_large_below: usize,
        /// Compaction limit for entries `[0..total_entries - 1]` vs latest entry.
        latest_limit: u64,
        /// Recorded offsets requested from GetCascadeTrajectoryGeneratorMetadata.
        requested_offsets: Vec<u32>,
        /// Steps returned for GetCascadeTrajectorySteps.
        steps: Vec<serde_json::Value>,
    }

    let oversized_body = axum::body::Bytes::from(vec![
        b' ';
        companion_providers::MAX_LS_RESPONSE_BYTES
            + 1024
    ]);
    let mk_step = |resp_id: &str| {
        serde_json::json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "createdAt": "2026-11-26T10:00:00Z",
                "finishedGeneratingAt": "2026-11-26T10:00:01Z",
                "generatorModel": "MODEL_PLACEHOLDER_M501",
                "modelUsage": {
                    "inputTokens": "1000",
                    "cacheReadTokens": "500",
                    "outputTokens": "100",
                    "responseOutputTokens": "100",
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                    "responseId": resp_id,
                    "responseHeader": { "sessionID": "builtin-tail-1" }
                }
            }
        })
    };

    let mock = Arc::new(StdMutex::new(TailSeekMock {
        total_entries: 1600,
        too_large_below: 1000,
        latest_limit: 512_000,
        requested_offsets: Vec::new(),
        steps: vec![mk_step("tail-s1")],
    }));

    let (delta_tx, delta_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let send_summary = |tx: &tokio::sync::mpsc::Sender<Vec<u8>>, cid: &str, step_count: u32| {
        let payload = serde_json::json!({
            "updates": {
                cid: {
                    "trajectoryId": format!("traj-{cid}"),
                    "stepCount": step_count,
                    "lastModifiedTime": "2026-11-26T10:00:05Z",
                    "status": "CASCADE_RUN_STATUS_IDLE"
                }
            }
        });
        tx.try_send(encode_connect_frame(0x00, payload.to_string().as_bytes()))
            .expect("send summary");
    };

    let mock_steps = Arc::clone(&mock);
    let mock_gen = Arc::clone(&mock);
    let oversized_clone = oversized_body.clone();
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "Gemini 4 Neon",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelId": "gemini-4-neon"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&mock_steps);
                async move {
                    let offset = req["stepOffset"].as_u64().unwrap_or(0) as usize;
                    let prefix: usize = if req["cascadeId"] == "conv-large-4600" {
                        4599
                    } else {
                        0
                    };
                    let guard = st.lock().unwrap();
                    let mut steps = vec![
                        serde_json::json!({"status": "CORTEX_STEP_STATUS_DONE"});
                        prefix.saturating_sub(offset)
                    ];
                    steps.extend(
                        guard
                            .steps
                            .iter()
                            .skip(offset.saturating_sub(prefix))
                            .cloned(),
                    );
                    axum::Json(serde_json::json!({ "steps": steps }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&mock_gen);
                let big = oversized_clone.clone();
                async move {
                    let offset = req
                        .get("generatorMetadataOffset")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let mut guard = st.lock().unwrap();
                    guard.requested_offsets.push(offset as u32);
                    if offset >= guard.total_entries {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(r#"{"generatorMetadata":[]}"#))
                            .unwrap();
                    }
                    if offset < guard.too_large_below {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(big))
                            .unwrap();
                    }
                    let count = guard.total_entries - offset;
                    let limit = guard.latest_limit;
                    let mut entries = Vec::with_capacity(count);
                    for i in 0..count {
                        let tok = if i + 1 == count { limit } else { 512_000 };
                        entries.push(serde_json::json!({
                            "chatModel": {
                                "model": "MODEL_PLACEHOLDER_M501",
                                "usage": {
                                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                    "responseHeader": { "sessionID": "builtin-tail-1" }
                                },
                                "chatStartMetadata": {
                                    "contextWindowMetadata": { "maxContextTokens": tok.to_string() }
                                }
                            }
                        }));
                    }
                    let body = serde_json::json!({ "generatorMetadata": entries }).to_string();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap()
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(move || {
                let slot = Arc::clone(&delta_rx_slot);
                async move {
                    let rx = slot.lock().await.take().expect("single stream");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|frame| {
                            (Ok::<_, std::io::Error>(axum::body::Bytes::from(frame)), rx)
                        })
                    });
                    let mut resp = Response::new(Body::from_stream(stream));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (tx, rx) = watch::channel(false);
    let handle = spawn_ls_collector(
        client,
        Arc::clone(&sink),
        LsCollectorConfig {
            snapshot_settle_idle: Duration::from_millis(20),
            snapshot_settle_max: Duration::from_millis(80),
            cascade_debounce: Duration::from_millis(20),
            ..LsCollectorConfig::default()
        },
        rx,
    );

    // --- Case A: Large cascade (4600 steps, 1600 entries, <1000 is >4 MiB) ---
    send_summary(&delta_tx, "conv-large-4600", 4600);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let has_summary = {
            let state = handle.inner.state.lock().await;
            state.boot_settled && state.summaries.contains_key("conv-large-4600")
        };
        if has_summary {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for summary");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let snap_a = handle
        .session_stats(Some("conv-large-4600"))
        .await
        .expect("snap_a");
    assert_eq!(snap_a.max_context_tokens, Some(512_000));
    let offsets_a = mock.lock().unwrap().requested_offsets.clone();
    assert!(
        offsets_a.len() <= MAX_GEN_META_TAIL_SEEK_RPCS && offsets_a.len() <= 3,
        "expected proactive large-cascade tail-seek in <=3 RPCs, got {offsets_a:?}"
    );
    assert_eq!(offsets_a[0], 2300);

    // Turn 2 on the same large cascade: detects mid-session switch to 256_000 at offset 1600 in 1 RPC!
    {
        let mut g = mock.lock().unwrap();
        g.requested_offsets.clear();
        g.total_entries = 1601;
        g.latest_limit = 256_000;
        g.steps.push(mk_step("tail-s2"));
    }
    send_summary(&delta_tx, "conv-large-4600", 4601);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle
        .inner
        .state
        .lock()
        .await
        .persisted_watermarks
        .contains_key("conv-large-4600")
    {
        assert!(Instant::now() < deadline, "turn 2 was not ingested");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    loop {
        let snap = handle
            .session_stats(Some("conv-large-4600"))
            .await
            .expect("snap_a_turn2");
        if snap.max_context_tokens == Some(256_000) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for turn2 256K switch"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(mock.lock().unwrap().requested_offsets, vec![1600]);

    // --- Case B: Unknown/small step_count hitting ResponseTooLarge at offset 0 -> exponential expansion + binary search ---
    {
        let mut g = mock.lock().unwrap();
        g.requested_offsets.clear();
        g.total_entries = 900;
        g.too_large_below = 700;
        g.latest_limit = 384_000;
    }
    let snap_b = handle
        .session_stats(Some("conv-small-unknown"))
        .await
        .expect("snap_b");
    assert_eq!(snap_b.max_context_tokens, Some(384_000));
    let offsets_b = mock.lock().unwrap().requested_offsets.clone();
    assert_eq!(offsets_b[0], 0);
    assert!(
        offsets_b.len() <= MAX_GEN_META_TAIL_SEEK_RPCS,
        "RPC count exceeded cap: {offsets_b:?}"
    );

    // --- Case C: Pathological >4 MiB single trailing entry -> falls back to observed_models cache & no idle re-probe ---
    {
        let mut g = mock.lock().unwrap();
        g.requested_offsets.clear();
        g.total_entries = 10;
        g.too_large_below = 10; // even the last single entry at offset 9 is > 4 MiB
    }
    send_summary(&delta_tx, "conv-pathological", 2);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if handle
            .inner
            .state
            .lock()
            .await
            .summaries
            .contains_key("conv-pathological")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for conv-pathological summary"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let snap_c = handle
        .session_stats(Some("conv-pathological"))
        .await
        .expect("snap_c");
    // Falls back to the latest observed_models limit (384_000 from Case B) for ("antigravity", "gemini-4-neon").
    assert_eq!(snap_c.max_context_tokens, Some(384_000));
    let probe_count = mock.lock().unwrap().requested_offsets.len();
    assert!(
        probe_count > 0 && probe_count <= MAX_GEN_META_TAIL_SEEK_RPCS,
        "expected bounded probe count, got {probe_count}"
    );

    // Idle re-poll at same step_offset MUST NOT re-run tail-seek!
    mock.lock().unwrap().requested_offsets.clear();
    let snap_c_idle = handle
        .session_stats(Some("conv-pathological"))
        .await
        .expect("snap_c_idle");
    assert_eq!(snap_c_idle.max_context_tokens, Some(384_000));
    assert!(
        mock.lock().unwrap().requested_offsets.is_empty(),
        "idle poll must not repeat generator metadata tail-seek"
    );

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[test]
fn resolve_generator_metadata_model_ignores_empty_chat_model_and_uses_usage_model() {
    let catalog = make_catalog();
    let entry = LsGeneratorMetadata {
        chat_model: Some(companion_providers::LsChatModelMetadata {
            model: Some("   ".to_string()),
            usage: Some(LsModelUsage {
                model: Some("MODEL_PLACEHOLDER_M467".to_string()),
                api_provider: Some("24".to_string()),
                response_header: Some(LsResponseHeaderFingerprint {
                    session_id_upper: Some("builtin-sess".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            response_model: Some("".to_string()),
            model_display_name: None,
            chat_start_metadata: None,
        }),
        step_indices: Vec::new(),
    };
    assert_eq!(
        generator_metadata_model_enum(&entry),
        Some("MODEL_PLACEHOLDER_M467")
    );
    assert_eq!(
        resolve_generator_metadata_model(&entry, &catalog),
        Some(("antigravity".to_string(), "gemini-4-neon".to_string()))
    );

    let all_empty = LsGeneratorMetadata {
        chat_model: Some(companion_providers::LsChatModelMetadata {
            model: Some("".to_string()),
            usage: Some(LsModelUsage {
                model: Some("  ".to_string()),
                ..Default::default()
            }),
            response_model: Some("".to_string()),
            model_display_name: None,
            chat_start_metadata: None,
        }),
        step_indices: Vec::new(),
    };
    assert_eq!(generator_metadata_model_enum(&all_empty), None);
    assert_eq!(resolve_generator_metadata_model(&all_empty, &catalog), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_poll_with_inflight_step_or_no_summary_skips_reprobe_and_revert_reprobes() {
    use std::sync::Mutex as StdMutex;

    struct MockState {
        steps: Vec<serde_json::Value>,
        pathological: bool,
        total_entries: usize,
        latest_limit: u64,
        requested_offsets: Vec<u32>,
    }

    let mk_step = |status: &str, resp_id: &str| {
        serde_json::json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": status,
            "metadata": {
                "createdAt": "2026-11-26T10:00:00Z",
                "finishedGeneratingAt": "2026-11-26T10:00:01Z",
                "generatorModel": "MODEL_PLACEHOLDER_M501",
                "modelUsage": {
                    "inputTokens": "1000",
                    "cacheReadTokens": "500",
                    "outputTokens": "100",
                    "responseOutputTokens": "100",
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                    "responseId": resp_id,
                    "responseHeader": { "sessionID": "builtin-inflight-1" }
                }
            }
        })
    };

    let oversized_body = axum::body::Bytes::from(vec![
        b' ';
        companion_providers::MAX_LS_RESPONSE_BYTES
            + 1024
    ]);

    let mock = Arc::new(StdMutex::new(MockState {
        steps: vec![
            mk_step("CORTEX_STEP_STATUS_DONE", "inflight-r1"),
            mk_step("CORTEX_STEP_STATUS_GENERATING", "inflight-r2"),
        ],
        pathological: true,
        total_entries: 10,
        latest_limit: 512_000,
        requested_offsets: Vec::new(),
    }));

    let (delta_tx, delta_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let send_summary =
        |tx: &tokio::sync::mpsc::Sender<Vec<u8>>, cid: &str, traj_id: &str, step_count: u32| {
            let payload = serde_json::json!({
                "updates": {
                    cid: {
                        "trajectoryId": traj_id,
                        "stepCount": step_count,
                        "lastModifiedTime": "2026-11-26T10:00:05Z",
                        "status": "CASCADE_RUN_STATUS_RUNNING"
                    }
                }
            });
            tx.try_send(encode_connect_frame(0x00, payload.to_string().as_bytes()))
                .expect("send summary");
        };

    let mock_steps = Arc::clone(&mock);
    let mock_gen = Arc::clone(&mock);
    let big_clone = oversized_body.clone();
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "Gemini 4 Neon",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelId": "gemini-4-neon"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&mock_steps);
                async move {
                    let offset = req
                        .get("stepOffset")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let guard = st.lock().unwrap();
                    let slice = if offset < guard.steps.len() {
                        guard.steps[offset..].to_vec()
                    } else {
                        Vec::new()
                    };
                    axum::Json(serde_json::json!({ "steps": slice }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&mock_gen);
                let big = big_clone.clone();
                async move {
                    let offset = req
                        .get("generatorMetadataOffset")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let mut guard = st.lock().unwrap();
                    guard.requested_offsets.push(offset as u32);
                    if offset >= guard.total_entries {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(r#"{"generatorMetadata":[]}"#))
                            .unwrap();
                    }
                    if guard.pathological {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(big))
                            .unwrap();
                    }
                    let limit = guard.latest_limit;
                    let body = serde_json::json!({
                        "generatorMetadata": [{
                            "chatModel": {
                                "model": "MODEL_PLACEHOLDER_M501",
                                "usage": {
                                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                    "responseHeader": { "sessionID": "builtin-inflight-1" }
                                },
                                "chatStartMetadata": {
                                    "contextWindowMetadata": { "maxContextTokens": limit.to_string() }
                                }
                            }
                        }]
                    })
                    .to_string();
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap()
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(move || {
                let slot = Arc::clone(&delta_rx_slot);
                async move {
                    let rx = slot.lock().await.take().expect("single stream");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|frame| {
                            (Ok::<_, std::io::Error>(axum::body::Bytes::from(frame)), rx)
                        })
                    });
                    let mut resp = Response::new(Body::from_stream(stream));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (tx, rx) = watch::channel(false);
    let handle = spawn_ls_collector(
        client,
        Arc::clone(&sink),
        LsCollectorConfig {
            snapshot_settle_idle: Duration::from_millis(20),
            snapshot_settle_max: Duration::from_millis(80),
            cascade_debounce: Duration::from_millis(20),
            ..LsCollectorConfig::default()
        },
        rx,
    );

    // Subcase A: In-flight GENERATING step at index 1 keeps fold.step_offset == 1 < summary_steps (2).
    send_summary(&delta_tx, "conv-inflight", "traj-v1", 2);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if handle
            .inner
            .state
            .lock()
            .await
            .summaries
            .contains_key("conv-inflight")
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for summary");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let snap1 = handle
        .session_stats(Some("conv-inflight"))
        .await
        .expect("snap1");
    assert_eq!(snap1.max_context_tokens, None);
    {
        let guard = handle.inner.state.lock().await;
        let fold = guard.monitor_cache.get("conv-inflight").expect("fold");
        assert_eq!(fold.step_offset, 1);
        assert_eq!(fold.generator_metadata_probed_step, Some(1));
    }
    assert!(!mock.lock().unwrap().requested_offsets.is_empty());

    // Idle poll while step 1 is still GENERATING must issue 0 generator-metadata RPCs.
    mock.lock().unwrap().requested_offsets.clear();
    let snap2 = handle
        .session_stats(Some("conv-inflight"))
        .await
        .expect("snap2");
    assert_eq!(snap2.max_context_tokens, None);
    assert!(
        mock.lock().unwrap().requested_offsets.is_empty(),
        "in-flight GENERATING idle poll must issue 0 gen_meta RPCs"
    );

    // Subcase B: Monitor-only window (no summary cached for conv-no-summary) must also skip re-probe.
    mock.lock().unwrap().requested_offsets.clear();
    let _ = handle
        .session_stats(Some("conv-no-summary"))
        .await
        .expect("no-summary snap1");
    assert!(!mock.lock().unwrap().requested_offsets.is_empty());

    mock.lock().unwrap().requested_offsets.clear();
    let _ = handle
        .session_stats(Some("conv-no-summary"))
        .await
        .expect("no-summary snap2");
    assert!(
        mock.lock().unwrap().requested_offsets.is_empty(),
        "Monitor-only (summary_opt == None) idle poll must issue 0 gen_meta RPCs"
    );

    // Subcase C: RevertToStep (new trajectoryId) resets fold and properly re-probes.
    {
        let mut g = mock.lock().unwrap();
        g.pathological = false;
        g.total_entries = 1;
        g.latest_limit = 256_000;
        g.steps = vec![mk_step("CORTEX_STEP_STATUS_DONE", "reverted-r1")];
        g.requested_offsets.clear();
    }
    send_summary(&delta_tx, "conv-inflight", "traj-v2", 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let updated = handle
            .inner
            .state
            .lock()
            .await
            .summaries
            .get("conv-inflight")
            .and_then(|s| s.trajectory_id.as_deref())
            == Some("traj-v2");
        if updated {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for revert summary"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let snap_reverted = handle
        .session_stats(Some("conv-inflight"))
        .await
        .expect("snap_reverted");
    assert_eq!(snap_reverted.max_context_tokens, Some(256_000));
    assert_eq!(mock.lock().unwrap().requested_offsets, vec![0]);

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_ingested_step_still_probes_generator_metadata_for_mid_session_switch() {
    use std::sync::Mutex as StdMutex;

    struct SwitchMock {
        steps: Vec<serde_json::Value>,
        gen_meta: Vec<serde_json::Value>,
        requested_offsets: Vec<u32>,
    }

    let mk_step = |model_enum: &str, api_provider: &str, resp_id: &str| {
        serde_json::json!({
            "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
            "status": "CORTEX_STEP_STATUS_DONE",
            "metadata": {
                "createdAt": "2026-11-26T10:00:00Z",
                "finishedGeneratingAt": "2026-11-26T10:00:01Z",
                "generatorModel": model_enum,
                "modelUsage": {
                    "inputTokens": "1000",
                    "cacheReadTokens": "500",
                    "outputTokens": "100",
                    "responseOutputTokens": "100",
                    "apiProvider": api_provider,
                    "responseId": resp_id,
                    "responseHeader": { "sessionID": "builtin-switch-1" }
                }
            }
        })
    };
    let mk_gen = |model_enum: &str, api_provider: &str, limit: u64| {
        serde_json::json!({
            "chatModel": {
                "model": model_enum,
                "usage": {
                    "apiProvider": api_provider,
                    "responseHeader": { "sessionID": "builtin-switch-1" }
                },
                "chatStartMetadata": {
                    "contextWindowMetadata": { "maxContextTokens": limit.to_string() }
                }
            }
        })
    };

    let mock = Arc::new(StdMutex::new(SwitchMock {
        steps: vec![mk_step(
            "MODEL_PLACEHOLDER_M501",
            "API_PROVIDER_GOOGLE_GEMINI",
            "sw-r1",
        )],
        gen_meta: vec![mk_gen(
            "MODEL_PLACEHOLDER_M501",
            "API_PROVIDER_GOOGLE_GEMINI",
            512_000,
        )],
        requested_offsets: Vec::new(),
    }));

    let (delta_tx, delta_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let send_summary = |tx: &tokio::sync::mpsc::Sender<Vec<u8>>, cid: &str, step_count: u32| {
        let payload = serde_json::json!({
            "updates": {
                cid: {
                    "trajectoryId": format!("traj-{cid}"),
                    "stepCount": step_count,
                    "lastModifiedTime": "2026-11-26T10:00:05Z",
                    "status": "CASCADE_RUN_STATUS_IDLE"
                }
            }
        });
        tx.try_send(encode_connect_frame(0x00, payload.to_string().as_bytes()))
            .expect("send summary");
    };

    let mock_steps = Arc::clone(&mock);
    let mock_gen = Arc::clone(&mock);
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [
                        {
                            "label": "Gemini 4 Neon",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                            "provider": "MODEL_PROVIDER_GOOGLE",
                            "modelId": "gemini-4-neon"
                        },
                        {
                            "label": "Claude Opus 5.5",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M601" },
                            "provider": "MODEL_PROVIDER_ANTHROPIC",
                            "modelId": "claude-opus-5-5"
                        }
                    ]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&mock_steps);
                async move {
                    let offset =
                        req.get("stepOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                    let guard = st.lock().unwrap();
                    let slice = if offset < guard.steps.len() {
                        guard.steps[offset..].to_vec()
                    } else {
                        Vec::new()
                    };
                    axum::Json(serde_json::json!({ "steps": slice }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&mock_gen);
                async move {
                    let offset = req
                        .get("generatorMetadataOffset")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let mut guard = st.lock().unwrap();
                    guard.requested_offsets.push(offset as u32);
                    let slice = if offset < guard.gen_meta.len() {
                        guard.gen_meta[offset..].to_vec()
                    } else {
                        Vec::new()
                    };
                    axum::Json(serde_json::json!({ "generatorMetadata": slice }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(move || {
                let slot = Arc::clone(&delta_rx_slot);
                async move {
                    let rx = slot.lock().await.take().expect("single stream");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|frame| {
                            (Ok::<_, std::io::Error>(axum::body::Bytes::from(frame)), rx)
                        })
                    });
                    let mut resp = Response::new(Body::from_stream(stream));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (tx, rx) = watch::channel(false);
    let handle = spawn_ls_collector(
        client,
        Arc::clone(&sink),
        LsCollectorConfig {
            snapshot_settle_idle: Duration::from_millis(20),
            snapshot_settle_max: Duration::from_millis(80),
            cascade_debounce: Duration::from_millis(20),
            ..LsCollectorConfig::default()
        },
        rx,
    );

    send_summary(&delta_tx, "conv-bg-switch", 1);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let ready = {
            let guard = handle.inner.state.lock().await;
            guard.boot_settled && guard.summaries.contains_key("conv-bg-switch")
        };
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for initial summary and boot settle"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Initial hydration observes 512_000 for ("antigravity", "gemini-4-neon").
    let snap1 = handle
        .session_stats(Some("conv-bg-switch"))
        .await
        .expect("snap1");
    assert_eq!(snap1.max_context_tokens, Some(512_000));

    // Mid-session switch to Claude Opus 5.5 (400_000): push step 1 and let background
    // ingest_dirty_cascade advance monitor_cache.step_offset to 2 BEFORE session_stats runs.
    {
        let mut g = mock.lock().unwrap();
        g.steps.push(mk_step(
            "MODEL_PLACEHOLDER_M601",
            "API_PROVIDER_ANTHROPIC_VERTEX",
            "sw-r2",
        ));
        g.gen_meta.push(mk_gen(
            "MODEL_PLACEHOLDER_M601",
            "API_PROVIDER_ANTHROPIC_VERTEX",
            400_000,
        ));
        g.requested_offsets.clear();
    }
    send_summary(&delta_tx, "conv-bg-switch", 2);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let offset = handle
            .inner
            .state
            .lock()
            .await
            .monitor_cache
            .get("conv-bg-switch")
            .map(|f| f.step_offset);
        if offset == Some(2) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for background ingest_dirty_cascade to advance step_offset to 2"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Confirm precondition: fold already at step_offset == 2 with stale max_context_tokens == Some(512_000).
    {
        let guard = handle.inner.state.lock().await;
        let fold = guard.monitor_cache.get("conv-bg-switch").expect("fold");
        assert_eq!(fold.step_offset, 2);
        assert_eq!(fold.max_context_tokens, Some(512_000));
        assert_eq!(fold.generator_metadata_probed_step, Some(1));
    }
    assert!(mock.lock().unwrap().requested_offsets.is_empty());

    // session_stats must STILL probe generator metadata and update both snapshot and observed_models.
    let snap2 = handle
        .session_stats(Some("conv-bg-switch"))
        .await
        .expect("snap2");
    assert_eq!(snap2.max_context_tokens, Some(400_000));
    assert_eq!(mock.lock().unwrap().requested_offsets, vec![1]);

    let observed = sink.load_all_observed_models().expect("load observed");
    assert!(
        observed.iter().any(|m| {
            m.provider == "antigravity"
                && m.model == "gemini-4-neon"
                && m.compaction_limit_tokens == Some(512_000)
        }),
        "expected initial model in observed_models: {observed:?}"
    );
    assert!(
        observed.iter().any(|m| {
            m.provider == "antigravity"
                && m.model == "claude-opus-5-5"
                && m.compaction_limit_tokens == Some(400_000)
        }),
        "expected switched model in observed_models: {observed:?}"
    );

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[test]
fn canonicalize_model_id_delegates_to_companion_core_smoke() {
    assert_eq!(
        canonicalize_model_id("gemini-4-hydrogen-tiered-high"),
        "gemini-4-hydrogen"
    );
    assert_eq!(
        canonicalize_model_id("companion/kimi-k3.1-pro-max"),
        "kimi-k3.1-pro"
    );
    assert_eq!(
        canonicalize_model_id("companion/gemma4:31b-on"),
        "gemma4:31b"
    );
    assert_eq!(canonicalize_model_id("companion/qwen-max"), "qwen-max");
}

#[test]
fn resolve_attribution_classifies_codex_companion_and_uncatalogued_codex_as_openai_codex() {
    let mut catalog = make_catalog();
    catalog.update(
        vec![LsModelConfig {
            label: Some("GPT-6.2 Sol (Codex) (Medium)".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M356".to_string()),
                alias: None,
            }),
            provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
            model_url: Some("gemini-api://gpt-6.2-sol".to_string()),
            model_id: Some("companion/gpt-6.2-sol-medium".to_string()),
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );

    // 1. Companion-injected Codex model with API_PROVIDER_GOOGLE_GEMINI must be openai-codex, NOT gemini.
    let codex_cat = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M356".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("resp_codex_cat".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(codex_cat.provider, "openai-codex");
    assert_eq!(codex_cat.source, "proxy");
    assert_eq!(codex_cat.model, "gpt-6.2-sol");

    // 2. Uncatalogued Codex model with only model_info.model_url = gemini-api://gpt-6.2-astra
    let codex_uncat = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M352".to_string()),
            model_info: Some(LsModelInfo {
                model_url: Some("gemini-api://gpt-6.2-astra".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("resp_codex_uncat".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(codex_uncat.provider, "openai-codex");
    assert_eq!(codex_uncat.source, "proxy");
    assert_eq!(codex_uncat.model, "gpt-6.2-astra");

    // 3. Built-in Vertex OpenAI (gpt-5.2) resolves to antigravity/builtin, NOT openai-codex.
    let vertex_openai = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M601".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("32".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("sess-builtin".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(vertex_openai.provider, "antigravity");
    assert_eq!(vertex_openai.source, "builtin");
    assert_eq!(vertex_openai.model, "gpt-5.2");
}

#[test]
fn resolve_attribution_classifies_ollama_and_gpt_oss_as_ollama_not_codex_or_gemini() {
    let mut catalog = make_catalog();
    catalog.update(
        vec![
            LsModelConfig {
                label: Some("Gemma 4 31B (Ollama)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M375".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gemma4:31b".to_string()),
                model_id: Some("companion/gemma4:31b".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("GPT-OSS 120B (Ollama)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M376".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gpt-oss:120b".to_string()),
                model_id: Some("companion/gpt-oss:120b".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
        ],
        Instant::now(),
    );

    // 1. Companion-injected Gemma 4 31B -> ollama, NOT gemini.
    let gemma = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M375".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("agyc-ollama-1".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(gemma.provider, "ollama");
    assert_eq!(gemma.source, "proxy");
    assert_eq!(gemma.model, "gemma4:31b");

    // 2. Companion-injected GPT-OSS 120B -> ollama, NEVER openai-codex.
    let gpt_oss = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M376".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("agyc-ollama-2".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(gpt_oss.provider, "ollama");
    assert_eq!(gpt_oss.source, "proxy");
    assert_eq!(gpt_oss.model, "gpt-oss:120b");

    // 3. Uncatalogued Ollama model ending in `-max` -> ollama with intact `-max`.
    let qwen_max = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M380".to_string()),
            model_info: Some(LsModelInfo {
                model_url: Some("gemini-api://qwen-max".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("agyc-ollama-3".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(qwen_max.provider, "ollama");
    assert_eq!(qwen_max.source, "proxy");
    assert_eq!(qwen_max.model, "qwen-max");

    // 4. Display-name fallback `(Ollama)` -> ollama.
    let display_fallback = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M390".to_string()),
            model_info: Some(LsModelInfo {
                display_name: Some("Custom Model (Ollama)".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                response_id: Some("agyc-ollama-4".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(display_fallback.provider, "ollama");
    assert_eq!(display_fallback.source, "proxy");
}

#[test]
fn model_catalog_normalizes_numeric_preserves_learned_across_updates_and_merges_upstream() {
    let upstream = Arc::new(companion_core::UpstreamModelCatalog::new());
    upstream.update_from_fetch_available_models(
        br#"{
            "models": {
                "gemini-4-neon-tiered-high": {
                    "model": "MODEL_PLACEHOLDER_M532",
                    "displayName": "Gemini 4 Neon (High)",
                    "modelProvider": "MODEL_PROVIDER_GOOGLE",
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI"
                }
            }
        }"#,
    );

    let mut catalog = ModelCatalog::with_upstream_catalog(Some(Arc::clone(&upstream)));
    catalog.update(
        vec![LsModelConfig {
            label: Some("Initial Hydrogen".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("525".to_string()),
                alias: None,
            }),
            provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
            model_url: None,
            model_id: Some("gemini-4-hydrogen-high".to_string()),
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );
    // Numeric "525" resolves "MODEL_PLACEHOLDER_M525" and vice versa.
    assert_eq!(
        catalog
            .lookup("MODEL_PLACEHOLDER_M525")
            .and_then(|e| e.model_id.as_deref()),
        Some("gemini-4-hydrogen-high")
    );

    // Learn M530 from GeneratorMetadata.
    catalog.learn_from_generator_metadata(&[companion_providers::LsGeneratorMetadata {
        step_indices: vec![26],
        chat_model: Some(companion_providers::LsChatModelMetadata {
            model: Some("MODEL_PLACEHOLDER_M530".to_string()),
            usage: None,
            response_model: Some("gemini-4-hydrogen-tiered-high".to_string()),
            model_display_name: Some("Gemini 4 Hydrogen (High)".to_string()),
            chat_start_metadata: None,
        }),
    }]);

    // Subsequent update with a different config must NOT wipe M525 or learned M530.
    catalog.update(
        vec![LsModelConfig {
            label: Some("Gemini 4 Carbon".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M427".to_string()),
                alias: None,
            }),
            provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
            model_url: None,
            model_id: Some("gemini-4-carbon-high".to_string()),
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );

    assert_eq!(
        catalog
            .lookup("MODEL_PLACEHOLDER_M525")
            .and_then(|e| e.model_id.as_deref()),
        Some("gemini-4-hydrogen-high")
    );
    assert_eq!(
        catalog.lookup("530").and_then(|e| e.model_id.as_deref()),
        Some("gemini-4-hydrogen-tiered-high")
    );
    // Upstream fetchAvailableModels entry is visible too.
    assert_eq!(
        catalog
            .lookup("MODEL_PLACEHOLDER_M532")
            .and_then(|e| e.model_id.as_deref()),
        Some("gemini-4-neon-tiered-high")
    );
}

#[test]
fn resolve_attribution_prioritizes_dynamic_sources_then_static_fallback_then_display_name() {
    let mut catalog = ModelCatalog::default();

    // 1. Static fallback resolves M530 & M400 & M537 even with empty catalog and null modelInfo.
    let m530_static = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M530".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("builtin-sess".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(m530_static.provider, "antigravity");
    assert_eq!(m530_static.source, "builtin");
    assert_eq!(m530_static.model, "gemini-4-hydrogen");
    assert_eq!(
        m530_static.model_display_name.as_deref(),
        Some("Gemini 4 Hydrogen")
    );

    let m561_static = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M561".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("builtin-hel-sess".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(m561_static.provider, "antigravity");
    assert_eq!(m561_static.source, "builtin");
    assert_eq!(m561_static.model, "gemini-helium");
    assert_eq!(
        m561_static.model_display_name.as_deref(),
        Some("Gemini Helium")
    );

    let m400_static = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M400".to_string()),
            ..Default::default()
        },
        &LsModelUsage::default(),
        &catalog,
    );
    assert_eq!(m400_static.provider, "antigravity");
    assert_eq!(m400_static.model, "claude-opus-5-5");

    // 2. Dynamic catalog overrides static fallback if M530 points elsewhere dynamically.
    catalog.update(
        vec![LsModelConfig {
            label: Some("Custom Dynamic Model".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M530".to_string()),
                alias: None,
            }),
            provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
            model_url: None,
            model_id: Some("gemini-4-neon-tiered-high".to_string()),
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );
    let m530_dynamic = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M530".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("builtin-sess".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &catalog,
    );
    assert_eq!(m530_dynamic.model, "gemini-4-neon");
    assert_eq!(
        m530_dynamic.model_display_name.as_deref(),
        Some("Custom Dynamic Model")
    );

    // 3. Unknown future placeholder with label present & model_id missing/placeholder falls back to label.
    catalog.update(
        vec![LsModelConfig {
            label: Some("Gemini 5 Nova (High)".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M999".to_string()),
                alias: None,
            }),
            provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
            model_url: None,
            model_id: Some("MODEL_PLACEHOLDER_M999".to_string()),
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );
    let m999 = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M999".to_string()),
            ..Default::default()
        },
        &LsModelUsage::default(),
        &catalog,
    );
    assert_eq!(m999.model, "Gemini 5 Nova (High)");
    assert_eq!(
        m999.model_display_name.as_deref(),
        Some("Gemini 5 Nova (High)")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collector_learns_unresolved_placeholder_via_generator_metadata_with_rate_limit() {
    let gen_meta_hits = Arc::new(AtomicUsize::new(0));
    let gen_meta_hits_srv = Arc::clone(&gen_meta_hits);

    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                // Omit M998 completely from GetCascadeModelConfigData
                axum::Json(serde_json::json!({ "clientModelConfigs": [] }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(|| async {
                axum::Json(serde_json::json!({
                    "steps": [{
                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                        "status": "CORTEX_STEP_STATUS_DONE",
                        "metadata": {
                            "createdAt": "2026-11-26T10:00:00Z",
                            "finishedGeneratingAt": "2026-11-26T10:00:01Z",
                            "generatorModel": "MODEL_PLACEHOLDER_M998",
                            "modelUsage": {
                                "model": "MODEL_PLACEHOLDER_M998",
                                "inputTokens": "1000",
                                "cacheReadTokens": "500",
                                "outputTokens": "100",
                                "responseOutputTokens": "100",
                                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                "responseHeader": { "sessionID": "s-m998" }
                            }
                        }
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(move || {
                let hits = Arc::clone(&gen_meta_hits_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({
                        "generatorMetadata": [{
                            "stepIndices": [0],
                            "chatModel": {
                                "model": "MODEL_PLACEHOLDER_M998",
                                "responseModel": "gemini-5-nova-tiered-high",
                                "modelDisplayName": "Gemini 5 Nova (High)",
                                "chatStartMetadata": {
                                    "contextWindowMetadata": { "maxContextTokens": 512000 }
                                }
                            }
                        }]
                    }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(|| async {
                let mut resp = Response::new(Body::from(encode_connect_frame(0x00, b"{}")));
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/connect+json"),
                );
                resp
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (tx, rx) = watch::channel(false);
    let handle = spawn_ls_collector(client, sink, LsCollectorConfig::default(), rx);

    let snap = handle
        .session_stats(Some("conv-m998"))
        .await
        .expect("session stats");
    assert_eq!(snap.by_model.len(), 1);
    assert_eq!(snap.by_model[0].model, "gemini-5-nova");
    assert_eq!(
        snap.by_model[0].model_display_name.as_deref(),
        Some("Gemini 5 Nova (High)")
    );
    assert_eq!(snap.by_model[0].provider, "antigravity");
    assert_eq!(snap.max_context_tokens, Some(512_000));
    assert_eq!(
        gen_meta_hits.load(Ordering::SeqCst),
        1,
        "should reuse GeneratorMetadata result in the same hydration cycle without duplicate RPC"
    );

    let _ = tx.send(true);
    srv.abort();
}

#[test]
fn model_catalog_update_preserves_existing_fields_when_subsequent_entry_has_none() {
    let mut catalog = ModelCatalog::default();
    catalog.update(
        vec![LsModelConfig {
            label: Some("Gemini 5 Alpha (High)".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M901".to_string()),
                alias: None,
            }),
            provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
            model_url: Some("https://example.invalid/m901".to_string()),
            model_id: Some("gemini-5-alpha-high".to_string()),
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );

    // Subsequent partial config omits model_id/provider/model_url (and even label) -> must not regress.
    catalog.update(
        vec![LsModelConfig {
            label: None,
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M901".to_string()),
                alias: None,
            }),
            provider: None,
            model_url: None,
            model_id: None,
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );

    let entry = catalog
        .lookup("MODEL_PLACEHOLDER_M901")
        .expect("entry should remain present");
    assert_eq!(entry.model_id.as_deref(), Some("gemini-5-alpha-high"));
    assert_eq!(entry.provider.as_deref(), Some("MODEL_PROVIDER_GOOGLE"));
    assert_eq!(entry.label.as_deref(), Some("Gemini 5 Alpha (High)"));
    assert_eq!(
        entry.model_url.as_deref(),
        Some("https://example.invalid/m901")
    );

    // Partial update with a new label and None model_id updates label while keeping model_id/provider.
    catalog.update(
        vec![LsModelConfig {
            label: Some("Gemini 5 Alpha (Updated)".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M901".to_string()),
                alias: None,
            }),
            provider: None,
            model_url: None,
            model_id: None,
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );
    let updated = catalog
        .lookup("MODEL_PLACEHOLDER_M901")
        .expect("entry after partial update");
    assert_eq!(updated.model_id.as_deref(), Some("gemini-5-alpha-high"));
    assert_eq!(updated.provider.as_deref(), Some("MODEL_PROVIDER_GOOGLE"));
    assert_eq!(updated.label.as_deref(), Some("Gemini 5 Alpha (Updated)"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collector_resolves_sequential_uncatalogued_placeholders_within_rate_limit_for_sqlite_and_monitor()
 {
    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<serde_json::Value>();
    let delta_rx = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));
    let gen_meta_calls = Arc::new(AtomicUsize::new(0));
    let gen_meta_calls_srv = Arc::clone(&gen_meta_calls);
    let turn_phase = Arc::new(AtomicUsize::new(1));
    let turn_phase_steps = Arc::clone(&turn_phase);
    let turn_phase_gen = Arc::clone(&turn_phase);

    let now_rfc3339 = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let created_at_steps = now_rfc3339.clone();

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StepsReq {
        #[serde(default)]
        step_offset: u32,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GenMetaReq {
        #[serde(default)]
        generator_metadata_offset: u32,
    }

    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async { axum::Json(serde_json::json!({ "clientModelConfigs": [] })) }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<StepsReq>| {
                let phase = turn_phase_steps.load(Ordering::SeqCst);
                let ts = created_at_steps.clone();
                async move {
                    let step0 = serde_json::json!({
                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                        "status": "CORTEX_STEP_STATUS_DONE",
                        "metadata": {
                            "createdAt": ts,
                            "finishedGeneratingAt": ts,
                            "generatorModel": "MODEL_PLACEHOLDER_M997",
                            "modelUsage": {
                                "model": "MODEL_PLACEHOLDER_M997",
                                "inputTokens": "1000",
                                "cacheReadTokens": "500",
                                "outputTokens": "100",
                                "responseOutputTokens": "100",
                                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                "responseHeader": { "sessionID": "s-turn1" }
                            }
                        }
                    });
                    let step1 = serde_json::json!({
                        "type": "CORTEX_STEP_TYPE_PLANNER_RESPONSE",
                        "status": "CORTEX_STEP_STATUS_DONE",
                        "metadata": {
                            "createdAt": ts,
                            "finishedGeneratingAt": ts,
                            "generatorModel": "MODEL_PLACEHOLDER_M999",
                            "modelUsage": {
                                "model": "MODEL_PLACEHOLDER_M999",
                                "inputTokens": "2000",
                                "cacheReadTokens": "1000",
                                "outputTokens": "200",
                                "responseOutputTokens": "200",
                                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                "responseHeader": { "sessionID": "s-turn2" }
                            }
                        }
                    });
                    let all_steps = if phase >= 2 {
                        vec![step0, step1]
                    } else {
                        vec![step0]
                    };
                    let sliced: Vec<_> = all_steps
                        .into_iter()
                        .skip(req.step_offset as usize)
                        .collect();
                    axum::Json(serde_json::json!({ "steps": sliced }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(move |axum::Json(req): axum::Json<GenMetaReq>| {
                let hits = Arc::clone(&gen_meta_calls_srv);
                let phase = turn_phase_gen.load(Ordering::SeqCst);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let gm0 = serde_json::json!({
                        "stepIndices": [0],
                        "chatModel": {
                            "model": "MODEL_PLACEHOLDER_M997",
                            "responseModel": "gemini-5-alpha-tiered-high",
                            "modelDisplayName": "Gemini 5 Alpha (High)",
                            "chatStartMetadata": {
                                "contextWindowMetadata": { "maxContextTokens": 512000 }
                            }
                        }
                    });
                    let gm1 = serde_json::json!({
                        "stepIndices": [1],
                        "chatModel": {
                            "model": "MODEL_PLACEHOLDER_M999",
                            "responseModel": "gemini-5-beta-tiered-high",
                            "modelDisplayName": "Gemini 5 Beta (High)",
                            "chatStartMetadata": {
                                "contextWindowMetadata": { "maxContextTokens": 512000 }
                            }
                        }
                    });
                    let all_gm = if phase >= 2 {
                        vec![gm0, gm1]
                    } else {
                        vec![gm0]
                    };
                    let sliced: Vec<_> = all_gm
                        .into_iter()
                        .skip(req.generator_metadata_offset as usize)
                        .collect();
                    axum::Json(serde_json::json!({ "generatorMetadata": sliced }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(move || {
                let rx_holder = Arc::clone(&delta_rx);
                async move {
                    let (tx, rx) =
                        tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(16);
                    let mut maybe_rx = rx_holder.lock().await.take();
                    tokio::spawn(async move {
                        let boot_frame = encode_connect_frame(0x00, b"{}");
                        if tx.send(Ok(boot_frame)).await.is_err() {
                            return;
                        }
                        if let Some(ref mut ext_rx) = maybe_rx {
                            while let Some(payload) = ext_rx.recv().await {
                                let frame = encode_connect_frame(
                                    0x00,
                                    &serde_json::to_vec(&payload).unwrap(),
                                );
                                if tx.send(Ok(frame)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    });
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        rx.recv().await.map(|item| (item, rx))
                    });
                    let mut resp = Response::new(Body::from_stream(stream));
                    *resp.status_mut() = StatusCode::OK;
                    resp.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/connect+json"),
                    );
                    resp
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let cfg = LsCollectorConfig {
        snapshot_settle_idle: Duration::from_millis(40),
        snapshot_settle_max: Duration::from_millis(200),
        cascade_debounce: Duration::from_millis(10),
        catalog_refresh_min_interval: Duration::from_secs(60),
        ..Default::default()
    };
    let handle = spawn_ls_collector(client, Arc::clone(&sink), cfg, shutdown_rx);

    // Wait for boot settle.
    let deadline = Instant::now() + Duration::from_secs(3);
    while !handle.inner.state.lock().await.boot_settled {
        assert!(Instant::now() < deadline, "collector failed to settle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Turn 1: M997
    delta_tx
        .send(serde_json::json!({
            "updates": {
                "conv-1c": {
                    "trajectoryId": "traj-1c",
                    "stepCount": 1,
                    "createdTime": now_rfc3339,
                    "lastModifiedTime": now_rfc3339
                }
            }
        }))
        .expect("send turn 1 delta");

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if !sink.read_all_events().expect("read").is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "turn 1 event not ingested");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let snap1 = handle
        .session_stats(Some("conv-1c"))
        .await
        .expect("monitor snap 1");
    assert_eq!(snap1.by_model.len(), 1);
    assert_eq!(snap1.by_model[0].model, "gemini-5-alpha");

    // Turn 2 (< 60s later): switches to M999 in the same cascade.
    turn_phase.store(2, Ordering::SeqCst);
    delta_tx
        .send(serde_json::json!({
            "updates": {
                "conv-1c": {
                    "trajectoryId": "traj-1c",
                    "stepCount": 2,
                    "createdTime": now_rfc3339,
                    "lastModifiedTime": now_rfc3339
                }
            }
        }))
        .expect("send turn 2 delta");

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if sink.read_all_events().expect("read").len() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "turn 2 event not ingested");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let events = sink.read_all_events().expect("read all events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].model, "gemini-5-alpha");
    assert_eq!(
        events[0].model_display_name.as_deref(),
        Some("Gemini 5 Alpha (High)")
    );
    assert_eq!(events[1].model, "gemini-5-beta");
    assert_eq!(
        events[1].model_display_name.as_deref(),
        Some("Gemini 5 Beta (High)")
    );

    let snap2 = handle
        .session_stats(Some("conv-1c"))
        .await
        .expect("monitor snap 2");
    let monitor_models: Vec<&str> = snap2.by_model.iter().map(|m| m.model.as_str()).collect();
    assert!(
        monitor_models.contains(&"gemini-5-alpha") && monitor_models.contains(&"gemini-5-beta"),
        "Monitor must resolve both models instead of caching MODEL_PLACEHOLDER_M999: {monitor_models:?}"
    );

    // Repeated lookup for the SAME uncatalogued placeholder that fails to resolve remains rate-limited to 60s.
    let before_repeat = gen_meta_calls.load(Ordering::SeqCst);
    let first_unmapped = resolve_unknown_model_enum_via_generator_metadata(
        &handle.inner,
        "conv-1c",
        &["MODEL_PLACEHOLDER_M994".to_string()],
    )
    .await;
    assert!(first_unmapped.is_some());
    assert_eq!(gen_meta_calls.load(Ordering::SeqCst), before_repeat + 1);

    let second_unmapped = resolve_unknown_model_enum_via_generator_metadata(
        &handle.inner,
        "conv-1c",
        &["MODEL_PLACEHOLDER_M994".to_string()],
    )
    .await;
    assert!(
        second_unmapped.is_none(),
        "same (cascade_id, unknown_enum) must remain rate-limited within 60s"
    );
    assert_eq!(gen_meta_calls.load(Ordering::SeqCst), before_repeat + 1);

    drop(delta_tx);
    let _ = shutdown_tx.send(true);
    srv.abort();
}

#[test]
fn ls_project_resolution_inherits_from_root_and_deduplicates_backfills() {
    use companion_providers::{LsTrajectoryMetadata, LsWorkspace};

    let root_summary = LsTrajectorySummary {
        trajectory_id: Some("traj-root-01".to_string()),
        step_count: 3,
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: Some("file:///workspace/acme-web/".to_string()),
            git_root_absolute_uri: Some("file:///workspace/acme-root".to_string()),
            repository: None,
        }],
        ..Default::default()
    };
    let git_fallback_summary = LsTrajectorySummary {
        trajectory_id: Some("traj-git-01".to_string()),
        step_count: 2,
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: None,
            git_root_absolute_uri: Some("file:///workspace/acme-api/".to_string()),
            repository: None,
        }],
        ..Default::default()
    };
    let sub_summary = LsTrajectorySummary {
        trajectory_id: Some("traj-sub-01".to_string()),
        step_count: 1,
        trajectory_metadata: Some(LsTrajectoryMetadata {
            parent_conversation_id: Some("conv-root-01".to_string()),
            root_conversation_id: Some("conv-root-01".to_string()),
            nesting_depth: 1,
            project_id: None,
        }),
        workspaces: Vec::new(),
        ..Default::default()
    };

    // Direct summary resolution prefers workspaceFolderAbsoluteUri, falls back to gitRootAbsoluteUri.
    assert_eq!(
        resolve_project_from_summary(&root_summary).as_deref(),
        Some("/workspace/acme-web")
    );
    assert_eq!(
        resolve_project_from_summary(&git_fallback_summary).as_deref(),
        Some("/workspace/acme-api")
    );
    assert_eq!(resolve_project_from_summary(&sub_summary), None);

    // CollectorState resolves sub-agent project from root summary and deduplicates backfills.
    let mut state = CollectorState::new(Utc::now(), Vec::new(), Vec::new(), None);
    let mut updates = HashMap::new();
    updates.insert("conv-sub-01".to_string(), sub_summary.clone());
    updates.insert("conv-root-01".to_string(), root_summary.clone());
    updates.insert("conv-git-01".to_string(), git_fallback_summary);

    state.apply_boot_snapshot_frame(LsSummaryDelta {
        updates,
        deletes: Vec::new(),
    });

    assert_eq!(
        resolve_project_for_cascade(
            "conv-sub-01",
            &state.summaries,
            &state.repo_roots_by_computed_name
        )
        .as_deref(),
        Some("/workspace/acme-web")
    );

    let mut backfills = state.take_pending_project_backfills();
    backfills.sort();
    assert_eq!(
        backfills,
        vec![
            ("conv-git-01".to_string(), "/workspace/acme-api".to_string()),
            (
                "conv-root-01".to_string(),
                "/workspace/acme-web".to_string()
            ),
            ("conv-sub-01".to_string(), "/workspace/acme-web".to_string()),
        ]
    );

    // Re-delivering the same summaries in a live delta must NOT re-queue redundant backfills.
    let mut repeat_updates = HashMap::new();
    repeat_updates.insert("conv-root-01".to_string(), root_summary);
    repeat_updates.insert("conv-sub-01".to_string(), sub_summary);
    let _ = state.apply_live_delta(
        LsSummaryDelta {
            updates: repeat_updates,
            deletes: Vec::new(),
        },
        5,
        false,
    );
    assert!(
        state.take_pending_project_backfills().is_empty(),
        "duplicate delta with unchanged project must not re-run backfill UPDATEs"
    );
}

#[test]
fn ls_deleted_worktree_resolution_uses_root_computed_name_and_fallbacks() {
    use companion_providers::{LsTrajectoryMetadata, LsWorkspace, LsWorkspaceRepository};

    // Verify LsWorkspace allowlist deserializes repository.computedName and ignores gitOriginUrl (S2).
    let raw_ws_json = r#"{
        "workspaceFolderAbsoluteUri": "file:///workspace/acme-web",
        "gitRootAbsoluteUri": "file:///workspace/acme-web",
        "repository": {
            "computedName": "acme-org/acme-web",
            "gitOriginUrl": "https://user:secret-token@example.com/acme-org/acme-web.git"
        },
        "branchName": "main"
    }"#;
    let parsed_ws: LsWorkspace = serde_json::from_str(raw_ws_json).expect("parse LsWorkspace");
    assert_eq!(
        parsed_ws.repository,
        Some(LsWorkspaceRepository {
            computed_name: Some("acme-org/acme-web".to_string()),
        })
    );

    let main_root = LsTrajectorySummary {
        trajectory_id: Some("traj-main".to_string()),
        step_count: 4,
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: Some("file:///workspace/acme-web".to_string()),
            git_root_absolute_uri: Some("file:///workspace/acme-web".to_string()),
            repository: Some(LsWorkspaceRepository {
                computed_name: Some("acme-org/acme-web".to_string()),
            }),
        }],
        ..Default::default()
    };

    // (a) Deleted UUID swarm worktree with root_conversation_id -> inherits root's canonical project.
    let deleted_uuid_with_root = LsTrajectorySummary {
        trajectory_id: Some("traj-del-root".to_string()),
        step_count: 2,
        trajectory_metadata: Some(LsTrajectoryMetadata {
            parent_conversation_id: Some("conv-main-01".to_string()),
            root_conversation_id: Some("conv-main-01".to_string()),
            nesting_depth: 1,
            project_id: None,
        }),
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: Some(
                "file:///home/dev/.gemini/antigravity/worktrees/123e4567-e89b-12d3-a456-426614174000/worker-1"
                    .to_string(),
            ),
            git_root_absolute_uri: None,
            repository: None,
        }],
        ..Default::default()
    };

    // (b) Deleted UUID swarm worktree without root_conversation_id, matched by repository.computedName sibling.
    let deleted_uuid_with_computed_name = LsTrajectorySummary {
        trajectory_id: Some("traj-del-sibling".to_string()),
        step_count: 2,
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: Some(
                "file:///home/dev/.gemini/antigravity/worktrees/223e4567-e89b-12d3-a456-426614174000/worker-2"
                    .to_string(),
            ),
            git_root_absolute_uri: None,
            repository: Some(LsWorkspaceRepository {
                computed_name: Some("acme-org/acme-web".to_string()),
            }),
        }],
        ..Default::default()
    };

    // (c1) Deleted named worktree with no live root or sibling -> falls back to non-UUID <seg1>.
    let deleted_named_orphan = LsTrajectorySummary {
        trajectory_id: Some("traj-del-named".to_string()),
        step_count: 1,
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: Some(
                "file:///home/dev/.gemini/antigravity/worktrees/acme-docs/feat-guide".to_string(),
            ),
            git_root_absolute_uri: None,
            repository: None,
        }],
        ..Default::default()
    };

    // (c2) Deleted UUID worktree with unknown computedName -> falls back to computedName repo basename.
    let deleted_uuid_computed_basename = LsTrajectorySummary {
        trajectory_id: Some("traj-del-cn-base".to_string()),
        step_count: 1,
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: Some(
                "file:///home/dev/.gemini/antigravity/worktrees/323e4567-e89b-12d3-a456-426614174000/worker-3"
                    .to_string(),
            ),
            git_root_absolute_uri: None,
            repository: Some(LsWorkspaceRepository {
                computed_name: Some("acme-org/acme-mobile".to_string()),
            }),
        }],
        ..Default::default()
    };

    // (c3) Completely orphaned deleted UUID worktree with no root and no computedName -> None (never raw UUID path).
    let deleted_uuid_orphan = LsTrajectorySummary {
        trajectory_id: Some("traj-del-orphan".to_string()),
        step_count: 1,
        workspaces: vec![LsWorkspace {
            workspace_folder_absolute_uri: Some(
                "file:///home/dev/.gemini/antigravity/worktrees/423e4567-e89b-12d3-a456-426614174000/worker-4"
                    .to_string(),
            ),
            git_root_absolute_uri: None,
            repository: None,
        }],
        ..Default::default()
    };

    let mut state = CollectorState::new(Utc::now(), Vec::new(), Vec::new(), None);
    let mut updates = HashMap::new();
    updates.insert("conv-main-01".to_string(), main_root);
    updates.insert("conv-del-root".to_string(), deleted_uuid_with_root);
    updates.insert(
        "conv-del-sibling".to_string(),
        deleted_uuid_with_computed_name,
    );
    updates.insert("conv-del-named".to_string(), deleted_named_orphan);
    updates.insert(
        "conv-del-cn-base".to_string(),
        deleted_uuid_computed_basename,
    );
    updates.insert("conv-del-orphan".to_string(), deleted_uuid_orphan);

    state.apply_boot_snapshot_frame(LsSummaryDelta {
        updates,
        deletes: Vec::new(),
    });

    assert_eq!(
        resolve_project_for_cascade(
            "conv-del-root",
            &state.summaries,
            &state.repo_roots_by_computed_name
        )
        .as_deref(),
        Some("/workspace/acme-web")
    );
    assert_eq!(
        resolve_project_for_cascade(
            "conv-del-sibling",
            &state.summaries,
            &state.repo_roots_by_computed_name
        )
        .as_deref(),
        Some("/workspace/acme-web")
    );
    assert_eq!(
        resolve_project_for_cascade(
            "conv-del-named",
            &state.summaries,
            &state.repo_roots_by_computed_name
        )
        .as_deref(),
        Some("acme-docs")
    );
    assert_eq!(
        resolve_project_for_cascade(
            "conv-del-cn-base",
            &state.summaries,
            &state.repo_roots_by_computed_name
        )
        .as_deref(),
        Some("acme-mobile")
    );
    assert_eq!(
        resolve_project_for_cascade(
            "conv-del-orphan",
            &state.summaries,
            &state.repo_roots_by_computed_name
        ),
        None
    );
}

#[test]
fn resolve_project_for_cascade_prefers_agy_project_id_and_inherits_from_root() {
    use companion_providers::{LsTrajectoryMetadata, LsWorkspace};

    let mut summaries = HashMap::new();
    let repo_roots = HashMap::new();

    // 1. Root has both project_id and workspace path -> project_id wins.
    summaries.insert(
        "conv-agy-root".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-agy-root".to_string()),
            trajectory_metadata: Some(LsTrajectoryMetadata {
                parent_conversation_id: None,
                root_conversation_id: None,
                nesting_depth: 0,
                project_id: Some("proj-acme-web".to_string()),
            }),
            workspaces: vec![LsWorkspace {
                workspace_folder_absolute_uri: Some("file:///workspace/acme-web".to_string()),
                git_root_absolute_uri: None,
                repository: None,
            }],
            ..Default::default()
        },
    );

    // 2. Subagent has no own project_id, has its own workspace path -> inherits root's project_id.
    summaries.insert(
        "conv-agy-sub".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-agy-sub".to_string()),
            trajectory_metadata: Some(LsTrajectoryMetadata {
                parent_conversation_id: Some("conv-agy-root".to_string()),
                root_conversation_id: Some("conv-agy-root".to_string()),
                nesting_depth: 1,
                project_id: None,
            }),
            workspaces: vec![LsWorkspace {
                workspace_folder_absolute_uri: Some(
                    "file:///workspace/other-subagent-dir".to_string(),
                ),
                git_root_absolute_uri: None,
                repository: None,
            }],
            ..Default::default()
        },
    );

    // 3. Legacy summary without project_id falls back to workspace path.
    summaries.insert(
        "conv-legacy-01".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-legacy".to_string()),
            trajectory_metadata: None,
            workspaces: vec![LsWorkspace {
                workspace_folder_absolute_uri: Some("file:///workspace/cli-repo".to_string()),
                git_root_absolute_uri: None,
                repository: None,
            }],
            ..Default::default()
        },
    );

    assert_eq!(
        resolve_project_for_cascade("conv-agy-root", &summaries, &repo_roots).as_deref(),
        Some("agy:proj-acme-web")
    );
    assert_eq!(
        resolve_project_for_cascade("conv-agy-sub", &summaries, &repo_roots).as_deref(),
        Some("agy:proj-acme-web")
    );
    assert_eq!(
        resolve_project_for_cascade("conv-legacy-01", &summaries, &repo_roots).as_deref(),
        Some("/workspace/cli-repo")
    );
}

#[tokio::test]
async fn spawn_ls_collector_fails_open_when_agy_summaries_db_is_missing() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    let sink = Arc::new(SqliteUsageSink::new(usage_dir).expect("sink"));

    let mut legacy = UsageEvent::from_gemini(
        "gemini-4-carbon",
        &companion_core::GeminiUsageMetadata {
            prompt_token_count: 100,
            candidates_token_count: 50,
            cached_content_token_count: 0,
            thoughts_token_count: 0,
        },
        120,
    );
    legacy.conversation_id = Some("conv_startup_bf".to_string());
    legacy.project = Some("/workspace/acme-web".to_string());
    sink.record_checked(&legacy).expect("seed legacy row");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let cfg = LsCollectorConfig {
        agy_summaries_db: Some(tmp.path().join("missing_conversation_summaries.db")),
        ..LsCollectorConfig::default()
    };
    let handle = spawn_ls_collector(client, Arc::clone(&sink), cfg, shutdown_rx);
    let _ = shutdown_tx.send(true);
    drop(handle);

    let all = sink.read_all_events().expect("read all");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].project.as_deref(), Some("/workspace/acme-web"));
}

fn root_test_summary(parent: Option<&str>, root: Option<&str>) -> LsTrajectorySummary {
    LsTrajectorySummary {
        trajectory_id: Some("traj-root-test".to_string()),
        step_count: 1,
        trajectory_metadata: Some(LsTrajectoryMetadata {
            parent_conversation_id: parent.map(str::to_string),
            root_conversation_id: root.map(str::to_string),
            nesting_depth: i32::from(parent.is_some()),
            project_id: None,
        }),
        ..Default::default()
    }
}

fn live_delta(entries: Vec<(&str, LsTrajectorySummary)>) -> LsSummaryDelta {
    LsSummaryDelta {
        updates: entries
            .into_iter()
            .map(|(cid, summary)| (cid.to_string(), summary))
            .collect(),
        deletes: Vec::new(),
    }
}

#[test]
fn resolve_root_is_unknown_until_the_parent_summary_arrives() {
    let mut summaries = HashMap::new();
    summaries.insert(
        "conv-child-1".to_string(),
        root_test_summary(Some("conv-parent-1"), None),
    );

    // The parent is not ingested yet: NULL, and specifically not `parent`.
    assert_eq!(resolve_root_conversation("conv-child-1", &summaries), None);

    summaries.insert("conv-parent-1".to_string(), root_test_summary(None, None));
    assert_eq!(
        resolve_root_conversation("conv-child-1", &summaries),
        Some("conv-parent-1".to_string())
    );
}

#[test]
fn live_delta_repairs_rows_written_before_the_parent_summary_arrived() {
    let mut state = CollectorState::new(Utc::now(), Vec::new(), Vec::new(), None);
    state.boot_settled = true;

    state.apply_live_delta(
        live_delta(vec![(
            "conv-child-1",
            root_test_summary(Some("conv-parent-1"), None),
        )]),
        0,
        false,
    );
    assert!(
        state.take_pending_root_repairs().is_empty(),
        "an unknown parent must leave the root NULL, never `parent`"
    );

    // The parent's summary arrives late: the child's rows are repaired, not rescanned.
    // The parent itself is parentless, so it is repaired to its own root as well.
    state.apply_live_delta(
        live_delta(vec![("conv-parent-1", root_test_summary(None, None))]),
        0,
        false,
    );
    let mut repairs = state.take_pending_root_repairs();
    repairs.sort();
    assert_eq!(
        repairs,
        vec![
            ("conv-child-1".to_string(), "conv-parent-1".to_string()),
            ("conv-parent-1".to_string(), "conv-parent-1".to_string()),
        ]
    );

    // Re-delivering the same summaries queues nothing: the repair already landed.
    state.apply_live_delta(
        live_delta(vec![("conv-parent-1", root_test_summary(None, None))]),
        0,
        false,
    );
    assert!(state.take_pending_root_repairs().is_empty());
}

#[test]
fn live_delta_repairs_descendants_ingested_before_the_grandparent_arrived() {
    let mut state = CollectorState::new(Utc::now(), Vec::new(), Vec::new(), None);
    state.boot_settled = true;

    state.apply_live_delta(
        live_delta(vec![
            (
                "conv-grandchild",
                root_test_summary(Some("conv-child"), None),
            ),
            ("conv-child", root_test_summary(Some("conv-root"), None)),
        ]),
        0,
        false,
    );
    assert!(state.take_pending_root_repairs().is_empty());

    state.apply_live_delta(
        live_delta(vec![("conv-root", root_test_summary(None, None))]),
        0,
        false,
    );
    let mut repairs = state.take_pending_root_repairs();
    repairs.sort();
    assert_eq!(
        repairs,
        vec![
            ("conv-child".to_string(), "conv-root".to_string()),
            ("conv-grandchild".to_string(), "conv-root".to_string()),
            ("conv-root".to_string(), "conv-root".to_string()),
        ]
    );
}

#[test]
fn resolve_root_walks_to_the_true_root_not_the_direct_parent() {
    let mut summaries = HashMap::new();
    summaries.insert(
        "conv-grandchild".to_string(),
        root_test_summary(Some("conv-child"), None),
    );
    summaries.insert(
        "conv-child".to_string(),
        root_test_summary(Some("conv-root"), None),
    );
    summaries.insert("conv-root".to_string(), root_test_summary(None, None));

    assert_eq!(
        resolve_root_conversation("conv-grandchild", &summaries),
        Some("conv-root".to_string())
    );
}

#[test]
fn resolve_root_terminates_on_parent_cycles() {
    let mut summaries = HashMap::new();
    summaries.insert(
        "conv-cycle-a".to_string(),
        root_test_summary(Some("conv-cycle-b"), None),
    );
    summaries.insert(
        "conv-cycle-b".to_string(),
        root_test_summary(Some("conv-cycle-a"), None),
    );
    assert_eq!(resolve_root_conversation("conv-cycle-a", &summaries), None);
    assert_eq!(resolve_root_conversation("conv-cycle-b", &summaries), None);

    let mut self_parent = HashMap::new();
    self_parent.insert(
        "conv-self-par".to_string(),
        root_test_summary(Some("conv-self-par"), None),
    );
    assert_eq!(
        resolve_root_conversation("conv-self-par", &self_parent),
        None
    );
}

#[test]
fn resolve_root_prefers_a_stated_root_over_the_walk() {
    let mut summaries = HashMap::new();
    summaries.insert(
        "conv-sub".to_string(),
        root_test_summary(Some("conv-parent-1"), Some("conv-elsewhere")),
    );
    summaries.insert(
        "conv-parent-1".to_string(),
        root_test_summary(Some("conv-root-1"), None),
    );
    summaries.insert("conv-root-1".to_string(), root_test_summary(None, None));

    assert_eq!(
        resolve_root_conversation("conv-sub", &summaries),
        Some("conv-elsewhere".to_string())
    );

    // A stated root on an intermediate ancestor also ends the walk.
    let mut ancestor_root = HashMap::new();
    ancestor_root.insert(
        "conv-leaf".to_string(),
        root_test_summary(Some("conv-mid"), None),
    );
    ancestor_root.insert(
        "conv-mid".to_string(),
        root_test_summary(Some("conv-root-1"), Some("conv-stated")),
    );
    ancestor_root.insert("conv-root-1".to_string(), root_test_summary(None, None));
    assert_eq!(
        resolve_root_conversation("conv-leaf", &ancestor_root),
        Some("conv-stated".to_string())
    );
}

#[test]
fn resolve_root_is_self_for_a_parentless_conversation_and_none_without_a_summary() {
    let mut summaries = HashMap::new();
    summaries.insert("conv-orphan".to_string(), root_test_summary(None, None));

    // Parentless per its own summary: the conversation is its own session root, which is
    // what the read model derives for it. A missing summary is still unknown.
    assert_eq!(
        resolve_root_conversation("conv-orphan", &summaries),
        Some("conv-orphan".to_string())
    );
    assert_eq!(resolve_root_conversation("conv-missing", &summaries), None);

    // A stated root wins even when it is the conversation itself.
    let mut stated_self = HashMap::new();
    stated_self.insert(
        "conv-stated-self".to_string(),
        root_test_summary(None, Some("conv-stated-self")),
    );
    assert_eq!(
        resolve_root_conversation("conv-stated-self", &stated_self),
        Some("conv-stated-self".to_string())
    );
}

#[test]
fn a_failed_root_repair_is_forgotten_so_the_next_delta_retries_it() {
    let mut state = CollectorState::new(Utc::now(), Vec::new(), Vec::new(), None);
    state.boot_settled = true;

    state.apply_live_delta(
        live_delta(vec![(
            "conv-child-1",
            root_test_summary(Some("conv-parent-1"), None),
        )]),
        0,
        false,
    );
    state.apply_live_delta(
        live_delta(vec![("conv-parent-1", root_test_summary(None, None))]),
        0,
        false,
    );
    let mut repairs = state.take_pending_root_repairs();
    repairs.sort();
    assert_eq!(
        repairs,
        vec![
            ("conv-child-1".to_string(), "conv-parent-1".to_string()),
            ("conv-parent-1".to_string(), "conv-parent-1".to_string()),
        ]
    );

    // The sink rejected the write: the entry must not stay recorded as applied.
    state.forget_failed_root_repair("conv-parent-1", "conv-root-elsewhere");
    assert_eq!(
        state.repaired_roots.get("conv-child-1").map(String::as_str),
        Some("conv-parent-1"),
        "a failed repair for another root must not clear this one"
    );
    state.forget_failed_root_repair("conv-child-1", "conv-parent-1");

    state.apply_live_delta(
        live_delta(vec![("conv-parent-1", root_test_summary(None, None))]),
        0,
        false,
    );
    assert_eq!(
        state.take_pending_root_repairs(),
        vec![("conv-child-1".to_string(), "conv-parent-1".to_string())],
        "the retried delta must re-queue the repair"
    );
}

fn ls_test_event(request_id: &str, conversation_id: &str, parent: Option<&str>) -> UsageEvent {
    UsageEvent {
        timestamp_utc: "2026-11-27T10:00:00Z".to_string(),
        request_id: request_id.to_string(),
        provider: "gemini".to_string(),
        model: "gemini-4-hydrogen".to_string(),
        input_tokens: 10,
        output_tokens: 5,
        cached_tokens: 0,
        reasoning_tokens: 0,
        latency_ms: 100,
        source: "proxy".to_string(),
        response_id: Some(format!("resp-{request_id}")),
        conversation_id: Some(conversation_id.to_string()),
        root_conversation_id: None,
        parent_conversation_id: parent.map(str::to_string),
        cache_write_tokens: 0,
        ttft_ms: None,
        model_display_name: None,
        telemetry_source: TelemetrySource::Ls,
        cascade_step_index: Some(0),
        project: None,
    }
}

fn drain_root_repairs(state: &mut CollectorState, sink: &SqliteUsageSink) -> usize {
    state
        .take_pending_root_repairs()
        .into_iter()
        .map(|(cid, root)| {
            sink.repair_root_for_conversation(&cid, &root)
                .expect("repair root")
        })
        .sum()
}

#[test]
fn a_child_row_written_before_its_parent_summary_is_repaired_when_the_parent_arrives() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");
    sink.record_batch_checked(
        &[ls_test_event(
            "ls:child:1:0",
            "conv-child-1",
            Some("conv-parent-1"),
        )],
        None,
    )
    .expect("record child row");

    let mut state = CollectorState::new(Utc::now(), Vec::new(), Vec::new(), None);
    state.boot_settled = true;

    // Child summary first: the parent is not in the map, so nothing is repaired yet.
    state.apply_live_delta(
        live_delta(vec![(
            "conv-child-1",
            root_test_summary(Some("conv-parent-1"), None),
        )]),
        0,
        false,
    );
    assert_eq!(drain_root_repairs(&mut state, &sink), 0);
    assert_eq!(
        sink.read_all_events().expect("read events")[0].root_conversation_id,
        None,
        "an unknown parent leaves the root NULL"
    );

    // Parent summary arrives: the row written above is corrected, without a rescan (the
    // parent's own parentless row is repaired to its own root in the same drain).
    state.apply_live_delta(
        live_delta(vec![("conv-parent-1", root_test_summary(None, None))]),
        0,
        false,
    );
    assert_eq!(drain_root_repairs(&mut state, &sink), 1);
    assert_eq!(
        sink.read_all_events().expect("read events")[0]
            .root_conversation_id
            .as_deref(),
        Some("conv-parent-1")
    );

    // Idempotent: a re-delivered delta writes nothing.
    state.apply_live_delta(
        live_delta(vec![("conv-parent-1", root_test_summary(None, None))]),
        0,
        false,
    );
    assert_eq!(drain_root_repairs(&mut state, &sink), 0);
}

#[test]
fn a_late_root_repair_is_not_deduped_away_by_one_that_ran_before_the_rows_existed() {
    let tmp = TempDir::new().expect("temp dir");
    let sink = SqliteUsageSink::new(tmp.path()).expect("sink init");
    let mut state = CollectorState::new(Utc::now(), Vec::new(), Vec::new(), None);
    state.boot_settled = true;

    // The race: `apply_live_delta` queues (child, parent) and the repair runs while the
    // child has no rows yet — 0 rows updated, marker set anyway.
    state.apply_live_delta(
        live_delta(vec![("conv-parent-1", root_test_summary(None, None))]),
        0,
        false,
    );
    state.apply_live_delta(
        live_delta(vec![(
            "conv-child-1",
            root_test_summary(Some("conv-parent-1"), None),
        )]),
        0,
        false,
    );
    assert_eq!(drain_root_repairs(&mut state, &sink), 0);
    assert_eq!(
        state.repaired_roots.get("conv-child-1").map(String::as_str),
        Some("conv-parent-1"),
        "the marker is set even though nothing was written"
    );

    // Only now does the batch land, with the NULL root it resolved before the parent arrived.
    sink.record_batch_checked(
        &[ls_test_event(
            "ls:child:1:0",
            "conv-child-1",
            Some("conv-parent-1"),
        )],
        None,
    )
    .expect("record child row");

    // The post-ingest re-check must not be deduped away by that stale marker.
    state.queue_root_repairs_forced(std::slice::from_ref(&"conv-child-1".to_string()));
    assert_eq!(drain_root_repairs(&mut state, &sink), 1);
    assert_eq!(
        sink.read_all_events().expect("read events")[0]
            .root_conversation_id
            .as_deref(),
        Some("conv-parent-1")
    );

    // A second forced pass is idempotent.
    state.queue_root_repairs_forced(std::slice::from_ref(&"conv-child-1".to_string()));
    assert_eq!(drain_root_repairs(&mut state, &sink), 0);
}

#[test]
fn recorded_root_is_the_resolved_root_never_the_direct_parent() {
    let catalog = make_catalog();
    let step = make_planner_step(
        "CORTEX_STEP_STATUS_DONE",
        "MODEL_PLACEHOLDER_M335",
        Some(LsModelUsage {
            model: Some("MODEL_PLACEHOLDER_M335".to_string()),
            input_tokens: 10,
            output_tokens: 5,
            response_output_tokens: 5,
            response_id: Some("resp-root-write".to_string()),
            ..Default::default()
        }),
        Vec::new(),
        "2026-11-27T10:00:00Z",
        None,
        Some("2026-11-27T10:00:01Z"),
        None,
    );
    let child_summary = root_test_summary(Some("conv-parent-1"), None);

    let without_chain = process_steps_slice(
        "conv-child-1",
        Some(&child_summary),
        0,
        std::slice::from_ref(&step),
        &catalog,
        None,
        Utc::now(),
    );
    let NormalizedStepEntry::Planner { calls, .. } = &without_chain.entries[0] else {
        panic!("expected planner entry");
    };
    assert_eq!(
        calls[0].event.root_conversation_id, None,
        "with no summaries map the omitted root stays NULL"
    );
    assert_eq!(
        calls[0].event.parent_conversation_id.as_deref(),
        Some("conv-parent-1"),
        "the parent edge is still recorded as a fact"
    );

    let mut summaries = HashMap::new();
    summaries.insert("conv-child-1".to_string(), child_summary.clone());
    summaries.insert(
        "conv-parent-1".to_string(),
        root_test_summary(Some("conv-root-1"), None),
    );
    summaries.insert("conv-root-1".to_string(), root_test_summary(None, None));
    let resolved_root = resolve_root_conversation("conv-child-1", &summaries);

    let with_chain = process_steps_slice_with_project(
        "conv-child-1",
        Some(&child_summary),
        None,
        resolved_root.as_deref(),
        0,
        std::slice::from_ref(&step),
        &catalog,
        None,
        Utc::now(),
    );
    let NormalizedStepEntry::Planner { calls, .. } = &with_chain.entries[0] else {
        panic!("expected planner entry");
    };
    assert_eq!(
        calls[0].event.root_conversation_id.as_deref(),
        Some("conv-root-1")
    );
}

#[test]
fn openrouter_models_classify_before_ollama_codex_and_gemini_without_regressing_other_providers() {
    let mut catalog = make_catalog();
    catalog.update(
        vec![
            LsModelConfig {
                label: Some("GPT-5.4 (OpenRouter)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M708".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://or--openai~sgpt-5.4~ehigh".to_string()),
                model_id: Some("companion/or--openai~sgpt-5.4-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("DeepSeek R1 (OpenRouter)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M715".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://or--deepseek~sdeepseek-r1~ehigh".to_string()),
                model_id: Some("companion/or--deepseek~sdeepseek-r1-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Gemini 3.1 Pro (OpenRouter)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M712".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some(
                    "gemini-api://or--google~sgemini-3.1-pro-preview~ehigh".to_string(),
                ),
                model_id: Some("companion/or--google~sgemini-3.1-pro-preview-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Claude Sonnet 4.6 (OpenRouter)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M704".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://or--anthropic~sclaude-sonnet-4.6".to_string()),
                model_id: Some("companion/or--anthropic~sclaude-sonnet-4.6".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            // Sibling providers that must stay unchanged.
            LsModelConfig {
                label: Some("GPT-5.4 (Codex)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M351".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gpt-5.4".to_string()),
                model_id: Some("companion/gpt-5.4-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("DeepSeek V4 Pro (Ollama)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M365".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://deepseek-v4-pro:0813".to_string()),
                model_id: Some("companion/deepseek-v4-pro:0813".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
        ],
        Instant::now(),
    );

    let proxy_usage = LsModelUsage {
        api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
        response_header: Some(LsResponseHeaderFingerprint {
            response_id: Some("agyc-or-1".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };

    // 1. Companion catalog OpenRouter models must all classify as "openrouter".
    for (enum_id, expected_model) in [
        ("MODEL_PLACEHOLDER_M708", "openai/gpt-5.4"),
        ("MODEL_PLACEHOLDER_M715", "deepseek/deepseek-r1"),
        ("MODEL_PLACEHOLDER_M712", "google/gemini-3.1-pro-preview"),
        ("MODEL_PLACEHOLDER_M704", "anthropic/claude-sonnet-4.6"),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                generator_model: Some(enum_id.to_string()),
                ..Default::default()
            },
            &proxy_usage,
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{enum_id}");
        assert_eq!(attr.provider, "openrouter", "{enum_id}");
        assert_eq!(attr.model, expected_model, "{enum_id}");
    }

    // 2. Non-catalog proxy turns with canonical <org>/<model>, raw or-- slug, or "(OpenRouter)" display name.
    for (model_id, display_name, expected_model) in [
        ("openai/gpt-5.4", None, "openai/gpt-5.4"),
        ("deepseek/deepseek-r1", None, "deepseek/deepseek-r1"),
        (
            "google/gemini-3.1-pro-preview",
            None,
            "google/gemini-3.1-pro-preview",
        ),
        (
            "or--anthropic~sclaude-sonnet-4.6",
            None,
            "anthropic/claude-sonnet-4.6",
        ),
        (
            "custom-alias",
            Some("Custom Model (OpenRouter)"),
            "custom-alias",
        ),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                model_info: Some(LsModelInfo {
                    model_id: Some(model_id.to_string()),
                    display_name: display_name.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            },
            &proxy_usage,
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{model_id}");
        assert_eq!(attr.provider, "openrouter", "{model_id}");
        assert_eq!(attr.model, expected_model, "{model_id}");
    }

    // 3. Existing Gemini, Codex, and Ollama catalog models remain unchanged.
    for (enum_id, expected_provider, expected_model) in [
        ("MODEL_PLACEHOLDER_M335", "gemini", "gemini-4-hydrogen"),
        ("MODEL_PLACEHOLDER_M351", "openai-codex", "gpt-5.4"),
        ("MODEL_PLACEHOLDER_M365", "ollama", "deepseek-v4-pro:0813"),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                generator_model: Some(enum_id.to_string()),
                ..Default::default()
            },
            &proxy_usage,
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{enum_id}");
        assert_eq!(attr.provider, expected_provider, "{enum_id}");
        assert_eq!(attr.model, expected_model, "{enum_id}");
    }

    // 4. Legacy OpenCode Go models resolve to provider "opencode-go" with bare upstream model IDs
    //    matching the proxy tee (never falling back to "gemini" and never retaining `ocgo-`).
    for (model_id, display_name, expected_model) in [
        (
            "companion/ocgo-deepseek-v4.1-flash-max",
            Some("DeepSeek V4.1 Flash (OpenCode Go) (Max)"),
            "deepseek-v4.1-flash",
        ),
        (
            "gemini-api://ocgo-grok-4.7",
            Some("Grok 4.7 (OpenCode Go)"),
            "grok-4.7",
        ),
        (
            "companion/ocgo-qwen4-max",
            Some("Qwen4 Max (OpenCode Go)"),
            "qwen4-max",
        ),
        (
            "companion/ocgo--claude-haiku-5-5~ehigh",
            None,
            "claude-haiku-5-5",
        ),
        ("ocgo--qwen4-max", None, "qwen4-max"),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                model_info: Some(LsModelInfo {
                    model_id: Some(model_id.to_string()),
                    display_name: display_name.map(str::to_string),
                    api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            &proxy_usage,
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{model_id}");
        assert_eq!(attr.provider, "opencode-go", "{model_id}");
        assert_eq!(attr.model, expected_model, "{model_id}");
    }
}

#[test]
fn resolve_attribution_decodes_canonical_routing_slug_model_urls_without_stripping_non_gemini_suffixes()
 {
    let mut catalog = make_catalog();
    catalog.update(
        vec![
            LsModelConfig {
                label: Some("Gemini 4 Hydrogen (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M335".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://gemini--gemini-4-hydrogen~ehigh".to_string()),
                model_id: Some("companion/gemini-4-hydrogen-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("o3-mini-high (Codex) (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M352".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://codex--o3-mini-high~ehigh".to_string()),
                model_id: Some("companion/o3-mini-high-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Gemma 4 31B (Ollama) (Thinking On)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M366".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://ollama--gemma4~c31b~eon".to_string()),
                model_id: Some("companion/gemma4:31b-on".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Llama 4 Maverick Free (OpenRouter) (Extra High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M709".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some(
                    "gemini-api://or--meta-llama~sllama-4-maverick~cfree~exhigh".to_string(),
                ),
                model_id: Some(
                    "companion/or--meta-llama~sllama-4-maverick~cfree-xhigh".to_string(),
                ),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("Qwen4 Max (OpenCode Go) (Max)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M805".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://ocgo--qwen4-max~emax".to_string()),
                model_id: Some("companion/ocgo-qwen4-max-max".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
        ],
        Instant::now(),
    );

    let proxy_usage = LsModelUsage {
        api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
        response_header: Some(LsResponseHeaderFingerprint {
            response_id: Some("agyc-canonical-1".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };

    for (enum_id, expected_provider, expected_model) in [
        ("MODEL_PLACEHOLDER_M335", "gemini", "gemini-4-hydrogen"),
        ("MODEL_PLACEHOLDER_M352", "openai-codex", "o3-mini-high"),
        ("MODEL_PLACEHOLDER_M366", "ollama", "gemma4:31b"),
        (
            "MODEL_PLACEHOLDER_M709",
            "openrouter",
            "meta-llama/llama-4-maverick:free",
        ),
        ("MODEL_PLACEHOLDER_M805", "opencode-go", "qwen4-max"),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                generator_model: Some(enum_id.to_string()),
                ..Default::default()
            },
            &proxy_usage,
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{enum_id}");
        assert_eq!(attr.provider, expected_provider, "{enum_id}");
        assert_eq!(attr.model, expected_model, "{enum_id}");
    }

    // Uncatalogued meta.model_info.model_url decodes structurally without cross-provider guessing.
    for (model_url, expected_provider, expected_model) in [
        (
            "gemini-api://codex--o3-mini-high~elow",
            "openai-codex",
            "o3-mini-high",
        ),
        (
            "gemini-api://ocgo--qwen4-max~ehigh",
            "opencode-go",
            "qwen4-max",
        ),
        (
            "gemini-api://ollama--gpt-6.2-sol~eon",
            "ollama",
            "gpt-6.2-sol",
        ),
        (
            "gemini-api://gemini--gemini-4-hydrogen-tiered~ehigh",
            "gemini",
            "gemini-4-hydrogen",
        ),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                model_info: Some(LsModelInfo {
                    model_url: Some(model_url.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            &LsModelUsage::default(),
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{model_url}");
        assert_eq!(attr.provider, expected_provider, "{model_url}");
        assert_eq!(attr.model, expected_model, "{model_url}");
    }

    // Built-in session header still overrides unbadged gemini-api:// catalog URL to builtin/antigravity.
    let mut builtin_guard_catalog = ModelCatalog::default();
    builtin_guard_catalog.update(
        vec![LsModelConfig {
            label: Some("Gemini 4 Hydrogen".to_string()),
            model_or_alias: Some(LsModelOrAlias {
                model: Some("MODEL_PLACEHOLDER_M391".to_string()),
                alias: None,
            }),
            provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
            model_url: Some("gemini-api://gemini--gemini-4-hydrogen".to_string()),
            model_id: None,
            context_window_options: Vec::new(),
            ..LsModelConfig::default()
        }],
        Instant::now(),
    );
    let builtin_override = resolve_attribution(
        &LsStepMetadata {
            generator_model: Some("MODEL_PLACEHOLDER_M391".to_string()),
            ..Default::default()
        },
        &LsModelUsage {
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_header: Some(LsResponseHeaderFingerprint {
                session_id_upper: Some("sess-builtin".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        &builtin_guard_catalog,
    );
    assert_eq!(builtin_override.source, "builtin");
    assert_eq!(builtin_override.provider, "antigravity");
    assert_eq!(builtin_override.model, "gemini-4-hydrogen");

    // Mixed-case canonical URLs with ~0, ~s, ~c, and ~e escapes decode structurally.
    for (model_url, expected_provider, expected_model) in [
        (
            "gemini-api://or--Anthropic~sClaude-Sonnet-4.6~cfree~exhigh",
            "openrouter",
            "Anthropic/Claude-Sonnet-4.6:free",
        ),
        (
            "gemini-api://ollama--Gemma4~c31B~eoff",
            "ollama",
            "Gemma4:31B",
        ),
        (
            "gemini-api://codex--GPT-6.2-Sol~emax",
            "openai-codex",
            "GPT-6.2-Sol",
        ),
        (
            "gemini-api://gemini--Gemini-4-Hydrogen~0beta~eminimal",
            "gemini",
            "Gemini-4-Hydrogen~beta",
        ),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                model_info: Some(LsModelInfo {
                    model_url: Some(model_url.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            &LsModelUsage::default(),
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{model_url}");
        assert_eq!(attr.provider, expected_provider, "{model_url}");
        assert_eq!(attr.model, expected_model, "{model_url}");
    }
}

#[test]
fn resolve_attribution_resolves_canonical_deepseek_v4_1_flash_with_and_without_model_url() {
    let mut catalog = ModelCatalog::default();
    catalog.update(
        vec![
            LsModelConfig {
                label: Some("DeepSeek V4.1 Flash (Ollama) (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M372".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://ollama--deepseek-v4.1-flash~ehigh".to_string()),
                model_id: Some("companion/deepseek-v4.1-flash-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: Some("DeepSeek V4.1 Flash (OpenRouter) (High)".to_string()),
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M748".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: Some("gemini-api://or--deepseek-v4.1-flash~ehigh".to_string()),
                model_id: Some("companion/or--deepseek-v4.1-flash-high".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            // Fallback entries WITHOUT model_url and WITHOUT display label:
            LsModelConfig {
                label: None,
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M387".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: None,
                model_id: Some("companion/deepseek-v4.1-flash-low".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
            LsModelConfig {
                label: None,
                model_or_alias: Some(LsModelOrAlias {
                    model: Some("MODEL_PLACEHOLDER_M747".to_string()),
                    alias: None,
                }),
                provider: Some("MODEL_PROVIDER_GOOGLE".to_string()),
                model_url: None,
                model_id: Some("companion/or--deepseek-v4.1-flash-medium".to_string()),
                context_window_options: Vec::new(),
                ..LsModelConfig::default()
            },
        ],
        Instant::now(),
    );

    let proxy_usage = LsModelUsage {
        api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
        response_header: Some(LsResponseHeaderFingerprint {
            response_id: Some("resp-ds-1".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };

    for (enum_id, expected_provider, expected_model) in [
        (
            "MODEL_PLACEHOLDER_M372",
            "ollama",
            "deepseek-v4.1-flash:1214",
        ),
        (
            "MODEL_PLACEHOLDER_M748",
            "openrouter",
            "deepseek/deepseek-v4.1-flash-1214",
        ),
        (
            "MODEL_PLACEHOLDER_M387",
            "ollama",
            "deepseek-v4.1-flash:1214",
        ),
        (
            "MODEL_PLACEHOLDER_M747",
            "openrouter",
            "deepseek/deepseek-v4.1-flash-1214",
        ),
    ] {
        let attr = resolve_attribution(
            &LsStepMetadata {
                generator_model: Some(enum_id.to_string()),
                ..Default::default()
            },
            &proxy_usage,
            &catalog,
        );
        assert_eq!(attr.source, "proxy", "{enum_id}");
        assert_eq!(attr.provider, expected_provider, "{enum_id}");
        assert_eq!(attr.model, expected_model, "{enum_id}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ls_collector_ro_models_snapshot_retains_entries_respects_30s_ttl_and_bounds_timeout() {
    let hits = Arc::new(AtomicUsize::new(0));
    let delay_ms = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let delay_srv = Arc::clone(&delay_ms);

    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(move || {
                let hits = Arc::clone(&hits_srv);
                let delay = Arc::clone(&delay_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let d = delay.load(Ordering::SeqCst) as u64;
                    if d > 0 {
                        tokio::time::sleep(Duration::from_millis(d)).await;
                    }
                    axum::Json(serde_json::json!({
                        "clientModelConfigs": [
                            {
                                "label": "Claude Opus 5.5 (High)",
                                "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                                "provider": "MODEL_PROVIDER_ANTHROPIC",
                                "modelId": "claude-opus-5-5-high",
                                "quotaInfo": { "remainingFraction": 0.45 },
                                "disabled": false
                            },
                            {
                                "label": "Gemini 4 Hydrogen (High)",
                                "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M336" },
                                "provider": "MODEL_PROVIDER_GOOGLE",
                                "modelUrl": "gemini-api://gemini--gemini-4-hydrogen~ehigh",
                                "modelId": "companion/gemini-4-hydrogen-high",
                                "quotaInfo": { "remainingFraction": 1.0 },
                                "disabled": false
                            }
                        ],
                        "cachedCascadeModelConfigs": [
                            {
                                "label": "Cached Battle Model",
                                "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M599" },
                                "modelId": "cached-battle-model",
                                "disabled": false
                            }
                        ]
                    }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(|| async {
                let mut resp = Response::new(Body::from(encode_connect_frame(0x00, b"{}")));
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/connect+json"),
                );
                resp
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    let (tx, rx) = watch::channel(false);
    let handle = spawn_ls_collector(client, sink, LsCollectorConfig::default(), rx);

    let (connected, models) = handle.ro_models_snapshot(Duration::from_millis(500)).await;
    assert!(connected);
    assert_eq!(models.len(), 3);
    let builtin = models
        .iter()
        .find(|m| m.label == "Claude Opus 5.5 (High)")
        .expect("builtin");
    assert!(builtin.in_client_configs);
    assert_eq!(builtin.quota_remaining_fraction, Some(0.45));

    let proxy = models
        .iter()
        .find(|m| m.label == "Gemini 4 Hydrogen (High)")
        .expect("proxy");
    assert!(proxy.in_client_configs);
    assert_eq!(proxy.quota_remaining_fraction, None);

    let cached = models
        .iter()
        .find(|m| m.label == "Cached Battle Model")
        .expect("cached");
    assert!(!cached.in_client_configs);

    // Subsequent call within 30s TTL must not trigger a second RPC.
    let hits_after_first = hits.load(Ordering::SeqCst);
    let (connected2, models2) = handle.ro_models_snapshot(Duration::from_millis(500)).await;
    assert!(connected2);
    assert_eq!(models2.len(), 3);
    assert_eq!(hits.load(Ordering::SeqCst), hits_after_first);

    // Wall-clock TTL helper rejects backward clock jump.
    let mut pure_cat = ModelCatalog::default();
    pure_cat.update_at_epoch_ms(Vec::new(), Instant::now(), 100_000);
    assert!(pure_cat.models_snapshot_is_fresh(Duration::from_secs(30), 129_999));
    assert!(!pure_cat.models_snapshot_is_fresh(Duration::from_secs(30), 130_000));
    assert!(!pure_cat.models_snapshot_is_fresh(Duration::from_secs(30), 99_000));

    // Bounded cold hydration timeout on a slow LS returns promptly.
    let (tx_slow, rx_slow) = watch::channel(false);
    let slow_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse(TEST_CSRF).expect("csrf"),
    )
    .expect("client");
    delay_ms.store(300, Ordering::SeqCst);
    let tmp_slow = TempDir::new().expect("tmp slow");
    let sink_slow = Arc::new(SqliteUsageSink::new(tmp_slow.path().join("usage")).expect("sink"));
    let slow_handle = spawn_ls_collector(
        slow_client,
        sink_slow,
        LsCollectorConfig::default(),
        rx_slow,
    );
    let started = Instant::now();
    let (slow_conn, slow_models) = slow_handle
        .ro_models_snapshot(Duration::from_millis(40))
        .await;
    assert!(slow_conn);
    assert!(slow_models.is_empty());
    assert!(started.elapsed() < Duration::from_millis(200));

    let _ = tx.send(true);
    let _ = tx_slow.send(true);
    srv.abort();
}
