use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::routing::{get, post};
use bytes::Bytes;
use companion_core::{
    AuthStore, CloudCodeUpstream, CodexAuthMode, CodexCredentials, CodexRateLimitWindow,
    CodexRateLimitsSnapshot, CodexSignInBinding, Config, GeminiCredentials, LocalOllamaModelInfo,
    MemoryAuthStore, NoopUsageSink, OllamaBalanceSnapshot, OllamaCredentials,
    OllamaIncludedUsdBalance, OllamaQuotaRecord, OpenCodeGoCredentials, OpenRouterCredentials,
    OpenRouterKeyStatusRecord, OpenRouterModelPriceRecord, SecretString,
};
use companion_providers::{
    BoxFuture, CodexAuth, ForwardRequest, ForwardResponse, LocalOllamaCatalogCache,
    ProviderAdapter, ProviderError,
};
use futures_util::stream;
use http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tower::ServiceExt;

use crate::activity::TelemetryProvider;
use crate::routes::build_router;
use crate::{ProxyState, ProxyStateOptions};

use super::*;

const TEST_RO_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct StubCodexAuth;

impl CodexAuth for StubCodexAuth {
    fn valid_credentials(
        &self,
        _force_refresh: bool,
    ) -> BoxFuture<'_, Result<CodexCredentials, ProviderError>> {
        Box::pin(async {
            Err(ProviderError::NotAuthenticated(
                "stub codex auth".to_string(),
            ))
        })
    }
}

fn post_bridge(token: Option<&str>, content_type: Option<&str>, body: Body) -> Request<Body> {
    let mut builder = Request::builder().method("POST").uri("/_bridge/v1/mcp");
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    builder.body(body).unwrap()
}

async fn call_tool_json(app: &Router, token: &str, name: &str, arguments: Value) -> Value {
    call_tool_json_with_headers(app, token, name, arguments, None, None).await
}

async fn call_tool_json_with_headers(
    app: &Router,
    token: &str,
    name: &str,
    arguments: Value,
    hook_active: Option<&str>,
    ls_addr: Option<&str>,
) -> Value {
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments
        }
    });
    let mut builder = Request::builder()
        .method("POST")
        .uri("/_bridge/v1/mcp")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(h) = hook_active {
        builder = builder.header(HEADER_CLIENT_HOOK_ACTIVE, h);
    }
    if let Some(ls) = ls_addr {
        builder = builder.header(HEADER_CLIENT_LS_ADDRESS, ls);
    }
    let req = builder.body(Body::from(rpc.to_string())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(HEADER_TOOLS_HASH)
            .and_then(|v| v.to_str().ok()),
        Some(mcp_tools_hash())
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let envelope: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(envelope["result"]["isError"], false, "rpc={envelope}");
    let text = envelope["result"]["content"][0]["text"]
        .as_str()
        .expect("tool text content");
    assert!(
        text.len() <= MAX_MCP_TOOL_PAYLOAD_BYTES,
        "payload exceeded 16 KiB: {} bytes",
        text.len()
    );
    serde_json::from_str(text).expect("compact tool json")
}

