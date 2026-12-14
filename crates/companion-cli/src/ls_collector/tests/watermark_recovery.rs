use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use chrono::{SecondsFormat, Utc};
use companion_core::{
    CsrfToken, LsEndpoint, LsSyncWatermark, SqliteUsageSink, TelemetrySource, UsageEvent,
    query_session_usage,
};
use companion_providers::{
    LsClient, LsModelUsage, LsStepMetadata, LsSummaryDelta, LsTrajectoryStep, LsTrajectorySummary,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::watch;

use super::super::state::CollectorState;
use super::super::steps::{STEP_TYPE_CHECKPOINT, STEP_TYPE_PLANNER_RESPONSE, is_step_terminal};
use super::super::{
    CascadeFoldState, LsCollectorConfig, NormalizedStepEntry, process_steps_slice,
    spawn_ls_collector,
};
use super::{TEST_CSRF, encode_connect_frame, make_catalog, make_planner_step};

fn make_ollama_step_json(
    status: &str,
    created_at: &str,
    finished_at: &str,
    uncached: u64,
    cached: u64,
    out: u64,
    resp_id: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": STEP_TYPE_PLANNER_RESPONSE,
        "status": status,
        "metadata": {
            "createdAt": created_at,
            "viewableAt": created_at,
            "finishedGeneratingAt": finished_at,
            "completedAt": finished_at,
            "generatorModel": "MODEL_PLACEHOLDER_M701",
            "modelUsage": {
                "model": "MODEL_PLACEHOLDER_M701",
                "inputTokens": uncached.to_string(),
                "cacheReadTokens": cached.to_string(),
                "outputTokens": out.to_string(),
                "responseOutputTokens": out.to_string(),
                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                "responseId": resp_id,
                "responseHeader": { "responseId": resp_id }
            }
        }
    })
}

fn make_bare_step_json(step_type: &str, status: &str) -> serde_json::Value {
    serde_json::json!({
        "type": step_type,
        "status": status
    })
}