#[tokio::test]
async fn bridge_auth_headers_method_size_and_jsonrpc_methods() {
    // 1. Unconfigured mcp_bridge_token -> deterministic 401.
    let state_unconfigured = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            ..Default::default()
        },
    )
    .unwrap();
    let app_unconfigured = build_router(state_unconfigured);
    let resp = app_unconfigured
        .oneshot(post_bridge(
            Some(TEST_RO_TOKEN),
            Some("application/json"),
            Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Configured token -> test 405 GET, 401 missing/wrong, 415 non-JSON, 413 >64KiB.
    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            mcp_bridge_token: Some(TEST_RO_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    let get_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/_bridge/v1/mcp")
                .header(header::AUTHORIZATION, format!("Bearer {TEST_RO_TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::METHOD_NOT_ALLOWED);

    let wrong_tok_resp = app
        .clone()
        .oneshot(post_bridge(
            Some("wrong-token"),
            Some("application/json"),
            Body::from("{}"),
        ))
        .await
        .unwrap();
    assert_eq!(wrong_tok_resp.status(), StatusCode::UNAUTHORIZED);

    let missing_tok_resp = app
        .clone()
        .oneshot(post_bridge(
            None,
            Some("application/json"),
            Body::from("{}"),
        ))
        .await
        .unwrap();
    assert_eq!(missing_tok_resp.status(), StatusCode::UNAUTHORIZED);

    let non_json_resp = app
        .clone()
        .oneshot(post_bridge(
            Some(TEST_RO_TOKEN),
            Some("text/plain"),
            Body::from("{}"),
        ))
        .await
        .unwrap();
    assert_eq!(non_json_resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let oversized = vec![b' '; MAX_BRIDGE_BODY_BYTES + 1];
    let big_resp = app
        .clone()
        .oneshot(post_bridge(
            Some(TEST_RO_TOKEN),
            Some("application/json"),
            Body::from(oversized),
        ))
        .await
        .unwrap();
    assert_eq!(big_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 3. server/discover -> -32601 + X-Agyc-Tools-Hash.
    let discover_resp = app
        .clone()
        .oneshot(post_bridge(
            Some(TEST_RO_TOKEN),
            Some("application/json; charset=utf-8"),
            Body::from(r#"{"jsonrpc":"2.0","id":7,"method":"server/discover"}"#),
        ))
        .await
        .unwrap();
    assert_eq!(discover_resp.status(), StatusCode::OK);
    let hash_hdr = discover_resp
        .headers()
        .get(HEADER_TOOLS_HASH)
        .and_then(|v| v.to_str().ok())
        .expect("tools hash header");
    assert_eq!(hash_hdr.len(), 16);
    assert!(hash_hdr.bytes().all(|b| b.is_ascii_hexdigit()));
    let discover_body: Value = serde_json::from_slice(
        &discover_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(discover_body["error"]["code"], -32601);

    // 4. initialize + tools/list + invalid params -> -32602.
    let init_resp = app
        .clone()
        .oneshot(post_bridge(
            Some(TEST_RO_TOKEN),
            Some("application/json"),
            Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            ),
        ))
        .await
        .unwrap();
    let init_json: Value =
        serde_json::from_slice(&init_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(init_json["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(
        init_json["result"]["capabilities"]["tools"]["listChanged"],
        true
    );

    let list_resp = app
        .clone()
        .oneshot(post_bridge(
            Some(TEST_RO_TOKEN),
            Some("application/json"),
            Body::from(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#),
        ))
        .await
        .unwrap();
    let list_json: Value =
        serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let tools = list_json["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["name"], "provider_status");
    assert_eq!(tools[1]["name"], "find_models");

    // deny_unknown_fields on provider_status & invalid query/tool -> -32602.
    for bad_call in [
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"unknown_tool"}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"provider_status","arguments":{"prompt":"leak"}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"find_models","arguments":{"limit":99}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"find_models","arguments":{"query":"bad\nctrl"}}}),
    ] {
        let resp = app
            .clone()
            .oneshot(post_bridge(
                Some(TEST_RO_TOKEN),
                Some("application/json"),
                Body::from(bad_call.to_string()),
            ))
            .await
            .unwrap();
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(
            body["error"]["code"], -32602,
            "expected -32602 for {bad_call}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_probes_do_not_starve_idle_shutdown_and_pre_ttfb_in_flight_tracks_bursts() {
    struct PreTtfbProvider {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        rx: Mutex<Option<mpsc::Receiver<Result<Bytes, ProviderError>>>>,
    }
    impl ProviderAdapter for PreTtfbProvider {
        fn name(&self) -> &'static str {
            "gemini"
        }
        fn forward_gemini(
            &self,
            _req: ForwardRequest,
        ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
            self.entered.notify_one();
            let release = Arc::clone(&self.release);
            let mut rx = self.rx.lock().unwrap().take().unwrap();
            Box::pin(async move {
                release.notified().await;
                let stream = stream::poll_fn(move |cx| rx.poll_recv(cx));
                Ok(ForwardResponse {
                    status: 429,
                    content_type: Some("application/json".to_string()),
                    retry_after: Some("25".to_string()),
                    stream: Box::pin(stream),
                    extra_usage: None,
                })
            })
        }
        fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
            Box::pin(async { Ok(()) })
        }
    }

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (tx, rx) = mpsc::channel(2);
    let provider = Arc::new(PreTtfbProvider {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        rx: Mutex::new(Some(rx)),
    });
    let state = ProxyState::new(provider, Arc::new(NoopUsageSink), true).unwrap();
    let app = build_router(state.clone());

    // Advance idle duration slightly then probe /_bridge/v1/mcp (unauth 401 and auth check).
    tokio::time::sleep(Duration::from_millis(20)).await;
    let idle_before = state.idle_duration();
    let _ = app
        .clone()
        .oneshot(post_bridge(
            None,
            Some("application/json"),
            Body::from("{}"),
        ))
        .await
        .unwrap();
    assert!(
        state.idle_duration() >= idle_before,
        "bridge probe must not reset idle_duration"
    );
    assert_eq!(state.in_flight_requests(), 0);

    // Pre-TTFB in-flight must increment BEFORE first byte arrives!
    let app_req = app.clone();
    let req_task = tokio::spawn(async move {
        app_req
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1beta/models/gemini-4-neon:generateContent")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    entered.notified().await;
    assert_eq!(
        state.provider_in_flight_count(TelemetryProvider::Gemini),
        1,
        "in_flight must be 1 pre-TTFB while upstream has not responded yet"
    );

    release.notify_one();
    let resp = req_task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        state.provider_in_flight_count(TelemetryProvider::Gemini),
        1,
        "in_flight must stay 1 until response stream drops"
    );
    tx.send(Ok(Bytes::from_static(b"{}"))).await.unwrap();
    drop(tx);
    let _ = resp.into_body().collect().await.unwrap();
    assert_eq!(state.provider_in_flight_count(TelemetryProvider::Gemini), 0);

    let err_snap = state
        .stats()
        .provider_error_snapshot(TelemetryProvider::Gemini);
    assert_eq!(err_snap.recent_429s, 1);
    assert!(err_snap.cooldown_until_utc.is_some());
    assert_eq!(err_snap.last_error_status, Some(429));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloudcode_metadata_rpc_does_not_inflate_in_flight_and_upstream_error_records_503() {
    let seen_paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_c = Arc::clone(&seen_paths);
    let entered_gen = Arc::new(Notify::new());
    let release_gen = Arc::new(Notify::new());
    let entered_c = Arc::clone(&entered_gen);
    let release_c = Arc::clone(&release_gen);

    let mock_cc = Router::new()
        .route(
            "/v1internal:loadCodeAssist",
            post({
                let seen = Arc::clone(&seen_c);
                move || {
                    let seen = Arc::clone(&seen);
                    async move {
                        seen.lock().unwrap().push("loadCodeAssist".to_string());
                        (StatusCode::OK, "{}")
                    }
                }
            }),
        )
        .route(
            "/v1internal:generateContent",
            post(move || {
                let seen = Arc::clone(&seen_c);
                let entered = Arc::clone(&entered_c);
                let release = Arc::clone(&release_c);
                async move {
                    seen.lock().unwrap().push("generateContent".to_string());
                    entered.notify_one();
                    release.notified().await;
                    (StatusCode::SERVICE_UNAVAILABLE, "{}")
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_cc).await;
    });
    tokio::task::yield_now().await;

    let mut cfg = Config::default();
    cfg.cloudcode.upstream = CloudCodeUpstream::Fixed(format!("http://{addr}"));
    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state.clone());

    // Metadata RPC keeps Antigravity in_flight at 0.
    let meta_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1internal:loadCodeAssist")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(meta_resp.status(), StatusCode::OK);
    assert_eq!(
        state.provider_in_flight_count(TelemetryProvider::Antigravity),
        0
    );

    // Generation RPC increments pre-TTFB and records 503.
    let app_c = app.clone();
    let task = tokio::spawn(async move {
        app_c
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1internal:generateContent")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    entered_gen.notified().await;
    assert_eq!(
        state.provider_in_flight_count(TelemetryProvider::Antigravity),
        1
    );
    release_gen.notify_one();
    let gen_resp = task.await.unwrap();
    assert_eq!(gen_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let _ = gen_resp.into_body().collect().await.unwrap();
    assert_eq!(
        state.provider_in_flight_count(TelemetryProvider::Antigravity),
        0
    );
    let err_snap = state
        .stats()
        .provider_error_snapshot(TelemetryProvider::Antigravity);
    assert_eq!(err_snap.last_error_status, Some(503));

    srv.abort();
}

#[tokio::test]
async fn day0_empty_state_emits_empty_providers_without_nagging() {
    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            mcp_bridge_token: Some(TEST_RO_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    let status = call_tool_json(&app, TEST_RO_TOKEN, "provider_status", json!({})).await;
    assert_eq!(status["providers"], json!({}));
    assert_eq!(status["variants"], json!([]));
    assert_eq!(status["dispatch"]["mode"], "cli_proxy");
    assert_eq!(status["dispatch"]["ls_hydrated"], false);
    assert_eq!(status["dispatch"]["issue"], "ls_not_connected_cli_mode");

    let found = call_tool_json(&app, TEST_RO_TOKEN, "find_models", json!({})).await;
    assert_eq!(found["total_matches"], 0);
    assert_eq!(found["returned"], 0);
    assert_eq!(found["variants"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardrails_and_c1_redaction_and_cuj7_unhydrated_matrix() {
    // Mock OpenRouter + OpenCode Go + Local Ollama HTTP servers on 127.0.0.1:0.
    let mock_upstream = Router::new()
        .route(
            "/or/models",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "data": [
                            {
                                "id": "anthropic/claude-opus-5.5",
                                "name": "Claude Opus 5.5",
                                "context_length": 1000000,
                                "top_provider": { "max_completion_tokens": 128000 },
                                "pricing": { "prompt": "0.000005", "completion": "0.000025" },
                                "supported_parameters": ["tools", "reasoning"],
                                "architecture": { "input_modalities": ["text", "image"], "output_modalities": ["text"] }
                            },
                            {
                                "id": "deepseek/deepseek-v4.1-flash-1214",
                                "name": "DeepSeek V4.1 Flash",
                                "context_length": 1048576,
                                "pricing": { "prompt": "0.0000005", "completion": "0.0000015" },
                                "supported_parameters": ["tools", "reasoning"],
                                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] }
                            }
                        ]
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/or/endpoints/zdr",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "data": [
                            { "status": 0, "model_id": "anthropic/claude-opus-5.5", "safety_retention": false },
                            { "status": 0, "model_id": "deepseek/deepseek-v4.1-flash-1214", "safety_retention": true }
                        ]
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/ocgo/v1/usage",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "usage": {
                            "rolling": { "status": "ok", "percent": 20 },
                            "weekly": { "status": "ok", "percent": 35 },
                            "monthly": { "status": "ok", "percent": 10 }
                        }
                    })
                    .to_string(),
                )
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_upstream).await;
    });
    tokio::task::yield_now().await;

    let auth_store = Arc::new(MemoryAuthStore::new());
    let binding = CodexSignInBinding::new_random();
    let now_ms = crate::bridge::status::current_epoch_ms();
    let now_s = now_ms / 1_000;
    auth_store
        .save_codex(&CodexCredentials {
            schema_version: 1,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new("codex-secret-token"),
            refresh_token: SecretString::new("codex-refresh-token"),
            id_token: None,
            account_id: "acct_secret_999".to_string(),
            expires_at_ms: now_ms + 3_600_000,
            plan_type: Some("pro".to_string()),
            email_hint: Some("alice@secret.example.com".to_string()),
            last_refresh_utc: "2026-01-01T00:00:00Z".to_string(),
            quota_binding: Some(binding),
        })
        .unwrap();
    auth_store
        .save_ollama(&OllamaCredentials::parse("ollama-secret-key-xyz").unwrap())
        .unwrap();
    auth_store
        .save_openrouter(&OpenRouterCredentials::parse("sk-or-secret-xyz123").unwrap())
        .unwrap();
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse("sk-ocgo-secret-xyz123").unwrap())
        .unwrap();
    auth_store
        .save_gemini(&GeminiCredentials::new(
            companion_core::ApiKey::parse_strict("AIzaFakeSecretKeyForBridgeTest").unwrap(),
        ))
        .unwrap();

    let mut cfg = Config::default();
    cfg.providers.openrouter.base_url = format!("http://{addr}/or");
    cfg.providers.openrouter.zdr_only = true;
    cfg.providers.openrouter.enabled_models = vec![
        "anthropic/claude-opus-5.5".to_string(),
        "deepseek-v4.1-flash".to_string(),
    ];
    cfg.providers.opencode_go.base_url = format!("http://{addr}/ocgo");
    cfg.providers.opencode_go.enabled_models = vec![
        "deepseek-v4.1-flash".to_string(),
        "beam-contributor".to_string(), // training opt-in
    ];
    cfg.providers.ollama.enabled_models = vec!["deepseek-v4.1-flash".to_string()];
    cfg.providers.ollama_local.enabled = true;
    cfg.providers.ollama_local.base_url = format!("http://{addr}/nolocal");
    cfg.providers.ollama_local.enabled_models = vec!["qwen3:32b".to_string()];

    let local_catalog = Arc::new(LocalOllamaCatalogCache::new(
        &cfg.providers.ollama_local.base_url,
    ));
    local_catalog.update(
        &cfg.providers.ollama_local.base_url,
        vec![LocalOllamaModelInfo {
            id: "qwen3:32b".to_string(),
            display_name: "qwen3:32b".to_string(),
            context_window: Some(131_072),
            size_bytes: None,
            parameter_size: None,
            quantization_level: None,
            family: Some("qwen3".to_string()),
            supports_tools: true,
            supports_vision: false,
            supports_thinking: true,
            thinking_levels: vec!["low".into(), "medium".into(), "high".into()],
            thinking_default: Some("medium".into()),
            thinking_allow_disable: true,
        }],
    );

    // Sidecar snapshot toggleable between cli/unhydrated and desktop/hydrated.
    let sidecar_snap: Arc<Mutex<Option<SidecarLsSnapshot>>> = Arc::new(Mutex::new(None));
    let sidecar_snap_c = Arc::clone(&sidecar_snap);
    let captured_ls_addrs = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let captured_ls_c = Arc::clone(&captured_ls_addrs);

    let fetcher: SidecarSnapshotFetcher = Arc::new(move |ls_addr: Option<&str>| {
        captured_ls_c
            .lock()
            .unwrap()
            .push(ls_addr.map(str::to_string));
        let snap = sidecar_snap_c.lock().unwrap().clone();
        Box::pin(async move { snap })
    });

    let codex_loader: CodexQuotaLoader = Arc::new(move |_binding| {
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(CodexRateLimitWindow {
                used_percent: 98.0, // Guardrail #3: >= 95% and reset elapsed!
                resets_at: Some(now_s.saturating_sub(60)),
                observed_at_ms: now_ms.saturating_sub(120_000),
            }),
            weekly: Some(CodexRateLimitWindow {
                used_percent: 40.0,
                resets_at: Some(now_s + 86_400),
                observed_at_ms: now_ms.saturating_sub(120_000),
            }),
        })
    });

    let ollama_loader: OllamaQuotaLoader = Arc::new(move || {
        Some(OllamaQuotaRecord {
            snapshot: Some(OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 12.5,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                purchased_balance_usd: Some(5.0),
                plan_tier: Some("pro".to_string()),
                ..Default::default()
            }),
            fetched_at_ms: Some(now_ms),
            next_allowed_poll_at_ms: now_ms + 60_000,
            last_error: Some("raw internal ollama error token secret".to_string()),
            last_attempt_at_ms: Some(now_ms),
        })
    });

    let or_key_loader: OpenRouterKeyStatusLoader = Arc::new(move || {
        Some(OpenRouterKeyStatusRecord {
            label: Some("my-secret-key-label".to_string()),
            limit_usd: Some(100.0),
            limit_remaining_usd: Some(80.0),
            is_free_tier: true, // Guardrail #7: free tier => concurrency = 1
            rate_limit_requests: Some(20),
            rate_limit_interval: Some("10s".to_string()),
            free_model_daily_requests: Some(50),
            fetched_at_ms: now_ms,
            next_allowed_poll_at_ms: now_ms + 60_000,
            last_error: Some("raw openrouter key error".to_string()),
            ..Default::default()
        })
    });

    let state = ProxyState::from_config_with_codex_auth(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(auth_store),
            env_fallback: false,
            local_ollama_catalog: Some(local_catalog),
            mcp_bridge_token: Some(TEST_RO_TOKEN.to_string()),
            sidecar_snapshot_fetcher: Some(fetcher),
            codex_quota_loader: Some(codex_loader),
            ollama_quota_loader: Some(ollama_loader),
            openrouter_key_status_loader: Some(or_key_loader),
            ..Default::default()
        },
        Arc::new(StubCodexAuth),
    )
    .unwrap();
    let app = build_router(state);

    // Phase A: Sidecar absent -> cli_proxy, ls_hydrated == false, CUJ 7 rule returns proxy variants!
    // Also verify invalid/non-loopback X-Agyc-Client-Ls-Address is stripped while valid loopback passes.
    let status_cli = call_tool_json_with_headers(
        &app,
        TEST_RO_TOKEN,
        "provider_status",
        json!({"include_non_callable": false}),
        Some("1"),
        Some("https://evil.example:443"),
    )
    .await;
    assert_eq!(captured_ls_addrs.lock().unwrap().as_slice(), &[None]);
    assert_eq!(status_cli["dispatch"]["mode"], "cli_proxy");
    assert_eq!(status_cli["dispatch"]["ls_hydrated"], false);
    assert_eq!(status_cli["dispatch"]["hybrid_active"], true);
    assert_eq!(status_cli["dispatch"]["issue"], "ls_not_connected_cli_mode");

    // C1 redaction: no email, key label, secret key, or raw error string.
    let raw_cli = status_cli.to_string();
    for forbidden in [
        "alice@secret.example.com",
        "my-secret-key-label",
        "raw internal ollama error",
        "raw openrouter key error",
        "AIzaFakeSecretKeyForBridgeTest",
        "sk-or-secret",
        "sk-ocgo-secret",
        "ollama-secret",
        "codex-secret",
        "acct_secret_999",
    ] {
        assert!(
            !raw_cli.contains(forbidden),
            "C1 leak detected: {forbidden}"
        );
    }

    // Guardrail #3: Codex reset_due_unverified.
    assert_eq!(
        status_cli["providers"]["openai-codex"]["headroom"],
        "reset_due_unverified"
    );
    assert_eq!(
        status_cli["providers"]["openai-codex"]["recommended_max_concurrency"],
        1
    );
    // Guardrail #4: ollama-local concurrency == 1.
    assert_eq!(
        status_cli["providers"]["ollama-local"]["recommended_max_concurrency"],
        1
    );
    assert_eq!(
        status_cli["providers"]["ollama-local"]["single_model_preferred"],
        true
    );
    // Guardrail #7: OpenRouter free tier => concurrency == 1.
    assert_eq!(
        status_cli["providers"]["openrouter"]["recommended_max_concurrency"],
        1
    );
    assert_eq!(status_cli["providers"]["openrouter"]["zdr_only"], true);
    assert_eq!(status_cli["providers"]["openrouter"]["zdr_verified"], true);
    // OpenCode Go remaining pct = 100 - used (rolling 20 => 80, weekly 35 => 65).
    assert_eq!(status_cli["providers"]["opencode-go"]["w5h_pct"], 80);
    assert_eq!(status_cli["providers"]["opencode-go"]["weekly_pct"], 65);
    assert_eq!(status_cli["providers"]["opencode-go"]["monthly_pct"], 90);

    // CUJ 7: variants MUST NOT be empty when ls_hydrated == false, and all have invoke_subagent_model: null + routing_slug populated.
    let cli_variants = status_cli["variants"].as_array().unwrap();
    assert!(!cli_variants.is_empty());
    assert!(cli_variants.len() <= MAX_PROVIDER_STATUS_VARIANTS);
    for v in cli_variants {
        assert!(v["invoke_subagent_model"].is_null());
        assert_eq!(v["callable_via_invoke_subagent"], false);
        assert!(v["routing_slug"].as_str().is_some());
    }
    // Guardrail #5: training_opt_in excluded from provider_status, surfaced on find_models(callable_only: false).
    assert!(
        !cli_variants
            .iter()
            .any(|v| v["id"].as_str() == Some("beam-contributor"))
    );
    let training_found = call_tool_json(
        &app,
        TEST_RO_TOKEN,
        "find_models",
        json!({"query": "beam-contributor", "callable_only": false}),
    )
    .await;
    assert_eq!(
        training_found["variants"][0]["unavailable_reason"],
        "training_opt_in"
    );
    // Guardrail #6: deepseek-v4.1-flash on OpenRouter has safety_retention=true (not strict) => excluded under zdr_only!
    assert!(
        !cli_variants
            .iter()
            .any(|v| v["provider"] == "openrouter" && v["id"] == "deepseek-v4.1-flash")
    );
    // Guardrail #9: deepseek-v4.1-flash on ollama and opencode-go still present with distinct slugs.
    let ds_providers: Vec<&str> = cli_variants
        .iter()
        .filter(|v| v["id"] == "deepseek-v4.1-flash")
        .map(|v| v["provider"].as_str().unwrap())
        .collect();
    assert!(ds_providers.contains(&"ollama"));
    assert!(ds_providers.contains(&"opencode-go"));

    // Guardrail #12: privacy == local_only restricts strictly to ollama-local.
    let local_found = call_tool_json(
        &app,
        TEST_RO_TOKEN,
        "find_models",
        json!({"privacy": "local_only", "callable_only": true}),
    )
    .await;
    assert_eq!(local_found["returned"], 3); // low, medium, high for qwen3:32b
    for v in local_found["variants"].as_array().unwrap() {
        assert_eq!(v["provider"], "ollama-local");
        assert_eq!(v["usd_per_1m"], json!([0.0, 0.0]));
    }

    // Guardrail #6: privacy == zdr_only returns ollama-local + strict ZDR OpenRouter only.
    let zdr_found = call_tool_json(
        &app,
        TEST_RO_TOKEN,
        "find_models",
        json!({"privacy": "zdr_only", "callable_only": true}),
    )
    .await;
    for v in zdr_found["variants"].as_array().unwrap() {
        let p = v["provider"].as_str().unwrap();
        assert!(p == "ollama-local" || p == "openrouter");
        assert_eq!(v["zdr_status"], "strict");
    }

    // Phase B: Hydrated Desktop Sidecar snapshot with weekly == 0 on Claude group (Guardrail #16)
    // and synthetic 1.0 on proxy model (Guardrail #1).
    *sidecar_snap.lock().unwrap() = Some(SidecarLsSnapshot {
        schema_version: 1,
        pid: 4242,
        started_at_ms: now_ms,
        ls_connected: true,
        ls_hydrated: true,
        hybrid_active: true,
        antigravity_subscription: Some(RedactedAntigravitySubscription {
            tier_name: "Pro".to_string(),
            groups: vec![
                AntigravityQuotaGroup {
                    display_name: "Claude Models".to_string(),
                    buckets: vec![
                        AntigravityQuotaBucket {
                            window: "5h".to_string(),
                            remaining_fraction: 0.75,
                            resets_at_ms: Some(now_ms + 3_600_000),
                            disabled: false,
                        },
                        AntigravityQuotaBucket {
                            window: "weekly".to_string(),
                            remaining_fraction: 0.0, // Guardrail #16: forces 5h=0 & disabled=true!
                            resets_at_ms: Some(now_ms + 86_400_000),
                            disabled: false,
                        },
                    ],
                },
                AntigravityQuotaGroup {
                    display_name: "Gemini Models".to_string(),
                    buckets: vec![AntigravityQuotaBucket {
                        window: "5h".to_string(),
                        remaining_fraction: 0.90,
                        resets_at_ms: Some(now_ms + 3_600_000),
                        disabled: false,
                    }],
                },
            ],
        }),
        antigravity_subscription_state: Some(AntigravitySubscriptionState::Ready),
        opencode_go_usage: None,
        models: vec![
            SidecarLsModelEntry {
                label: "Claude Opus 5.5 (Thinking)".to_string(),
                model_id: Some("MODEL_PLACEHOLDER_M400".to_string()),
                alias: None,
                model_url: None,
                provider_enum: None,
                in_client_configs: true,
                disabled: false,
                quota_remaining_fraction: Some(0.80),
                quota_resets_at_utc: None,
            },
            SidecarLsModelEntry {
                label: "Gemini 4 Neon (High)".to_string(),
                model_id: Some("MODEL_PLACEHOLDER_M532".to_string()),
                alias: None,
                model_url: None,
                provider_enum: None,
                in_client_configs: true,
                disabled: false,
                quota_remaining_fraction: Some(0.90),
                quota_resets_at_utc: None,
            },
            SidecarLsModelEntry {
                label: "DeepSeek V4.1 Flash (OpenCode Go) (High)".to_string(),
                model_id: Some("MODEL_PLACEHOLDER_M801".to_string()),
                alias: None,
                model_url: Some("gemini-api://ocgo--deepseek-v4.1-flash~ehigh".to_string()),
                provider_enum: Some("API_PROVIDER_GOOGLE_GEMINI".to_string()),
                in_client_configs: true,
                disabled: false,
                quota_remaining_fraction: Some(1.0), // Guardrail #1 synthetic 1.0!
                quota_resets_at_utc: None,
            },
        ],
    });

    // Wait > 2s? No! Pass a different valid loopback X-Agyc-Client-Ls-Address so cache misses immediately without sleeping!
    let status_desktop = call_tool_json_with_headers(
        &app,
        TEST_RO_TOKEN,
        "provider_status",
        json!({"include_non_callable": false}),
        Some("1"),
        Some("127.0.0.1:50123"),
    )
    .await;
    assert_eq!(
        captured_ls_addrs.lock().unwrap().last().unwrap().as_deref(),
        Some("127.0.0.1:50123")
    );
    assert_eq!(status_desktop["dispatch"]["mode"], "desktop_ls");
    assert_eq!(status_desktop["dispatch"]["ls_hydrated"], true);
    assert!(status_desktop["dispatch"]["issue"].is_null());

    // Guardrail #16: Claude group weekly==0 forced w5h_pct=0 & disabled=true.
    let groups = status_desktop["providers"]["antigravity"]["groups"]
        .as_array()
        .unwrap();
    let claude_group = groups
        .iter()
        .find(|g| g["name"] == "Claude Models")
        .unwrap();
    assert_eq!(claude_group["weekly_pct"], 0);
    assert_eq!(claude_group["w5h_pct"], 0);
    assert_eq!(claude_group["disabled"], true);
    assert_eq!(claude_group["headroom"], "exhausted");

    // In hydrated mode, only actually callable variants appear when include_non_callable == false:
    // Gemini 4 Neon (built-in) and DeepSeek V4.1 Flash (OpenCode Go) are callable; Claude is exhausted!
    let desktop_variants = status_desktop["variants"].as_array().unwrap();
    assert!(
        !desktop_variants
            .iter()
            .any(|v| v["provider"] == "antigravity" && v["id"] == "claude-opus-5-5")
    );
    let neon = desktop_variants
        .iter()
        .find(|v| v["provider"] == "antigravity" && v["id"] == "gemini-4-neon")
        .expect("builtin gemini-4-neon callable");
    assert_eq!(neon["invoke_subagent_model"], "Gemini 4 Neon (High)");
    assert_eq!(neon["ls_w5h_pct"], 90);
    assert!(neon["routing_slug"].is_null());

    let ocgo_ds = desktop_variants
        .iter()
        .find(|v| v["provider"] == "opencode-go" && v["id"] == "deepseek-v4.1-flash")
        .expect("ocgo deepseek callable");
    assert_eq!(
        ocgo_ds["invoke_subagent_model"],
        "DeepSeek V4.1 Flash (OpenCode Go) (High)"
    );
    assert!(
        ocgo_ds["ls_w5h_pct"].is_null(),
        "Guardrail #1: proxy model must not expose synthetic 1.0 ls_w5h_pct"
    );

    srv.abort();
}

#[tokio::test]
async fn openrouter_zdr_unverified_fails_closed_and_variant_caps_hold() {
    let mut cfg = Config::default();
    cfg.providers.openrouter.zdr_only = true;
    // Enable 10 dynamic OpenRouter models so > 24 variants would be produced without caps if non-ZDR,
    // and enable 10 Gemini models -> 30+ variants to test 24 cap.
    cfg.providers.openrouter.enabled_models = vec![
        "anthropic/claude-opus-5.5".to_string(),
        "acme/custom-tool-model".to_string(),
    ];
    cfg.providers.gemini.enabled_models = vec![
        "gemini-4-carbon".to_string(),
        "gemini-4-neon".to_string(),
        "gemini-helium".to_string(),
        "gemini-4-hydrogen".to_string(),
        "gemini-4-argon".to_string(),
        "gemini-3.8-flash".to_string(),
        "gemini-4.1-pro".to_string(),
        "gemini-4.2-flash".to_string(),
        "gemini-5-pro".to_string(),
    ];

    let auth_store = Arc::new(MemoryAuthStore::new());
    auth_store
        .save_openrouter(&OpenRouterCredentials::parse("sk-or-test-key-123456").unwrap())
        .unwrap();
    auth_store
        .save_gemini(&GeminiCredentials::new(
            companion_core::ApiKey::parse_strict("AIzaFakeKeyForCapTest1234").unwrap(),
        ))
        .unwrap();

    // Populate only openrouter_metadata_cache (no live ZDR fetch => zdr_fetched == false).
    let meta_cache = Arc::new(std::sync::RwLock::new(HashMap::from([
        (
            "anthropic/claude-opus-5.5".to_string(),
            OpenRouterModelPriceRecord {
                model_id: "anthropic/claude-opus-5.5".to_string(),
                display_name: "Claude Opus 5.5".to_string(),
                context_length: Some(1_000_000),
                max_output_tokens: Some(128_000),
                prompt_usd_per_token: Some(0.000005),
                completion_usd_per_token: Some(0.000025),
                cache_read_usd_per_token: None,
                cache_write_usd_per_token: None,
                request_usd: None,
                image_usd: None,
                supports_reasoning: true,
                supports_vision: true,
                supports_tools: true,
                updated_at_ms: 1_700_000_000_000,
            },
        ),
        (
            "acme/custom-tool-model".to_string(),
            OpenRouterModelPriceRecord {
                model_id: "acme/custom-tool-model".to_string(),
                display_name: "Custom Tool Model".to_string(),
                context_length: Some(128_000),
                max_output_tokens: Some(16_000),
                prompt_usd_per_token: Some(0.000001),
                completion_usd_per_token: Some(0.000002),
                cache_read_usd_per_token: None,
                cache_write_usd_per_token: None,
                request_usd: None,
                image_usd: None,
                supports_reasoning: false,
                supports_vision: false,
                supports_tools: true,
                updated_at_ms: 1_700_000_000_000,
            },
        ),
    ])));
    // Set openrouter base_url to a closed/instant-fail port or leave cold with instant fail:
    // here we use an invalid-TLS loopback listener so get_or_refresh_snapshot fails in < 5ms!
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            use tokio::io::AsyncWriteExt;
            let _ = s.write_all(b"NOT_TLS\r\n").await;
            let _ = s.shutdown().await;
        }
    });
    cfg.providers.openrouter.base_url = format!("https://{addr}");

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(auth_store),
            env_fallback: false,
            openrouter_metadata_cache: Some(meta_cache),
            mcp_bridge_token: Some(TEST_RO_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    let status = call_tool_json(&app, TEST_RO_TOKEN, "provider_status", json!({})).await;
    assert_eq!(status["providers"]["openrouter"]["zdr_only"], true);
    assert_eq!(status["providers"]["openrouter"]["zdr_verified"], false);
    let variants = status["variants"].as_array().unwrap();
    assert_eq!(variants.len(), MAX_PROVIDER_STATUS_VARIANTS);
    assert!(status["truncated_variants"].as_u64().unwrap() > 0);
    // Guardrail #6: OpenRouter must NOT leak unverified models when zdr_only == true.
    assert!(!variants.iter().any(|v| v["provider"] == "openrouter"));

    // find_models with callable_only: false exposes zdr_blocked + zdr_status == "unverified".
    let found = call_tool_json(
        &app,
        TEST_RO_TOKEN,
        "find_models",
        json!({"provider": "openrouter", "callable_only": false}),
    )
    .await;
    let first = &found["variants"][0];
    assert_eq!(first["zdr_status"], "unverified");
    assert_eq!(first["unavailable_reason"], "zdr_blocked");
    assert_eq!(first["callable_via_invoke_subagent"], false);

    // Offline metadata cache display_name must still be searchable via find_models(query=...).
    let custom_found = call_tool_json(
        &app,
        TEST_RO_TOKEN,
        "find_models",
        json!({
            "provider": "openrouter",
            "query": "Custom Tool Model",
            "callable_only": false
        }),
    )
    .await;
    assert_eq!(custom_found["returned"], 1);
    assert_eq!(custom_found["variants"][0]["id"], "acme/custom-tool-model");

    srv.abort();
}

#[tokio::test]
async fn ollama_local_unready_sets_zero_concurrency_and_reprobes_after_cold_error() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let healthy = Arc::new(AtomicBool::new(false));
    let healthy_tags = Arc::clone(&healthy);
    let healthy_show = Arc::clone(&healthy);

    let mock_ollama = Router::new()
        .route(
            "/api/tags",
            get(move || {
                let is_healthy = healthy_tags.load(Ordering::SeqCst);
                async move {
                    if !is_healthy {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [(header::CONTENT_TYPE, "text/plain")],
                            "starting".to_string(),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({
                                "models": [
                                    { "name": "qwen3:32b", "model": "qwen3:32b", "size": 1000 }
                                ]
                            })
                            .to_string(),
                        )
                    }
                }
            }),
        )
        .route(
            "/api/show",
            post(move || {
                let is_healthy = healthy_show.load(Ordering::SeqCst);
                async move {
                    if !is_healthy {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [(header::CONTENT_TYPE, "text/plain")],
                            "starting".to_string(),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({
                                "capabilities": ["completion", "tools", "thinking"],
                                "model_info": { "qwen3.context_length": 131072 }
                            })
                            .to_string(),
                        )
                    }
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_ollama).await;
    });
    tokio::task::yield_now().await;

    let mut cfg = Config::default();
    cfg.providers.ollama_local.enabled = true;
    cfg.providers.ollama_local.base_url = format!("http://{addr}");
    cfg.providers.ollama_local.enabled_models = vec!["qwen3:32b".to_string()];

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(Arc::new(MemoryAuthStore::new())),
            env_fallback: false,
            mcp_bridge_token: Some(TEST_RO_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    // Cold probe fails while daemon is down: ready=false AND recommended_max_concurrency=0.
    let status_down = call_tool_json(&app, TEST_RO_TOKEN, "provider_status", json!({})).await;
    let local_down = &status_down["providers"]["ollama-local"];
    assert_eq!(local_down["ready"], false);
    assert_eq!(local_down["error"], "unreachable");
    assert_eq!(local_down["recommended_max_concurrency"], 0);

    // Daemon starts mid-session: subsequent call must re-probe instead of sticking on last_error.
    healthy.store(true, Ordering::SeqCst);
    let status_up = call_tool_json(&app, TEST_RO_TOKEN, "provider_status", json!({})).await;
    let local_up = &status_up["providers"]["ollama-local"];
    assert_eq!(local_up["ready"], true);
    assert!(local_up["error"].is_null());
    assert_eq!(local_up["recommended_max_concurrency"], 1);
    assert_eq!(local_up["quota_source"], "local_probe");

    srv.abort();
}