#[test]
fn non_planner_non_blocking_statuses_and_non_done_checkpoints_advance_without_suppressing_cache_break()
 {
    let catalog = make_catalog();
    let mk_usage = |uncached: u64, cached: u64, out: u64, resp_id: &str| {
        Some(LsModelUsage {
            input_tokens: uncached,
            cache_read_tokens: cached,
            output_tokens: out,
            response_output_tokens: out,
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_id: Some(resp_id.to_string()),
            ..Default::default()
        })
    };

    // 1. Table: non-planner/non-checkpoint steps across all terminal & in-flight statuses must
    // advance `new_step_offset` with `hit_non_terminal == false` without blocking subsequent steps.
    let non_planner_types: [Option<&str>; 3] = [
        Some("CORTEX_STEP_TYPE_GENERIC"),
        Some("CORTEX_STEP_TYPE_USER_INPUT"),
        None,
    ];
    let non_blocking_statuses: [Option<&str>; 10] = [
        Some("CORTEX_STEP_STATUS_INVALID"),
        Some("CORTEX_STEP_STATUS_RUNNING"),
        Some("CORTEX_STEP_STATUS_GENERATING"),
        Some("CORTEX_STEP_STATUS_PENDING"),
        Some("CORTEX_STEP_STATUS_WAITING"),
        Some("CORTEX_STEP_STATUS_SKIPPED"),
        Some("CORTEX_STEP_STATUS_CLEARED"),
        Some("CORTEX_STEP_STATUS_ERROR"),
        Some("CORTEX_STEP_STATUS_CANCELED"),
        None,
    ];

    for step_type in non_planner_types {
        for status in non_blocking_statuses {
            let blocker_candidate = LsTrajectoryStep {
                step_type: step_type.map(str::to_string),
                status: status.map(str::to_string),
                metadata: None,
            };
            let planner_1 = make_planner_step(
                "CORTEX_STEP_STATUS_DONE",
                "MODEL_PLACEHOLDER_M335",
                mk_usage(1_000, 0, 100, "resp-np-1"),
                Vec::new(),
                "2026-12-14T00:00:00Z",
                None,
                Some("2026-12-14T00:00:01Z"),
                None,
            );
            let checkpoint_done = LsTrajectoryStep {
                step_type: Some(STEP_TYPE_CHECKPOINT.to_string()),
                status: Some("CORTEX_STEP_STATUS_DONE".to_string()),
                metadata: None,
            };
            let planner_2 = make_planner_step(
                "CORTEX_STEP_STATUS_DONE",
                "MODEL_PLACEHOLDER_M335",
                mk_usage(800, 700, 80, "resp-np-2"),
                Vec::new(),
                "2026-12-14T00:00:02Z",
                None,
                Some("2026-12-14T00:00:03Z"),
                None,
            );

            let batch = process_steps_slice(
                "conv-non-planner-table",
                None,
                0,
                &[blocker_candidate, planner_1, checkpoint_done, planner_2],
                &catalog,
                None,
                Utc::now(),
            );
            assert_eq!(
                batch.new_step_offset, 4,
                "non-planner ({step_type:?}, {status:?}) must advance past all 4 steps"
            );
            assert!(
                !batch.hit_non_terminal,
                "non-planner ({step_type:?}, {status:?}) must not set hit_non_terminal"
            );
            assert_eq!(batch.entries.len(), 3);

            let mut fold = CascadeFoldState::new("traj-table".to_string(), 0);
            fold.apply_batch(&batch);
            assert_eq!(fold.step_offset, 4);
            assert_eq!(fold.recent_calls.len(), 2);
        }
    }

    // 2. PLANNER_RESPONSE: INVALID/SKIPPED/CLEARED are terminal and advance; GENERATING/RUNNING/DONE-no-meta hold.
    for terminal_status in [
        "CORTEX_STEP_STATUS_INVALID",
        "CORTEX_STEP_STATUS_SKIPPED",
        "CORTEX_STEP_STATUS_CLEARED",
    ] {
        let step = LsTrajectoryStep {
            step_type: Some(STEP_TYPE_PLANNER_RESPONSE.to_string()),
            status: Some(terminal_status.to_string()),
            metadata: None,
        };
        assert!(
            is_step_terminal(&step),
            "PLANNER_RESPONSE | {terminal_status} must be terminal"
        );
        let batch = process_steps_slice(
            "conv-planner-term",
            None,
            10,
            &[step],
            &catalog,
            None,
            Utc::now(),
        );
        assert_eq!(batch.new_step_offset, 11);
        assert!(!batch.hit_non_terminal);
    }

    let planner_generating = make_planner_step(
        "CORTEX_STEP_STATUS_GENERATING",
        "MODEL_PLACEHOLDER_M335",
        None,
        Vec::new(),
        "2026-12-14T00:01:00Z",
        None,
        None,
        None,
    );
    let planner_running = make_planner_step(
        "CORTEX_STEP_STATUS_RUNNING",
        "MODEL_PLACEHOLDER_M335",
        None,
        Vec::new(),
        "2026-12-14T00:01:01Z",
        None,
        None,
        None,
    );
    let planner_done_no_meta = LsTrajectoryStep {
        step_type: Some(STEP_TYPE_PLANNER_RESPONSE.to_string()),
        status: Some("CORTEX_STEP_STATUS_DONE".to_string()),
        metadata: None,
    };
    let planner_done_empty_meta = LsTrajectoryStep {
        step_type: Some(STEP_TYPE_PLANNER_RESPONSE.to_string()),
        status: Some("CORTEX_STEP_STATUS_DONE".to_string()),
        metadata: Some(LsStepMetadata::default()),
    };
    for held in [
        planner_generating,
        planner_running,
        planner_done_no_meta,
        planner_done_empty_meta,
    ] {
        assert!(!is_step_terminal(&held));
        let batch = process_steps_slice(
            "conv-planner-hold",
            None,
            10,
            &[held],
            &catalog,
            None,
            Utc::now(),
        );
        assert_eq!(batch.new_step_offset, 10);
        assert!(batch.hit_non_terminal);
    }

    // 3. Non-DONE terminal CHECKPOINT (ERROR, CANCELED, INVALID, SKIPPED, CLEARED) with and without
    // calls must advance without suppressing cache_break on the next PLANNER_RESPONSE, whereas DONE
    // CHECKPOINT marks the next cached==0 PLANNER_RESPONSE as cold_start=true, cache_break=false.
    for cp_status in [
        "CORTEX_STEP_STATUS_ERROR",
        "CORTEX_STEP_STATUS_CANCELED",
        "CORTEX_STEP_STATUS_INVALID",
        "CORTEX_STEP_STATUS_SKIPPED",
        "CORTEX_STEP_STATUS_CLEARED",
    ] {
        for with_calls in [false, true] {
            let p1 = make_planner_step(
                "CORTEX_STEP_STATUS_DONE",
                "MODEL_PLACEHOLDER_M335",
                mk_usage(1_000, 0, 100, "resp-cp-1"),
                Vec::new(),
                "2026-12-14T00:02:00Z",
                None,
                Some("2026-12-14T00:02:01Z"),
                None,
            );
            let cp = LsTrajectoryStep {
                step_type: Some(STEP_TYPE_CHECKPOINT.to_string()),
                status: Some(cp_status.to_string()),
                metadata: if with_calls {
                    Some(LsStepMetadata {
                        created_at: Some("2026-12-14T00:02:02Z".to_string()),
                        finished_generating_at: Some("2026-12-14T00:02:03Z".to_string()),
                        generator_model: Some("MODEL_PLACEHOLDER_M467".to_string()),
                        model_usage: mk_usage(300, 0, 30, "resp-cp-mid"),
                        ..Default::default()
                    })
                } else {
                    None
                },
            };
            let p2 = make_planner_step(
                "CORTEX_STEP_STATUS_DONE",
                "MODEL_PLACEHOLDER_M335",
                mk_usage(1_200, 0, 110, "resp-cp-2"),
                Vec::new(),
                "2026-12-14T00:02:04Z",
                None,
                Some("2026-12-14T00:02:05Z"),
                None,
            );

            let batch = process_steps_slice(
                "conv-non-done-cp",
                None,
                0,
                &[p1, cp, p2],
                &catalog,
                None,
                Utc::now(),
            );
            assert_eq!(batch.new_step_offset, 3);
            assert!(!batch.hit_non_terminal);
            assert!(
                batch
                    .entries
                    .iter()
                    .all(|e| !matches!(e, NormalizedStepEntry::Checkpoint { .. })),
                "non-DONE checkpoint ({cp_status}, with_calls={with_calls}) must not emit Checkpoint"
            );

            let mut fold = CascadeFoldState::new("traj-cp".to_string(), 0);
            fold.apply_batch(&batch);
            let last_call = fold.recent_calls.back().expect("p2 call");
            assert!(
                !last_call.cold_start && last_call.cache_break,
                "non-DONE checkpoint ({cp_status}, with_calls={with_calls}) must not suppress cache_break"
            );
            if with_calls {
                assert_eq!(fold.recent_calls.len(), 3);
            } else {
                assert_eq!(fold.recent_calls.len(), 2);
            }
        }
    }

    // Contrast: DONE CHECKPOINT suppresses cache_break on the next cached==0 PLANNER_RESPONSE.
    let done_cp_batch = process_steps_slice(
        "conv-done-cp",
        None,
        0,
        &[
            make_planner_step(
                "CORTEX_STEP_STATUS_DONE",
                "MODEL_PLACEHOLDER_M335",
                mk_usage(1_000, 0, 100, "resp-dcp-1"),
                Vec::new(),
                "2026-12-14T00:03:00Z",
                None,
                Some("2026-12-14T00:03:01Z"),
                None,
            ),
            LsTrajectoryStep {
                step_type: Some(STEP_TYPE_CHECKPOINT.to_string()),
                status: Some("CORTEX_STEP_STATUS_DONE".to_string()),
                metadata: None,
            },
            make_planner_step(
                "CORTEX_STEP_STATUS_DONE",
                "MODEL_PLACEHOLDER_M335",
                mk_usage(800, 0, 90, "resp-dcp-2"),
                Vec::new(),
                "2026-12-14T00:03:02Z",
                None,
                Some("2026-12-14T00:03:03Z"),
                None,
            ),
        ],
        &catalog,
        None,
        Utc::now(),
    );
    let mut done_cp_fold = CascadeFoldState::new("traj-dcp".to_string(), 0);
    done_cp_fold.apply_batch(&done_cp_batch);
    let post_cp = done_cp_fold.recent_calls.back().expect("post-cp call");
    assert!(post_cp.cold_start);
    assert!(!post_cp.cache_break);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pinned_watermark_recovers_past_invalid_and_running_generic_steps_and_reconciles_ollama_history()
 {
    let cid = "1a75fb77-0000-4000-8000-000000000001";
    let traj_id = "traj-glm-1a75";

    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    let sink = Arc::new(SqliteUsageSink::new(&usage_dir).expect("sink"));

    // Seed exact 1a75fb77 pre-upgrade DB state:
    // - watermark pinned at step_offset = 2
    // - step 1 already reconciled
    // - steps 3 and 5 present as unreconciled proxy rows (`agyc-ollama-*`, cascade_step_index = NULL)
    sink.upsert_watermark(&LsSyncWatermark {
        cascade_id: cid.to_string(),
        trajectory_id: traj_id.to_string(),
        step_offset: 2,
        last_modified_utc: "2026-12-13T23:30:00Z".to_string(),
        updated_at_utc: "2026-12-13T23:27:35Z".to_string(),
    })
    .expect("seed watermark");

    let seed_events = vec![
        UsageEvent {
            timestamp_utc: "2026-12-13T23:27:30Z".to_string(),
            request_id: format!("ls:{cid}:1:0:1765668450000000"),
            provider: "ollama".to_string(),
            model: "glm-5.3".to_string(),
            input_tokens: 31_665,
            output_tokens: 256,
            cached_tokens: 0,
            reasoning_tokens: 0,
            latency_ms: 1_000,
            source: "proxy".to_string(),
            response_id: Some("agyc-ollama-step1".to_string()),
            conversation_id: Some(cid.to_string()),
            root_conversation_id: Some(cid.to_string()),
            parent_conversation_id: None,
            cache_write_tokens: 0,
            ttft_ms: Some(120),
            model_display_name: Some("GLM-5.3 (Ollama)".to_string()),
            telemetry_source: TelemetrySource::Reconciled,
            cascade_step_index: Some(1),
            project: None,
        },
        UsageEvent {
            timestamp_utc: "2026-12-13T23:28:00Z".to_string(),
            request_id: "proxy-req-step3".to_string(),
            provider: "ollama".to_string(),
            model: "glm-5.3".to_string(),
            input_tokens: 85_000,
            output_tokens: 180,
            cached_tokens: 72_000,
            reasoning_tokens: 0,
            latency_ms: 900,
            source: "proxy".to_string(),
            response_id: Some("agyc-ollama-step3".to_string()),
            conversation_id: Some(cid.to_string()),
            root_conversation_id: None,
            parent_conversation_id: None,
            cache_write_tokens: 0,
            ttft_ms: None,
            model_display_name: None,
            telemetry_source: TelemetrySource::Proxy,
            cascade_step_index: None,
            project: None,
        },
        UsageEvent {
            timestamp_utc: "2026-12-13T23:29:00Z".to_string(),
            request_id: "proxy-req-step5".to_string(),
            provider: "ollama".to_string(),
            model: "glm-5.3".to_string(),
            input_tokens: 115_000,
            output_tokens: 207,
            cached_tokens: 114_924,
            reasoning_tokens: 0,
            latency_ms: 800,
            source: "proxy".to_string(),
            response_id: Some("agyc-ollama-step5".to_string()),
            conversation_id: Some(cid.to_string()),
            root_conversation_id: None,
            parent_conversation_id: None,
            cache_write_tokens: 0,
            ttft_ms: None,
            model_display_name: None,
            telemetry_source: TelemetrySource::Proxy,
            cascade_step_index: None,
            project: None,
        },
    ];
    sink.record_batch_checked(&seed_events, None)
        .expect("seed events");

    let steps = Arc::new(vec![
        make_bare_step_json("CORTEX_STEP_TYPE_USER_INPUT", "CORTEX_STEP_STATUS_DONE"),
        make_ollama_step_json(
            "CORTEX_STEP_STATUS_DONE",
            "2026-12-13T23:27:29Z",
            "2026-12-13T23:27:30Z",
            31_665,
            0,
            256,
            "agyc-ollama-step1",
        ),
        make_bare_step_json("CORTEX_STEP_TYPE_GENERIC", "CORTEX_STEP_STATUS_INVALID"),
        make_ollama_step_json(
            "CORTEX_STEP_STATUS_DONE",
            "2026-12-13T23:27:59Z",
            "2026-12-13T23:28:00Z",
            13_000,
            72_000,
            180,
            "agyc-ollama-step3",
        ),
        make_bare_step_json("CORTEX_STEP_TYPE_GENERIC", "CORTEX_STEP_STATUS_RUNNING"),
        make_ollama_step_json(
            "CORTEX_STEP_STATUS_DONE",
            "2026-12-13T23:28:59Z",
            "2026-12-13T23:29:00Z",
            76,
            114_924,
            207,
            "agyc-ollama-step5",
        ),
    ]);

    let steps_calls = Arc::new(AtomicUsize::new(0));
    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let boot_payload = serde_json::json!({
        "updates": {
            cid: {
                "trajectoryId": traj_id,
                "stepCount": steps.len(),
                "status": "CASCADE_RUN_STATUS_IDLE",
                "createdTime": "2026-12-13T23:27:00Z",
                "lastModifiedTime": "2026-12-13T23:29:00Z"
            }
        }
    });
    delta_tx
        .send(encode_connect_frame(
            0x00,
            boot_payload.to_string().as_bytes(),
        ))
        .expect("send boot frame");

    let steps_c = Arc::clone(&steps);
    let calls_c = Arc::clone(&steps_calls);
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "GLM-5.3 (Ollama)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M701" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelUrl": "gemini-api://glm-5.3",
                        "modelId": "companion/glm-5.3"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let steps = Arc::clone(&steps_c);
                let calls = Arc::clone(&calls_c);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let off = req["stepOffset"].as_u64().unwrap_or(0) as usize;
                    let slice = if off < steps.len() {
                        &steps[off..]
                    } else {
                        &[]
                    };
                    axum::Json(serde_json::json!({ "steps": slice }))
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(|| async {
                axum::Json(serde_json::json!({
                    "generatorMetadata": [{
                        "chatModel": {
                            "model": "MODEL_PLACEHOLDER_M701",
                            "usage": {
                                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                                "responseId": "agyc-ollama-step5"
                            },
                            "chatStartMetadata": {
                                "contextWindowMetadata": { "maxContextTokens": "835584" }
                            }
                        }
                    }]
                }))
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
            cascade_debounce: Duration::from_millis(15),
            ..Default::default()
        },
        rx,
    );

    // Wait for background N -> N+1 watermark catch-up from 2 -> 6.
    let deadline = Instant::now() + Duration::from_millis(700);
    loop {
        let wms = sink.load_all_watermarks().expect("load watermarks");
        if wms
            .iter()
            .any(|wm| wm.cascade_id == cid && wm.step_offset == steps.len() as u32)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "watermark failed to advance past GENERIC | INVALID/RUNNING to {}: {wms:?}",
            steps.len()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Confirm no spin loop after catch-up.
    let calls_after_catchup = steps_calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        steps_calls.load(Ordering::SeqCst),
        calls_after_catchup,
        "GetCascadeTrajectorySteps must not spin once watermark reaches steps.len()"
    );
    assert!(
        calls_after_catchup <= 4,
        "GetCascadeTrajectorySteps call count must stay bounded, got {calls_after_catchup}"
    );

    // All proxy rows must now be reconciled with their cascade_step_index.
    let rows = sink.read_all_events().expect("read_all_events");
    assert_eq!(rows.len(), 3);
    for (resp_id, expected_step) in [
        ("agyc-ollama-step1", 1),
        ("agyc-ollama-step3", 3),
        ("agyc-ollama-step5", 5),
    ] {
        let row = rows
            .iter()
            .find(|r| r.response_id.as_deref() == Some(resp_id))
            .unwrap_or_else(|| panic!("missing row {resp_id}"));
        assert_eq!(row.telemetry_source, TelemetrySource::Reconciled);
        assert_eq!(row.cascade_step_index, Some(expected_step));
    }

    let session_usage = query_session_usage(&usage_dir, cid).expect("query_session_usage");
    assert_eq!(session_usage.totals.requests, 3);
    assert_eq!(session_usage.totals.input, 231_665);
    assert_eq!(session_usage.totals.cached, 186_924);
    assert_eq!(session_usage.totals.output, 643);

    // Monitor live gauges (`session_stats`) must hydrate all 3 PLANNER_RESPONSE calls.
    let snap = handle
        .session_stats(Some(cid))
        .await
        .expect("session_stats");
    assert_eq!(snap.recent_calls.len(), 3);
    assert_eq!(snap.max_context_tokens, Some(835_584));
    let latest = snap.recent_calls.last().expect("latest call");
    assert_eq!(latest.provider, "ollama");
    assert_eq!(latest.model, "glm-5.3");
    assert_eq!(latest.input_tokens, 115_000);
    assert_eq!(latest.cached_tokens, 114_924);
    assert_eq!(latest.output_tokens, 207);
    assert!(!latest.cold_start);
    assert!(!latest.cache_break);

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hydrate_cascade_for_monitor_large_cascade_tail_advances_past_invalid_and_running_generic_steps()
 {
    let cid = "large-cascade-tail-520";
    let total_steps = 520usize;
    let tail_start = 456usize; // 520 - 64

    let mut steps = vec![
        make_bare_step_json("CORTEX_STEP_TYPE_GENERIC", "CORTEX_STEP_STATUS_DONE");
        total_steps
    ];
    steps[456] = make_bare_step_json("CORTEX_STEP_TYPE_GENERIC", "CORTEX_STEP_STATUS_RUNNING");
    steps[457] = make_bare_step_json("CORTEX_STEP_TYPE_GENERIC", "CORTEX_STEP_STATUS_INVALID");
    steps[458] = make_ollama_step_json(
        "CORTEX_STEP_STATUS_DONE",
        "2026-12-14T00:05:00Z",
        "2026-12-14T00:05:01Z",
        40_000,
        0,
        150,
        "agyc-ollama-tail-1",
    );
    steps[459] = make_bare_step_json("CORTEX_STEP_TYPE_GENERIC", "CORTEX_STEP_STATUS_RUNNING");
    steps[460] = make_ollama_step_json(
        "CORTEX_STEP_STATUS_DONE",
        "2026-12-14T00:05:10Z",
        "2026-12-14T00:05:11Z",
        1_000,
        40_000,
        220,
        "agyc-ollama-tail-2",
    );

    let steps = Arc::new(steps);
    let requested_offsets = Arc::new(StdMutex::new(Vec::<u32>::new()));
    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let boot_payload = serde_json::json!({
        "updates": {
            cid: {
                "trajectoryId": "traj-large-520",
                "stepCount": total_steps,
                "status": "CASCADE_RUN_STATUS_IDLE"
            }
        }
    });
    delta_tx
        .send(encode_connect_frame(
            0x00,
            boot_payload.to_string().as_bytes(),
        ))
        .expect("send boot frame");

    let steps_c = Arc::clone(&steps);
    let offsets_c = Arc::clone(&requested_offsets);
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "GLM-5.3 (Ollama)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M701" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelUrl": "gemini-api://glm-5.3",
                        "modelId": "companion/glm-5.3"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let steps = Arc::clone(&steps_c);
                let offsets = Arc::clone(&offsets_c);
                async move {
                    let off = req["stepOffset"].as_u64().unwrap_or(0) as usize;
                    offsets.lock().unwrap().push(off as u32);
                    let slice = if off < steps.len() {
                        &steps[off..]
                    } else {
                        &[]
                    };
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
        sink,
        LsCollectorConfig {
            snapshot_settle_idle: Duration::from_millis(20),
            snapshot_settle_max: Duration::from_millis(80),
            cascade_debounce: Duration::from_millis(15),
            ..Default::default()
        },
        rx,
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if handle.inner.state.lock().await.boot_settled {
            break;
        }
        assert!(Instant::now() < deadline, "collector failed to settle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let snap = handle
        .session_stats(Some(cid))
        .await
        .expect("session_stats");
    assert_eq!(*requested_offsets.lock().unwrap(), vec![tail_start as u32]);
    assert_eq!(snap.recent_calls.len(), 2);
    assert_eq!(snap.usage.requests, 2);
    let latest = snap.recent_calls.last().expect("latest tail call");
    assert_eq!(latest.input_tokens, 41_000);
    assert_eq!(latest.cached_tokens, 40_000);
    assert_eq!(latest.output_tokens, 220);

    let guard = handle.inner.state.lock().await;
    let fold = guard.monitor_cache.get(cid).expect("monitor fold");
    assert_eq!(fold.step_offset, total_steps as u32);

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[test]
fn apply_boot_snapshot_frame_enqueues_persisted_catchup_and_revert_without_cold_backfill() {
    let boot = Utc::now();
    let boot_str = boot.to_rfc3339_opts(SecondsFormat::Secs, true);

    let mut state = CollectorState::new(
        boot,
        vec![
            LsSyncWatermark {
                cascade_id: "conv-behind".to_string(),
                trajectory_id: "traj-behind".to_string(),
                step_offset: 2,
                last_modified_utc: boot_str.clone(),
                updated_at_utc: boot_str.clone(),
            },
            LsSyncWatermark {
                cascade_id: "conv-rev-traj".to_string(),
                trajectory_id: "traj-old".to_string(),
                step_offset: 10,
                last_modified_utc: boot_str.clone(),
                updated_at_utc: boot_str.clone(),
            },
            LsSyncWatermark {
                cascade_id: "conv-rev-steps".to_string(),
                trajectory_id: "traj-same".to_string(),
                step_offset: 12,
                last_modified_utc: boot_str.clone(),
                updated_at_utc: boot_str.clone(),
            },
            LsSyncWatermark {
                cascade_id: "conv-uptodate".to_string(),
                trajectory_id: "traj-ok".to_string(),
                step_offset: 8,
                last_modified_utc: boot_str.clone(),
                updated_at_utc: boot_str,
            },
        ],
        Vec::new(),
        None,
    );
    state.monitor_cache.insert(
        "conv-rev-traj".to_string(),
        CascadeFoldState::new("traj-old".to_string(), 10),
    );
    state.monitor_cache.insert(
        "conv-rev-steps".to_string(),
        CascadeFoldState::new("traj-same".to_string(), 12),
    );

    let mut updates = HashMap::new();
    updates.insert(
        "conv-behind".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-behind".to_string()),
            step_count: 6,
            ..Default::default()
        },
    );
    updates.insert(
        "conv-rev-traj".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-new".to_string()),
            step_count: 4,
            ..Default::default()
        },
    );
    updates.insert(
        "conv-rev-steps".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-same".to_string()),
            step_count: 5,
            ..Default::default()
        },
    );
    updates.insert(
        "conv-uptodate".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-ok".to_string()),
            step_count: 8,
            ..Default::default()
        },
    );
    updates.insert(
        "conv-historical".to_string(),
        LsTrajectorySummary {
            trajectory_id: Some("traj-hist".to_string()),
            step_count: 40,
            ..Default::default()
        },
    );

    state.apply_boot_snapshot_frame(LsSummaryDelta {
        updates,
        deletes: Vec::new(),
    });

    // (a) Persisted watermark behind step_count -> enqueued at wm.step_offset.
    let behind = state
        .dirty_cascades
        .get("conv-behind")
        .expect("conv-behind must be enqueued for N -> N+1 catch-up");
    assert_eq!(behind.start_offset, 2);
    assert!(!behind.reset_fold);
    assert!(!behind.from_fallback_poll);

    // (b1) Reverted via changed trajectory_id -> cache cleared, watermark reset to 0, enqueued with reset_fold.
    assert!(!state.monitor_cache.contains_key("conv-rev-traj"));
    let wm_rev_traj = state
        .persisted_watermarks
        .get("conv-rev-traj")
        .expect("wm present");
    assert_eq!(wm_rev_traj.step_offset, 0);
    assert_eq!(wm_rev_traj.trajectory_id, "traj-new");
    let dirty_rev_traj = state
        .dirty_cascades
        .get("conv-rev-traj")
        .expect("conv-rev-traj must be enqueued");
    assert_eq!(dirty_rev_traj.start_offset, 0);
    assert!(dirty_rev_traj.reset_fold);

    // (b2) Reverted via step_count < wm.step_offset -> cache cleared, watermark reset to 0, enqueued with reset_fold.
    assert!(!state.monitor_cache.contains_key("conv-rev-steps"));
    let wm_rev_steps = state
        .persisted_watermarks
        .get("conv-rev-steps")
        .expect("wm present");
    assert_eq!(wm_rev_steps.step_offset, 0);
    let dirty_rev_steps = state
        .dirty_cascades
        .get("conv-rev-steps")
        .expect("conv-rev-steps must be enqueued");
    assert_eq!(dirty_rev_steps.start_offset, 0);
    assert!(dirty_rev_steps.reset_fold);

    // (c) Persisted watermark up to date -> no enqueue.
    assert!(!state.dirty_cascades.contains_key("conv-uptodate"));

    // (d) Non-watermarked historical cascade -> boot_baselines seeded with zero dirty enqueue.
    assert!(state.boot_baselines.contains_key("conv-historical"));
    assert!(!state.dirty_cascades.contains_key("conv-historical"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_progress_non_terminal_poll_is_bounded_skips_sqlite_churn_and_resumes_on_delta() {
    let cid_idle = "conv-stuck-idle";
    let cid_running = "conv-stuck-running";
    let sentinel_updated_at =
        (Utc::now() - chrono::Duration::days(1)).to_rfc3339_opts(SecondsFormat::Secs, true);

    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    for (cid, traj_id) in [(cid_idle, "traj-idle"), (cid_running, "traj-run")] {
        sink.upsert_watermark(&LsSyncWatermark {
            cascade_id: cid.to_string(),
            trajectory_id: traj_id.to_string(),
            step_offset: 1,
            last_modified_utc: "2026-12-14T00:00:00Z".to_string(),
            updated_at_utc: sentinel_updated_at.clone(),
        })
        .expect("seed watermark");
    }

    let make_steps = |prefix: &str, generating: bool| {
        let step0 = make_ollama_step_json(
            "CORTEX_STEP_STATUS_DONE",
            "2026-12-14T00:00:00Z",
            "2026-12-14T00:00:01Z",
            1_000,
            0,
            50,
            &format!("agyc-ollama-{prefix}-init"),
        );
        let step1 = if generating {
            serde_json::json!({
                "type": STEP_TYPE_PLANNER_RESPONSE,
                "status": "CORTEX_STEP_STATUS_GENERATING",
                "metadata": {
                    "createdAt": "2026-12-14T00:00:02Z",
                    "generatorModel": "MODEL_PLACEHOLDER_M701"
                }
            })
        } else {
            make_ollama_step_json(
                "CORTEX_STEP_STATUS_DONE",
                "2026-12-14T00:00:02Z",
                "2026-12-14T00:00:03Z",
                200,
                1_000,
                90,
                &format!("agyc-ollama-{prefix}-completed"),
            )
        };
        vec![step0, step1]
    };

    struct MockState {
        idle_steps: Vec<serde_json::Value>,
        running_steps: Vec<serde_json::Value>,
        idle_calls: usize,
        running_calls: usize,
    }

    let mock = Arc::new(StdMutex::new(MockState {
        idle_steps: make_steps("idle", true),
        running_steps: make_steps("run", true),
        idle_calls: 0,
        running_calls: 0,
    }));

    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let mock_steps = Arc::clone(&mock);
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "GLM-5.3 (Ollama)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M701" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelUrl": "gemini-api://glm-5.3",
                        "modelId": "companion/glm-5.3"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&mock_steps);
                async move {
                    let cid = req["cascadeId"].as_str().unwrap_or("");
                    let off = req["stepOffset"].as_u64().unwrap_or(0) as usize;
                    let mut guard = st.lock().unwrap();
                    let src = if cid == cid_idle {
                        guard.idle_calls += 1;
                        &guard.idle_steps
                    } else {
                        guard.running_calls += 1;
                        &guard.running_steps
                    };
                    let slice = if off < src.len() { &src[off..] } else { &[] };
                    axum::Json(serde_json::json!({ "steps": slice }))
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
            snapshot_settle_idle: Duration::from_millis(15),
            snapshot_settle_max: Duration::from_millis(50),
            cascade_debounce: Duration::from_millis(10),
            ..Default::default()
        },
        rx,
    );

    // Let boot settle with empty stream, then deliver a live delta for both stuck cascades.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if handle.inner.state.lock().await.boot_settled {
            break;
        }
        assert!(Instant::now() < deadline, "collector failed to settle");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let stuck_delta = serde_json::json!({
        "updates": {
            cid_idle: {
                "trajectoryId": "traj-idle",
                "stepCount": 2,
                "status": "CASCADE_RUN_STATUS_IDLE",
                "lastModifiedTime": "2026-12-14T00:00:02Z"
            },
            cid_running: {
                "trajectoryId": "traj-run",
                "stepCount": 2,
                "status": "CASCADE_RUN_STATUS_RUNNING",
                "lastModifiedTime": "2026-12-14T00:00:02Z"
            }
        }
    });
    delta_tx
        .send(encode_connect_frame(
            0x00,
            stuck_delta.to_string().as_bytes(),
        ))
        .expect("send stuck delta");

    // Wait for both cascades to execute their bounded zero-progress retries and go quiet.
    let poll_deadline = Instant::now() + Duration::from_millis(900);
    let mut prev_counts = (0usize, 0usize);
    let mut stable_ticks = 0u8;
    loop {
        tokio::time::sleep(Duration::from_millis(35)).await;
        let cur_counts = {
            let g = mock.lock().unwrap();
            (g.idle_calls, g.running_calls)
        };
        if cur_counts.0 >= 1 && cur_counts.1 >= 2 && cur_counts == prev_counts {
            stable_ticks += 1;
            if stable_ticks >= 3 {
                break;
            }
        } else {
            stable_ticks = 0;
        }
        prev_counts = cur_counts;
        assert!(
            Instant::now() < poll_deadline,
            "zero-progress GetCascadeTrajectorySteps kept spinning without stopping: idle={}, running={}",
            cur_counts.0,
            cur_counts.1
        );
    }

    let (idle_calls_before, running_calls_before) = {
        let g = mock.lock().unwrap();
        (g.idle_calls, g.running_calls)
    };
    assert!(
        idle_calls_before <= 3,
        "IDLE zero-progress cascade must cap at <= 3 calls, got {idle_calls_before}"
    );
    assert!(
        running_calls_before <= 12,
        "RUNNING zero-progress cascade must cap at <= 12 calls, got {running_calls_before}"
    );

    // Zero-progress polls must skip redundant SQLite watermark writes (`updated_at_utc` unchanged).
    let wms_before = sink.load_all_watermarks().expect("load watermarks");
    for cid in [cid_idle, cid_running] {
        let wm = wms_before
            .iter()
            .find(|w| w.cascade_id == cid)
            .expect("watermark exists");
        assert_eq!(wm.step_offset, 1);
        assert_eq!(
            wm.updated_at_utc, sentinel_updated_at,
            "zero-progress poll for {cid} must skip SQLite watermark write"
        );
    }

    // Now complete step 1 and send a live summary delta: collector must resume and advance cleanly.
    {
        let mut g = mock.lock().unwrap();
        g.idle_steps = make_steps("idle", false);
        g.running_steps = make_steps("run", false);
    }
    let resume_delta = serde_json::json!({
        "updates": {
            cid_idle: {
                "trajectoryId": "traj-idle",
                "stepCount": 2,
                "status": "CASCADE_RUN_STATUS_IDLE",
                "lastModifiedTime": "2026-12-14T00:00:03Z"
            },
            cid_running: {
                "trajectoryId": "traj-run",
                "stepCount": 2,
                "status": "CASCADE_RUN_STATUS_IDLE",
                "lastModifiedTime": "2026-12-14T00:00:03Z"
            }
        }
    });
    delta_tx
        .send(encode_connect_frame(
            0x00,
            resume_delta.to_string().as_bytes(),
        ))
        .expect("send resume delta");

    let resume_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        let wms = sink.load_all_watermarks().expect("load watermarks");
        let idle_done = wms
            .iter()
            .any(|w| w.cascade_id == cid_idle && w.step_offset == 2);
        let run_done = wms
            .iter()
            .any(|w| w.cascade_id == cid_running && w.step_offset == 2);
        if idle_done && run_done {
            break;
        }
        assert!(
            Instant::now() < resume_deadline,
            "cascades did not resume and advance step_offset to 2: {wms:?}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let events = sink.read_all_events().expect("read_all_events");
    assert_eq!(events.len(), 2);

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[test]
fn paginated_slice_boundary_running_generic_and_mixed_error_invalid_cache_break_sequence() {
    let catalog = make_catalog();
    let mk_usage = |uncached: u64, cached: u64, out: u64, resp_id: &str| {
        Some(LsModelUsage {
            input_tokens: uncached,
            cache_read_tokens: cached,
            output_tokens: out,
            response_output_tokens: out,
            api_provider: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
            response_id: Some(resp_id.to_string()),
            ..Default::default()
        })
    };

    // Slice 1 (offset = 4): PLANNER_RESPONSE | DONE followed by GENERIC | RUNNING at slice boundary.
    let slice1 = vec![
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(1_000, 0, 80, "resp-page-1"),
            Vec::new(),
            "2026-12-14T00:10:00Z",
            None,
            Some("2026-12-14T00:10:01Z"),
            None,
        ),
        LsTrajectoryStep {
            step_type: Some("CORTEX_STEP_TYPE_GENERIC".to_string()),
            status: Some("CORTEX_STEP_STATUS_RUNNING".to_string()),
            metadata: None,
        },
    ];

    let batch1 = process_steps_slice(
        "conv-paginated-1",
        None,
        4,
        &slice1,
        &catalog,
        None,
        Utc::now(),
    );
    assert_eq!(batch1.new_step_offset, 6);
    assert!(!batch1.hit_non_terminal);
    assert_eq!(batch1.entries.len(), 1);

    // Slice 2 (offset = 6): GENERIC | INVALID, PLANNER_RESPONSE | ERROR (without tokens),
    // PLANNER_RESPONSE | ERROR (with tokens, cached=0), CHECKPOINT | INVALID, PLANNER_RESPONSE | DONE (cached=0).
    let slice2 = vec![
        LsTrajectoryStep {
            step_type: Some("CORTEX_STEP_TYPE_GENERIC".to_string()),
            status: Some("CORTEX_STEP_STATUS_INVALID".to_string()),
            metadata: None,
        },
        LsTrajectoryStep {
            step_type: Some(STEP_TYPE_PLANNER_RESPONSE.to_string()),
            status: Some("CORTEX_STEP_STATUS_ERROR".to_string()),
            metadata: None,
        },
        make_planner_step(
            "CORTEX_STEP_STATUS_ERROR",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(500, 0, 10, "resp-page-err"),
            Vec::new(),
            "2026-12-14T00:10:02Z",
            None,
            Some("2026-12-14T00:10:03Z"),
            None,
        ),
        LsTrajectoryStep {
            step_type: Some(STEP_TYPE_CHECKPOINT.to_string()),
            status: Some("CORTEX_STEP_STATUS_INVALID".to_string()),
            metadata: None,
        },
        make_planner_step(
            "CORTEX_STEP_STATUS_DONE",
            "MODEL_PLACEHOLDER_M335",
            mk_usage(1_200, 0, 90, "resp-page-2"),
            Vec::new(),
            "2026-12-14T00:10:04Z",
            None,
            Some("2026-12-14T00:10:05Z"),
            None,
        ),
    ];

    let batch2 = process_steps_slice(
        "conv-paginated-1",
        None,
        batch1.new_step_offset,
        &slice2,
        &catalog,
        None,
        Utc::now(),
    );
    assert_eq!(batch2.new_step_offset, 11);
    assert!(!batch2.hit_non_terminal);
    assert_eq!(batch2.entries.len(), 2);

    let mut fold = CascadeFoldState::new("traj-paginated".to_string(), 4);
    fold.apply_batch(&batch1);
    fold.apply_batch(&batch2);
    assert_eq!(fold.step_offset, 11);
    assert_eq!(fold.recent_calls.len(), 3);
    assert!(fold.recent_calls[0].cold_start && !fold.recent_calls[0].cache_break);
    assert!(!fold.recent_calls[1].cold_start && fold.recent_calls[1].cache_break);
    assert!(!fold.recent_calls[2].cold_start && fold.recent_calls[2].cache_break);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_catchup_respects_semaphore_permits_and_does_not_starve_concurrent_monitor_hydration()
{
    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));

    let bg_cids: Vec<String> = (0..6).map(|i| format!("conv-boot-bg-{i}")).collect();
    let focused_cid = "conv-monitor-focus";

    let mut updates = serde_json::Map::new();
    for cid in &bg_cids {
        sink.upsert_watermark(&LsSyncWatermark {
            cascade_id: cid.clone(),
            trajectory_id: format!("traj-{cid}"),
            step_offset: 0,
            last_modified_utc: "2026-12-14T00:00:00Z".to_string(),
            updated_at_utc: "2026-12-14T00:00:00Z".to_string(),
        })
        .expect("seed bg watermark");
        updates.insert(
            cid.clone(),
            serde_json::json!({
                "trajectoryId": format!("traj-{cid}"),
                "stepCount": 2,
                "status": "CASCADE_RUN_STATUS_IDLE"
            }),
        );
    }
    updates.insert(
        focused_cid.to_string(),
        serde_json::json!({
            "trajectoryId": "traj-focused",
            "stepCount": 2,
            "status": "CASCADE_RUN_STATUS_IDLE"
        }),
    );

    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));
    delta_tx
        .send(encode_connect_frame(
            0x00,
            serde_json::json!({ "updates": updates })
                .to_string()
                .as_bytes(),
        ))
        .expect("send boot frame");

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let in_flight_c = Arc::clone(&in_flight);
    let max_in_flight_c = Arc::clone(&max_in_flight);

    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "GLM-5.3 (Ollama)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M701" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelUrl": "gemini-api://glm-5.3",
                        "modelId": "companion/glm-5.3"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let in_flight = Arc::clone(&in_flight_c);
                let max_in_flight = Arc::clone(&max_in_flight_c);
                async move {
                    let cid = req["cascadeId"].as_str().unwrap_or("").to_string();
                    let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    max_in_flight.fetch_max(cur, Ordering::SeqCst);
                    if cid != focused_cid {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    axum::Json(serde_json::json!({
                        "steps": [
                            make_bare_step_json("CORTEX_STEP_TYPE_GENERIC", "CORTEX_STEP_STATUS_RUNNING"),
                            make_ollama_step_json(
                                "CORTEX_STEP_STATUS_DONE",
                                "2026-12-14T00:00:00Z",
                                "2026-12-14T00:00:01Z",
                                2_000,
                                500,
                                75,
                                &format!("agyc-ollama-{cid}")
                            )
                        ]
                    }))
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
            snapshot_settle_idle: Duration::from_millis(15),
            snapshot_settle_max: Duration::from_millis(50),
            cascade_debounce: Duration::from_millis(5),
            max_in_flight_steps: 2,
            ..Default::default()
        },
        rx,
    );

    // Wait for boot_settled, then immediately contend with Monitor hydration while bg catch-up runs.
    let settle_deadline = Instant::now() + Duration::from_millis(400);
    loop {
        if handle.inner.state.lock().await.boot_settled {
            break;
        }
        assert!(Instant::now() < settle_deadline, "boot failed to settle");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let snap = tokio::time::timeout(
        Duration::from_millis(400),
        handle.session_stats(Some(focused_cid)),
    )
    .await
    .expect("Monitor hydration timed out under boot catch-up contention")
    .expect("session_stats");
    assert_eq!(snap.recent_calls.len(), 1);
    assert_eq!(snap.recent_calls[0].input_tokens, 2_500);

    // All 6 pinned background cascades must finish draining to step_offset = 2.
    let drain_deadline = Instant::now() + Duration::from_millis(700);
    loop {
        let wms = sink.load_all_watermarks().expect("load watermarks");
        let done_count = bg_cids
            .iter()
            .filter(|cid| {
                wms.iter()
                    .any(|w| &w.cascade_id == *cid && w.step_offset == 2)
            })
            .count();
        if done_count == bg_cids.len() {
            break;
        }
        assert!(
            Instant::now() < drain_deadline,
            "background catch-up stalled ({done_count}/{}): {wms:?}",
            bg_cids.len()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert!(
        max_in_flight.load(Ordering::SeqCst) <= 2,
        "step_semaphore concurrency must remain bounded at <= 2, got {}",
        max_in_flight.load(Ordering::SeqCst)
    );

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_progress_retry_cap_resets_on_status_transition_and_stays_bounded_on_timestamp_only_delta()
 {
    let cid = "conv-status-transition";
    let tmp = TempDir::new().expect("tmp");
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    sink.upsert_watermark(&LsSyncWatermark {
        cascade_id: cid.to_string(),
        trajectory_id: "traj-trans".to_string(),
        step_offset: 1,
        last_modified_utc: "2026-12-14T00:00:00Z".to_string(),
        updated_at_utc: "2026-12-14T00:00:00Z".to_string(),
    })
    .expect("seed watermark");

    let step0 = make_ollama_step_json(
        "CORTEX_STEP_STATUS_DONE",
        "2026-12-14T00:00:00Z",
        "2026-12-14T00:00:01Z",
        1_000,
        0,
        50,
        "agyc-ollama-trans-0",
    );
    let step1_generating = serde_json::json!({
        "type": STEP_TYPE_PLANNER_RESPONSE,
        "status": "CORTEX_STEP_STATUS_GENERATING",
        "metadata": {
            "createdAt": "2026-12-14T00:00:02Z",
            "generatorModel": "MODEL_PLACEHOLDER_M701"
        }
    });
    let step1_done = make_ollama_step_json(
        "CORTEX_STEP_STATUS_DONE",
        "2026-12-14T00:00:02Z",
        "2026-12-14T00:00:03Z",
        200,
        1_000,
        90,
        "agyc-ollama-trans-1",
    );
    let step2_done = make_ollama_step_json(
        "CORTEX_STEP_STATUS_DONE",
        "2026-12-14T00:00:04Z",
        "2026-12-14T00:00:05Z",
        300,
        1_200,
        100,
        "agyc-ollama-trans-2",
    );

    let mock_steps = Arc::new(StdMutex::new(vec![step0.clone(), step1_generating]));
    let calls = Arc::new(AtomicUsize::new(0));
    let (delta_tx, delta_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let delta_rx_slot = Arc::new(tokio::sync::Mutex::new(Some(delta_rx)));

    let steps_c = Arc::clone(&mock_steps);
    let calls_c = Arc::clone(&calls);
    let router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "GLM-5.3 (Ollama)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M701" },
                        "provider": "MODEL_PROVIDER_GOOGLE",
                        "modelUrl": "gemini-api://glm-5.3",
                        "modelId": "companion/glm-5.3"
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectorySteps",
            post(move |axum::Json(req): axum::Json<serde_json::Value>| {
                let st = Arc::clone(&steps_c);
                let calls = Arc::clone(&calls_c);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let off = req["stepOffset"].as_u64().unwrap_or(0) as usize;
                    let guard = st.lock().unwrap();
                    let slice = if off < guard.len() {
                        guard[off..].to_vec()
                    } else {
                        Vec::new()
                    };
                    axum::Json(serde_json::json!({ "steps": slice }))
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
            snapshot_settle_idle: Duration::from_millis(15),
            snapshot_settle_max: Duration::from_millis(45),
            cascade_debounce: Duration::from_millis(8),
            ..Default::default()
        },
        rx,
    );

    let settle_deadline = Instant::now() + Duration::from_millis(400);
    while !handle.inner.state.lock().await.boot_settled {
        assert!(
            Instant::now() < settle_deadline,
            "collector failed to settle"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let wait_quiet = |min_calls: usize| {
        let calls = Arc::clone(&calls);
        async move {
            let deadline = Instant::now() + Duration::from_millis(700);
            let mut prev = calls.load(Ordering::SeqCst);
            let mut stable = 0u8;
            loop {
                tokio::time::sleep(Duration::from_millis(25)).await;
                let cur = calls.load(Ordering::SeqCst);
                if cur >= min_calls && cur == prev {
                    stable += 1;
                    if stable >= 3 {
                        return cur;
                    }
                } else {
                    stable = 0;
                }
                prev = cur;
                assert!(Instant::now() < deadline, "calls failed to go quiet: {cur}");
            }
        }
    };

    // 1. RUNNING with stuck step -> caps at 1 + MAX_ZERO_PROGRESS_REENQUEUES (9 calls).
    delta_tx
        .send(encode_connect_frame(
            0x00,
            serde_json::json!({
                "updates": {
                    cid: {
                        "trajectoryId": "traj-trans",
                        "stepCount": 2,
                        "status": "CASCADE_RUN_STATUS_RUNNING",
                        "lastModifiedTime": "2026-12-14T00:00:02Z"
                    }
                }
            })
            .to_string()
            .as_bytes(),
        ))
        .expect("send running delta");
    let after_running = wait_quiet(2).await;
    assert!(
        (2..=12).contains(&after_running),
        "expected bounded RUNNING retries, got {after_running}"
    );

    // 2. Transition RUNNING -> IDLE (same stepCount, same lastModifiedTime) while still GENERATING:
    // resets zero_progress_reenqueues and caps at MAX_IDLE_ZERO_PROGRESS_REENQUEUES (<= 2 calls).
    delta_tx
        .send(encode_connect_frame(
            0x00,
            serde_json::json!({
                "updates": {
                    cid: {
                        "trajectoryId": "traj-trans",
                        "stepCount": 2,
                        "status": "CASCADE_RUN_STATUS_IDLE",
                        "lastModifiedTime": "2026-12-14T00:00:02Z"
                    }
                }
            })
            .to_string()
            .as_bytes(),
        ))
        .expect("send idle transition delta");
    let after_idle = wait_quiet(after_running + 1).await;
    let idle_delta_calls = after_idle - after_running;
    assert!(
        (1..=2).contains(&idle_delta_calls),
        "RUNNING -> IDLE transition must reset cap to IDLE limit (1..=2 calls), got {idle_delta_calls}"
    );

    // 3. Only lastModifiedTime changes (same IDLE status and stepCount=2) while still GENERATING:
    // issues exactly 1 probe without resetting retry cap.
    delta_tx
        .send(encode_connect_frame(
            0x00,
            serde_json::json!({
                "updates": {
                    cid: {
                        "trajectoryId": "traj-trans",
                        "stepCount": 2,
                        "status": "CASCADE_RUN_STATUS_IDLE",
                        "lastModifiedTime": "2026-12-14T00:00:03Z"
                    }
                }
            })
            .to_string()
            .as_bytes(),
        ))
        .expect("send timestamp-only delta");
    let after_ts = wait_quiet(after_idle + 1).await;
    assert_eq!(
        after_ts - after_idle,
        1,
        "timestamp-only delta with exhausted IDLE cap must probe once without spinning"
    );

    // 4. Complete step 1 and increment stepCount=3 -> advances watermark to 3 and persists both events.
    *mock_steps.lock().unwrap() = vec![step0, step1_done, step2_done];
    delta_tx
        .send(encode_connect_frame(
            0x00,
            serde_json::json!({
                "updates": {
                    cid: {
                        "trajectoryId": "traj-trans",
                        "stepCount": 3,
                        "status": "CASCADE_RUN_STATUS_IDLE",
                        "lastModifiedTime": "2026-12-14T00:00:05Z"
                    }
                }
            })
            .to_string()
            .as_bytes(),
        ))
        .expect("send completion delta");

    let resume_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        let wms = sink.load_all_watermarks().expect("load watermarks");
        if wms
            .iter()
            .any(|w| w.cascade_id == cid && w.step_offset == 3)
        {
            break;
        }
        assert!(
            Instant::now() < resume_deadline,
            "status transition cascade did not advance to step_offset 3: {wms:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let events = sink.read_all_events().expect("read_all_events");
    assert_eq!(events.len(), 2);

    drop(delta_tx);
    let _ = tx.send(true);
    srv.abort();
}