#[tokio::test]
async fn active_exhaustion_overrides_expired_reset_due_unverified_for_codex_and_opencode_go() {
    let mock_ocgo = Router::new().route(
        "/ocgo/v1/usage",
        get(|| async {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                json!({
                    "usage": {
                        "rolling": { "status": "ok", "percent": 98, "resets_at": "2020-01-01T00:00:00Z" },
                        "weekly": { "status": "ok", "percent": 100, "resets_at": "2099-01-01T00:00:00Z" },
                        "monthly": { "status": "ok", "percent": 20, "resets_at": "2099-01-15T00:00:00Z" }
                    }
                })
                .to_string(),
            )
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_ocgo).await;
    });
    tokio::task::yield_now().await;

    let now_ms = crate::bridge::status::current_epoch_ms();
    let now_s = now_ms / 1_000;
    let auth_store = Arc::new(MemoryAuthStore::new());
    let binding = CodexSignInBinding::new_random();
    auth_store
        .save_codex(&CodexCredentials {
            schema_version: 1,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new("codex-secret-token"),
            refresh_token: SecretString::new("codex-refresh-token"),
            id_token: None,
            account_id: "acct_exhaust_test".to_string(),
            expires_at_ms: now_ms + 3_600_000,
            plan_type: Some("pro".to_string()),
            email_hint: None,
            last_refresh_utc: "2026-01-01T00:00:00Z".to_string(),
            quota_binding: Some(binding),
        })
        .unwrap();
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse("sk-ocgo-exhaust-test").unwrap())
        .unwrap();

    let codex_loader: CodexQuotaLoader = Arc::new(move |_binding| {
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(CodexRateLimitWindow {
                used_percent: 98.0, // expired (>= 95% and past resets_at)
                resets_at: Some(now_s.saturating_sub(120)),
                observed_at_ms: now_ms,
            }),
            weekly: Some(CodexRateLimitWindow {
                used_percent: 100.0, // actively exhausted (future resets_at)
                resets_at: Some(now_s + 86_400),
                observed_at_ms: now_ms,
            }),
        })
    });

    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("http://{addr}/ocgo");
    cfg.providers.opencode_go.enabled_models = vec!["deepseek-v4.1-flash".to_string()];

    let state = ProxyState::from_config_with_codex_auth(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(auth_store),
            env_fallback: false,
            mcp_bridge_token: Some(TEST_RO_TOKEN.to_string()),
            codex_quota_loader: Some(codex_loader),
            ..Default::default()
        },
        Arc::new(StubCodexAuth),
    )
    .unwrap();
    let app = build_router(state);

    let status = call_tool_json(&app, TEST_RO_TOKEN, "provider_status", json!({})).await;

    for provider in ["openai-codex", "opencode-go"] {
        let entry = &status["providers"][provider];
        assert_eq!(entry["headroom"], "exhausted", "{provider} headroom");
        assert_eq!(entry["ready"], false, "{provider} ready");
        assert_eq!(
            entry["recommended_max_concurrency"], 0,
            "{provider} concurrency"
        );
        assert_eq!(entry["w5h_pct"], 0, "{provider} Guardrail #16 w5h_pct");
        assert_eq!(entry["weekly_pct"], 0, "{provider} weekly_pct");
    }

    // Also verify None resets_at on an exhausted 5h window with expired weekly window overrides reset_due_unverified.
    let codex_none_reset_entry = crate::bridge::status::build_codex_status_for_test(
        true,
        None,
        Some(&CodexRateLimitsSnapshot {
            five_hour: Some(CodexRateLimitWindow {
                used_percent: 100.0,
                resets_at: None,
                observed_at_ms: now_ms,
            }),
            weekly: Some(CodexRateLimitWindow {
                used_percent: 98.0,
                resets_at: Some(now_s.saturating_sub(60)),
                observed_at_ms: now_ms,
            }),
        }),
        now_ms,
    );
    assert_eq!(codex_none_reset_entry.headroom, "exhausted");
    assert!(!codex_none_reset_entry.ready);
    assert_eq!(codex_none_reset_entry.recommended_max_concurrency, 0);

    srv.abort();
}

#[tokio::test]
async fn backward_clock_jump_marks_quota_stale_across_codex_openrouter_and_ollama() {
    let now_ms = crate::bridge::status::current_epoch_ms();
    let future_observed_ms = now_ms + 600_000;
    let now_s = now_ms / 1_000;

    let auth_store = Arc::new(MemoryAuthStore::new());
    let binding = CodexSignInBinding::new_random();
    auth_store
        .save_codex(&CodexCredentials {
            schema_version: 1,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new("codex-secret-token"),
            refresh_token: SecretString::new("codex-refresh-token"),
            id_token: None,
            account_id: "acct_clock_test".to_string(),
            expires_at_ms: now_ms + 3_600_000,
            plan_type: Some("pro".to_string()),
            email_hint: None,
            last_refresh_utc: "2026-01-01T00:00:00Z".to_string(),
            quota_binding: Some(binding),
        })
        .unwrap();
    auth_store
        .save_ollama(&OllamaCredentials::parse("ollama-secret-clock").unwrap())
        .unwrap();
    auth_store
        .save_openrouter(&OpenRouterCredentials::parse("sk-or-secret-clock").unwrap())
        .unwrap();

    let codex_loader: CodexQuotaLoader = Arc::new(move |_| {
        Some(CodexRateLimitsSnapshot {
            five_hour: Some(CodexRateLimitWindow {
                used_percent: 25.0,
                resets_at: Some(now_s + 3_600),
                observed_at_ms: future_observed_ms,
            }),
            weekly: None,
        })
    });
    let ollama_loader: OllamaQuotaLoader = Arc::new(move || {
        Some(OllamaQuotaRecord {
            snapshot: Some(OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 10.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                purchased_balance_usd: None,
                plan_tier: Some("pro".to_string()),
                ..Default::default()
            }),
            fetched_at_ms: Some(future_observed_ms),
            next_allowed_poll_at_ms: future_observed_ms + 60_000,
            last_error: None,
            last_attempt_at_ms: Some(future_observed_ms),
        })
    });
    let or_key_loader: OpenRouterKeyStatusLoader = Arc::new(move || {
        Some(OpenRouterKeyStatusRecord {
            label: None,
            limit_usd: Some(50.0),
            limit_remaining_usd: Some(40.0),
            is_free_tier: false,
            rate_limit_requests: None,
            rate_limit_interval: None,
            free_model_daily_requests: None,
            fetched_at_ms: future_observed_ms,
            next_allowed_poll_at_ms: future_observed_ms + 60_000,
            last_error: None,
            ..Default::default()
        })
    });

    // Fail OpenRouter catalog refresh quickly so it doesn't wait 1s.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            use tokio::io::AsyncWriteExt;
            let _ = s.write_all(b"NOT_TLS\r\n").await;
            let _ = s.shutdown().await;
        }
    });

    let mut cfg = Config::default();
    cfg.providers.openrouter.base_url = format!("https://{addr}");

    let state = ProxyState::from_config_with_codex_auth(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(auth_store),
            env_fallback: false,
            mcp_bridge_token: Some(TEST_RO_TOKEN.to_string()),
            codex_quota_loader: Some(codex_loader),
            ollama_quota_loader: Some(ollama_loader),
            openrouter_key_status_loader: Some(or_key_loader),
            ..Default::default()
        },
        Arc::new(StubCodexAuth),
    )
    .unwrap();
    let app = build_router(state);

    let status = call_tool_json(&app, TEST_RO_TOKEN, "provider_status", json!({})).await;
    for provider in ["openai-codex", "openrouter", "ollama"] {
        assert_eq!(
            status["providers"][provider]["stale"], true,
            "{provider} should be stale when observed_ms > now_ms"
        );
    }

    srv.abort();
}
