use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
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
    OllamaIncludedUsdBalance, OllamaLegacyQuotaWindow, OllamaQuotaRecord, OpenCodeGoCredentials,
    OpenRouterCredentials, OpenRouterKeyStatusRecord, SecretString,
};
use companion_providers::{
    BoxFuture, CodexAuth, ForwardRequest, ForwardResponse, LocalOllamaCatalogCache,
    OpenCodeGoUsage, OpenCodeGoUsageCache, OpenCodeGoUsageSnapshot, OpenCodeGoUsageWindow,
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

const TEST_BRIDGE_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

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

fn get_provider_status_req(
    query: Option<&str>,
    token: Option<&str>,
    ls_addr: Option<&str>,
) -> Request<Body> {
    let uri = match query {
        Some(q) => format!("/_bridge/v1/provider-status?{q}"),
        None => "/_bridge/v1/provider-status".to_string(),
    };
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(ls) = ls_addr {
        builder = builder.header(HEADER_CLIENT_LS_ADDRESS, ls);
    }
    builder.body(Body::empty()).unwrap()
}

fn assert_security_headers(headers: &http::HeaderMap) {
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert!(
        headers.get("x-agyc-tools-hash").is_none(),
        "x-agyc-tools-hash must not be emitted"
    );
}

async fn fetch_provider_status_json(
    app: &Router,
    token: &str,
    query: Option<&str>,
    ls_addr: Option<&str>,
) -> Value {
    let req = get_provider_status_req(query, Some(token), ls_addr);
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_security_headers(resp.headers());
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(
        body.len() <= MAX_MCP_TOOL_PAYLOAD_BYTES,
        "payload exceeded 16 KiB: {} bytes",
        body.len()
    );
    serde_json::from_slice(&body).expect("provider status json")
}

#[tokio::test]
async fn bridge_provider_status_auth_methods_query_and_security_headers() {
    // 1. Unconfigured mcp_bridge_token -> deterministic 401 (even with invalid query).
    for unconfigured_token in [None, Some(String::new())] {
        let state_unconfigured = ProxyState::from_config_with_options(
            Config::default(),
            Arc::new(NoopUsageSink),
            ProxyStateOptions {
                env_fallback: false,
                mcp_bridge_token: unconfigured_token,
                ..Default::default()
            },
        )
        .unwrap();
        let app_unconfigured = build_router(state_unconfigured);
        let resp = app_unconfigured
            .oneshot(get_provider_status_req(
                Some("unknown=1"),
                Some(TEST_BRIDGE_TOKEN),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_security_headers(resp.headers());
    }

    // 2. Configured token: verify auth, method guards, query validation, and security headers.
    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    // 2a. Auth failures (401), including precedence before query validation.
    let auth_fail_cases: &[(&str, Option<&str>, Vec<String>)] = &[
        ("missing header", None, vec![]),
        ("wrong token", None, vec!["Bearer wrong-token".to_string()]),
        (
            "wrong token precedes bad query",
            Some("unknown=1"),
            vec!["Bearer wrong-token".to_string()],
        ),
        (
            "missing header precedes bad query",
            Some("unknown=1"),
            vec![],
        ),
        ("empty bearer", None, vec!["Bearer ".to_string()]),
        (
            "non-bearer Basic",
            None,
            vec!["Basic dXNlcjpwYXNz".to_string()],
        ),
        (
            "lowercase bearer",
            None,
            vec![format!("bearer {TEST_BRIDGE_TOKEN}")],
        ),
        (
            "duplicate Authorization header",
            None,
            vec![
                format!("Bearer {TEST_BRIDGE_TOKEN}"),
                format!("Bearer {TEST_BRIDGE_TOKEN}"),
            ],
        ),
    ];
    for (label, query, auth_headers) in auth_fail_cases {
        let uri = match query {
            Some(q) => format!("/_bridge/v1/provider-status?{q}"),
            None => "/_bridge/v1/provider-status".to_string(),
        };
        let mut builder = Request::builder().method("GET").uri(uri);
        for hdr in auth_headers {
            builder = builder.header(header::AUTHORIZATION, hdr.as_str());
        }
        let resp = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{label}");
        assert_security_headers(resp.headers());
    }

    // 2b. Method guards on /_bridge/v1/provider-status -> 405, old /_bridge/v1/mcp -> 404.
    for method in ["POST", "PUT", "DELETE", "HEAD", "OPTIONS"] {
        let req = Request::builder()
            .method(method)
            .uri("/_bridge/v1/provider-status")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_BRIDGE_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "method={method}"
        );
        assert_security_headers(resp.headers());
    }

    for (method, uri) in [("POST", "/_bridge/v1/mcp"), ("GET", "/_bridge/v1/mcp")] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {TEST_BRIDGE_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{method} {uri}");
        assert_security_headers(resp.headers());
    }

    // 2c. Valid query strings -> 200 OK.
    for (query, expect_unconfigured) in [
        (None, false),
        (Some(""), false),
        (Some("include_unconfigured=false"), false),
        (Some("include_unconfigured=true"), true),
    ] {
        let body = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, query, None).await;
        let providers = body["providers"].as_object().expect("providers map");
        if expect_unconfigured {
            assert_eq!(providers.len(), 7, "query={query:?}");
        } else {
            assert_eq!(providers.len(), 0, "query={query:?}");
        }
    }

    // 2d. Invalid query strings -> 400 Bad Request + security headers.
    let bad_queries = [
        "foo=bar",
        "include_unconfigured=true&extra=1",
        "include_unconfigured=true&include_unconfigured=false",
        "include_unconfigured=true&include_unconfigured=true",
        "include_unconfigured",
        "foo",
        "include_unconfigured=",
        "&",
        "include_unconfigured=true&",
        "&&",
        "=true",
        "Include_Unconfigured=true",
        "include_unconfigured=TRUE",
        "include_unconfigured=False",
        "%69nclude_unconfigured=true",
        "include_unconfigured=true%20",
        "include_unconfigured=1",
        "include_unconfigured=true=1",
    ];
    for q in bad_queries {
        let resp = app
            .clone()
            .oneshot(get_provider_status_req(
                Some(q),
                Some(TEST_BRIDGE_TOKEN),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "query={q:?}");
        assert_security_headers(resp.headers());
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

    // Advance idle duration slightly then probe /_bridge/v1/provider-status (401 unauth).
    tokio::time::sleep(Duration::from_millis(20)).await;
    let idle_before = state.idle_duration();
    let unauth_probe = app
        .clone()
        .oneshot(get_provider_status_req(None, None, None))
        .await
        .unwrap();
    assert_eq!(unauth_probe.status(), StatusCode::UNAUTHORIZED);
    assert!(
        state.idle_duration() >= idle_before,
        "bridge 401 probe must not reset idle_duration"
    );
    assert_eq!(state.in_flight_requests(), 0);

    // Also verify authenticated 200 and 400 probes on /_bridge/v1/provider-status are exempt.
    let auth_state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let auth_app = build_router(auth_state.clone());
    tokio::time::sleep(Duration::from_millis(20)).await;
    for (query, expected_status) in [
        (None, StatusCode::OK),
        (Some("bad=1"), StatusCode::BAD_REQUEST),
    ] {
        let auth_idle_before = auth_state.idle_duration();
        let probe_resp = auth_app
            .clone()
            .oneshot(get_provider_status_req(
                query,
                Some(TEST_BRIDGE_TOKEN),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(probe_resp.status(), expected_status);
        assert!(
            auth_state.idle_duration() >= auth_idle_before,
            "bridge {expected_status} probe must not reset idle_duration"
        );
        assert_eq!(auth_state.in_flight_requests(), 0);
    }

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
        state.in_flight_requests(),
        1,
        "pre-TTFB request must increment in_flight_requests while blocked before first byte"
    );
    release.notify_one();
    let resp = req_task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    tx.send(Ok(Bytes::from_static(b"{}"))).await.unwrap();
    drop(tx);
    let _ = resp.into_body().collect().await.unwrap();
    assert_eq!(state.in_flight_requests(), 0);

    let err_snap = state
        .stats()
        .provider_error_snapshot(TelemetryProvider::Gemini);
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
    let _ = meta_resp.into_body().collect().await.unwrap();
    assert_eq!(state.in_flight_requests(), 0);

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
        state.in_flight_requests(),
        1,
        "generation RPC must hold in_flight_requests while paused pre-TTFB"
    );
    release_gen.notify_one();
    let gen_resp = task.await.unwrap();
    assert_eq!(gen_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let _ = gen_resp.into_body().collect().await.unwrap();
    assert_eq!(state.in_flight_requests(), 0);
    assert_eq!(
        seen_paths.lock().unwrap().as_slice(),
        &["loadCodeAssist", "generateContent"]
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
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    let status = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    assert_eq!(status["providers"], json!({}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardrails_and_c1_redaction_with_sidecar_hydration_matrix() {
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
    cfg.providers.opencode_go.enabled_models = vec!["deepseek-v4.1-flash".to_string()];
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

    // Sidecar snapshot toggleable between absent and desktop-hydrated.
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
            is_free_tier: true, // Guardrail #7: free tier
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
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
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

    // Phase A: Sidecar absent -> verify invalid/non-loopback X-Agyc-Client-Ls-Address is stripped.
    let status_cli = fetch_provider_status_json(
        &app,
        TEST_BRIDGE_TOKEN,
        None,
        Some("https://evil.example:443"),
    )
    .await;
    assert_eq!(captured_ls_addrs.lock().unwrap().as_slice(), &[None]);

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

    // Guardrail #3: Codex reset_due marks stale = true while staying ready = true.
    assert_eq!(status_cli["providers"]["openai-codex"]["ready"], true);
    assert_eq!(status_cli["providers"]["openai-codex"]["stale"], true);
    // Guardrail #4: ollama-local sets single_model_preferred == true.
    assert_eq!(
        status_cli["providers"]["ollama-local"]["single_model_preferred"],
        true
    );
    // Guardrail #7: OpenRouter exposes free-tier and ZDR flags.
    assert_eq!(status_cli["providers"]["openrouter"]["zdr_only"], true);
    assert_eq!(status_cli["providers"]["openrouter"]["zdr_verified"], true);
    // OpenCode Go remaining pct = 100 - used (rolling 20 => 80, weekly 35 => 65).
    assert_eq!(status_cli["providers"]["opencode-go"]["w5h_pct"], 80);
    assert_eq!(status_cli["providers"]["opencode-go"]["weekly_pct"], 65);
    assert_eq!(status_cli["providers"]["opencode-go"]["monthly_pct"], 90);

    // Phase B: Hydrated Desktop Sidecar snapshot with weekly == 0 on Claude group.
    *sidecar_snap.lock().unwrap() = Some(SidecarLsSnapshot {
        schema_version: 1,
        pid: 4242,
        started_at_ms: now_ms,
        ls_connected: true,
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
                            remaining_fraction: 0.0, // forces 5h=0 & disabled=true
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
    });

    let status_desktop =
        fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, Some("127.0.0.1:50123")).await;
    assert_eq!(
        captured_ls_addrs.lock().unwrap().last().unwrap().as_deref(),
        Some("127.0.0.1:50123")
    );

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

    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_local_unready_marks_unreachable_and_reprobes_after_cold_error() {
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
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    // Cold probe fails while daemon is down: ready=false and error=unreachable.
    let status_down = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    let local_down = &status_down["providers"]["ollama-local"];
    assert_eq!(local_down["ready"], false);
    assert_eq!(local_down["error"], "unreachable");

    // Daemon starts mid-session: subsequent call must re-probe instead of sticking on last_error.
    healthy.store(true, Ordering::SeqCst);
    let status_up = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    let local_up = &status_up["providers"]["ollama-local"];
    assert_eq!(local_up["ready"], true);
    assert!(local_up["error"].is_null());
    assert_eq!(local_up["single_model_preferred"], true);
    assert_eq!(local_up["quota_source"], "local_probe");

    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            codex_quota_loader: Some(codex_loader),
            ..Default::default()
        },
        Arc::new(StubCodexAuth),
    )
    .unwrap();
    let app = build_router(state);

    let status = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;

    for provider in ["openai-codex", "opencode-go"] {
        let entry = &status["providers"][provider];
        assert_eq!(entry["ready"], false, "{provider} ready");
        assert_eq!(entry["w5h_pct"], 0, "{provider} w5h_pct");
        assert_eq!(entry["weekly_pct"], 0, "{provider} weekly_pct");
    }

    // Also verify None resets_at on an exhausted 5h window with expired weekly window overrides reset_due.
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
    assert!(!codex_none_reset_entry.ready);

    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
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
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            codex_quota_loader: Some(codex_loader),
            ollama_quota_loader: Some(ollama_loader),
            openrouter_key_status_loader: Some(or_key_loader),
            ..Default::default()
        },
        Arc::new(StubCodexAuth),
    )
    .unwrap();
    let app = build_router(state);

    let status = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    for provider in ["openai-codex", "openrouter", "ollama"] {
        assert_eq!(
            status["providers"][provider]["stale"], true,
            "{provider} should be stale when observed_ms > now_ms"
        );
    }

    srv.abort();
}

#[tokio::test]
async fn include_unconfigured_emits_all_seven_providers_and_unauthenticated_ocgo_ignores_sidecar() {
    let now_ms = crate::bridge::status::current_epoch_ms();
    let now_s = now_ms / 1_000;
    let fetcher: SidecarSnapshotFetcher = Arc::new(move |_| {
        Box::pin(async move {
            Some(SidecarLsSnapshot {
                schema_version: 1,
                pid: 1234,
                started_at_ms: now_ms,
                ls_connected: false,
                antigravity_subscription: None,
                antigravity_subscription_state: None,
                opencode_go_usage: Some(OpenCodeGoUsageSnapshot {
                    usage: Some(OpenCodeGoUsage {
                        rolling: Some(OpenCodeGoUsageWindow {
                            status: "ok".to_string(),
                            percent: 25,
                            resets_at: None,
                        }),
                        weekly: None,
                        monthly: None,
                    }),
                    observed_at_utc: Some(now_s),
                    stale: false,
                    last_failed: false,
                }),
            })
        })
    });

    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(Arc::new(MemoryAuthStore::new())),
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            sidecar_snapshot_fetcher: Some(fetcher),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    let status = fetch_provider_status_json(
        &app,
        TEST_BRIDGE_TOKEN,
        Some("include_unconfigured=true"),
        None,
    )
    .await;

    let providers = status["providers"].as_object().expect("providers map");
    assert_eq!(providers.len(), 7);
    for name in [
        "antigravity",
        "openai-codex",
        "opencode-go",
        "openrouter",
        "ollama",
        "ollama-local",
        "gemini",
    ] {
        let entry = &providers[name];
        assert_eq!(entry["ready"], false, "{name} ready");
        assert_eq!(entry["quota_source"], "unavailable", "{name} quota_source");
        assert_eq!(entry["stale"], false, "{name} stale");
    }
    assert!(providers["opencode-go"].get("w5h_pct").is_none());
}

#[tokio::test]
async fn failed_empty_sidecar_ocgo_snapshot_does_not_overwrite_fresh_proxy_snapshot() {
    let now_ms = crate::bridge::status::current_epoch_ms();
    let now_s = now_ms / 1_000;

    let auth_store = Arc::new(MemoryAuthStore::new());
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse("sk-ocgo-merge-test").unwrap())
        .unwrap();

    let proxy_cache = Arc::new(OpenCodeGoUsageCache::new());
    proxy_cache.record_success(OpenCodeGoUsage {
        rolling: Some(OpenCodeGoUsageWindow {
            status: "ok".to_string(),
            percent: 20,
            resets_at: None,
        }),
        weekly: Some(OpenCodeGoUsageWindow {
            status: "ok".to_string(),
            percent: 40,
            resets_at: None,
        }),
        monthly: None,
    });

    // Sidecar reports a newer observed_at_utc, but last_failed=true and usage=None.
    let fetcher: SidecarSnapshotFetcher = Arc::new(move |_| {
        Box::pin(async move {
            Some(SidecarLsSnapshot {
                schema_version: 1,
                pid: 4321,
                started_at_ms: now_ms,
                ls_connected: true,
                antigravity_subscription: None,
                antigravity_subscription_state: None,
                opencode_go_usage: Some(OpenCodeGoUsageSnapshot {
                    usage: None,
                    observed_at_utc: Some(now_s + 120),
                    stale: true,
                    last_failed: true,
                }),
            })
        })
    });

    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(auth_store),
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            sidecar_snapshot_fetcher: Some(fetcher),
            opencode_go_usage_cache: Some(proxy_cache),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    let status = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    let ocgo = &status["providers"]["opencode-go"];
    assert_eq!(ocgo["ready"], true);
    assert_eq!(ocgo["quota_source"], "polled");
    assert_eq!(ocgo["w5h_pct"], 80);
    assert_eq!(ocgo["weekly_pct"], 60);
    assert!(ocgo["error"].is_null());
}

#[test]
fn status_builders_map_error_labels_and_quota_exhaustion() {
    let now_ms = 1_800_000_000_000u64;
    let now_s = now_ms / 1_000;

    // 1. Wire error labels table.
    let stats_cases: &[(u16, Option<u64>, bool, &str)] = &[
        (401, None, false, "auth_failed"),
        (403, None, false, "auth_failed"),
        (429, Some(60_000), false, "rate_limited"),
        (500, None, true, "unreachable"),
        (503, None, true, "unreachable"),
    ];
    for &(http_status, retry_after_ms, expected_ready, expected_err) in stats_cases {
        let stats = crate::ProxyStats::new();
        stats.record_provider_error_at(
            TelemetryProvider::Gemini,
            http_status,
            retry_after_ms,
            now_ms,
        );
        let err_snap = stats.provider_error_snapshot_at(TelemetryProvider::Gemini, now_ms);
        let entry = build_gemini_status(true, &err_snap);
        assert_eq!(
            entry.ready, expected_ready,
            "http_status={http_status} ready"
        );
        assert_eq!(
            entry.error.as_deref(),
            Some(expected_err),
            "http_status={http_status} error label"
        );
    }

    // OpenCode Go last_failed && usage.is_some() emits "stale_cache".
    let ocgo_snap = OpenCodeGoUsageSnapshot {
        usage: Some(OpenCodeGoUsage {
            rolling: Some(OpenCodeGoUsageWindow {
                status: "ok".to_string(),
                percent: 15,
                resets_at: None,
            }),
            weekly: None,
            monthly: None,
        }),
        observed_at_utc: Some(now_s.saturating_sub(30)),
        stale: true,
        last_failed: true,
    };
    let ocgo_entry = build_opencode_go_status(
        true,
        Some(&ocgo_snap),
        &ProviderErrorSnapshot::default(),
        now_s,
    );
    assert!(ocgo_entry.ready);
    assert!(ocgo_entry.stale);
    assert_eq!(ocgo_entry.error.as_deref(), Some("stale_cache"));

    // 2. OpenRouter quota exhaustion (<= 0.0 -> ready: false).
    for &(remaining_usd, expected_ready) in &[(0.0, false), (-1.5, false), (0.01, true)] {
        let rec = OpenRouterKeyStatusRecord {
            limit_remaining_usd: Some(remaining_usd),
            fetched_at_ms: now_ms,
            ..Default::default()
        };
        let entry = build_openrouter_status(
            true,
            false,
            false,
            Some(&rec),
            None,
            &ProviderErrorSnapshot::default(),
            now_ms,
        );
        assert_eq!(
            entry.ready, expected_ready,
            "openrouter remaining={remaining_usd}"
        );
    }

    // 3. Ollama Cloud quota exhaustion variants (<= 0.0 -> ready: false).
    let ollama_cases: &[(OllamaBalanceSnapshot, bool, &str)] = &[
        (
            OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 0.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                purchased_balance_usd: None,
                ..Default::default()
            },
            false,
            "included exhausted without purchased",
        ),
        (
            OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 0.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                purchased_balance_usd: Some(0.0),
                ..Default::default()
            },
            false,
            "included and purchased exhausted",
        ),
        (
            OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 0.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                purchased_balance_usd: Some(5.0),
                ..Default::default()
            },
            true,
            "included exhausted but purchased remains",
        ),
        (
            OllamaBalanceSnapshot {
                included: None,
                purchased_balance_usd: Some(0.0),
                ..Default::default()
            },
            false,
            "purchased-only exhausted",
        ),
        (
            OllamaBalanceSnapshot {
                included: None,
                purchased_balance_usd: None,
                session: Some(OllamaLegacyQuotaWindow {
                    remaining_percent: 0.0,
                    resets_at: None,
                }),
                ..Default::default()
            },
            false,
            "legacy session window exhausted",
        ),
    ];
    for (snap, expected_ready, label) in ollama_cases {
        let rec = OllamaQuotaRecord {
            snapshot: Some(snap.clone()),
            fetched_at_ms: Some(now_ms),
            next_allowed_poll_at_ms: now_ms + 60_000,
            last_error: None,
            last_attempt_at_ms: Some(now_ms),
        };
        let entry =
            build_ollama_status(true, Some(&rec), &ProviderErrorSnapshot::default(), now_ms);
        assert_eq!(entry.ready, *expected_ready, "ollama case: {label}");
    }
}

#[test]
fn parse_rfc3339_utc_secs_handles_leap_offset_pre_epoch_and_invalid() {
    let cases: &[(&str, Option<u64>)] = &[
        ("2024-02-29T23:59:59Z", Some(1_709_251_199)),
        ("2026-01-01T05:30:00+05:30", Some(1_767_225_600)),
        ("1969-12-31T23:59:59Z", None),
        ("not-a-timestamp", None),
    ];
    for &(raw, expected) in cases {
        let snap = OpenCodeGoUsageSnapshot {
            usage: Some(OpenCodeGoUsage {
                rolling: Some(OpenCodeGoUsageWindow {
                    status: "ok".to_string(),
                    percent: 10,
                    resets_at: Some(raw.to_string()),
                }),
                weekly: None,
                monthly: None,
            }),
            observed_at_utc: Some(1_800_000_000),
            stale: false,
            last_failed: false,
        };
        let entry = build_opencode_go_status(
            true,
            Some(&snap),
            &ProviderErrorSnapshot::default(),
            1_800_000_000,
        );
        assert_eq!(entry.resets_5h_utc, expected, "raw={raw}");
    }
}

#[tokio::test]
async fn sidecar_snapshot_cache_reuses_within_ttl_and_invalidates_on_ls_address_change() {
    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let fetch_calls_c = Arc::clone(&fetch_calls);
    let fetcher: SidecarSnapshotFetcher = Arc::new(move |_| {
        fetch_calls_c.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Some(SidecarLsSnapshot {
                schema_version: 1,
                pid: 100,
                started_at_ms: 1_000,
                ls_connected: true,
                antigravity_subscription: None,
                antigravity_subscription_state: None,
                opencode_go_usage: None,
            })
        })
    });

    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            sidecar_snapshot_fetcher: Some(fetcher),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    let _ =
        fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, Some("127.0.0.1:50001")).await;
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 1);

    // Same X-Agyc-Client-Ls-Address within 2s TTL reuses cached snapshot.
    let _ =
        fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, Some("127.0.0.1:50001")).await;
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 1);

    // Different X-Agyc-Client-Ls-Address invalidates cached snapshot and re-fetches.
    let _ =
        fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, Some("127.0.0.1:50002")).await;
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 2);

    // Clearing X-Agyc-Client-Ls-Address also invalidates and re-fetches.
    let _ = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    assert_eq!(fetch_calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn bridge_ls_address_validation_cooldowns_and_payload_limit() {
    let captured_ls_addrs = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let captured_ls_c = Arc::clone(&captured_ls_addrs);
    let oversized_sub = Arc::new(Mutex::new(false));
    let oversized_sub_c = Arc::clone(&oversized_sub);
    let fetcher: SidecarSnapshotFetcher = Arc::new(move |ls_addr: Option<&str>| {
        captured_ls_c
            .lock()
            .unwrap()
            .push(ls_addr.map(str::to_string));
        let large = *oversized_sub_c.lock().unwrap();
        Box::pin(async move {
            if !large {
                return None;
            }
            let groups = (0..120)
                .map(|i| AntigravityQuotaGroup {
                    display_name: format!("Group-{i:03}-{}", "x".repeat(120)),
                    buckets: vec![AntigravityQuotaBucket {
                        window: "5h".to_string(),
                        remaining_fraction: 0.9,
                        resets_at_ms: Some(1_800_000_000_000),
                        disabled: false,
                    }],
                })
                .collect();
            Some(SidecarLsSnapshot {
                schema_version: 1,
                pid: 99,
                started_at_ms: 1_000,
                ls_connected: true,
                antigravity_subscription: Some(RedactedAntigravitySubscription {
                    tier_name: "Pro".to_string(),
                    groups,
                }),
                antigravity_subscription_state: Some(AntigravitySubscriptionState::Ready),
                opencode_go_usage: None,
            })
        })
    });

    let auth_store = Arc::new(MemoryAuthStore::new());
    auth_store
        .save_gemini(&GeminiCredentials::new(
            companion_core::ApiKey::parse_strict("AIzaFakeSecretKeyForBridgeTest").unwrap(),
        ))
        .unwrap();

    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(auth_store),
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            sidecar_snapshot_fetcher: Some(fetcher),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state.clone());

    // 1. X-Agyc-Client-Ls-Address normalization and fail-closed stripping.
    let ls_cases: &[(&[&str], Option<&str>)] = &[
        (&["127.0.0.1:50123"], Some("127.0.0.1:50123")),
        (&["[::1]:50124"], Some("[::1]:50124")),
        (&["localhost:50125"], Some("localhost:50125")),
        (&[" 127.0.0.1:50126 "], Some("127.0.0.1:50126")),
        (&["10.0.0.1:50127"], None),
        (&["https://evil.example:443"], None),
        (&["not-an-endpoint"], None),
        (&[""], None),
        (&["127.0.0.1:50128", "127.0.0.1:50129"], None),
    ];
    for (idx, (hdr_values, expected)) in ls_cases.iter().enumerate() {
        let mut builder = Request::builder()
            .method("GET")
            .uri("/_bridge/v1/provider-status")
            .header(header::AUTHORIZATION, format!("Bearer {TEST_BRIDGE_TOKEN}"));
        for val in *hdr_values {
            builder = builder.header(HEADER_CLIENT_LS_ADDRESS, *val);
        }
        let resp = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "case #{idx} ({hdr_values:?})"
        );
        assert_security_headers(resp.headers());
        // Check captured address when cache wasn't reused (first or changed ls_addr).
        if expected.is_some() {
            assert_eq!(
                captured_ls_addrs.lock().unwrap().last().unwrap().as_deref(),
                *expected,
                "case #{idx} ({hdr_values:?})"
            );
        } else {
            // Note: consecutive None values reuse the 2s cache; first None clears any prior Some.
            assert_eq!(
                captured_ls_addrs.lock().unwrap().last().unwrap().as_deref(),
                None,
                "case #{idx} ({hdr_values:?})"
            );
        }
    }

    // 2. 429 and 5xx cooldowns recorded on ProxyStats surface in GET /_bridge/v1/provider-status.
    let now_ms = crate::bridge::status::current_epoch_ms();
    state
        .stats()
        .record_provider_error_at(TelemetryProvider::Gemini, 429, Some(30_000), now_ms);
    let status_429 = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    assert_eq!(status_429["providers"]["gemini"]["ready"], false);
    assert_eq!(status_429["providers"]["gemini"]["error"], "rate_limited");
    assert!(
        status_429["providers"]["gemini"]["cooldown_until_utc"]
            .as_u64()
            .is_some()
    );

    let state_503 = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: {
                let store = Arc::new(MemoryAuthStore::new());
                store
                    .save_gemini(&GeminiCredentials::new(
                        companion_core::ApiKey::parse_strict("AIzaFakeSecretKeyForBridgeTest")
                            .unwrap(),
                    ))
                    .unwrap();
                Some(store)
            },
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    state_503
        .stats()
        .record_provider_error_at(TelemetryProvider::Gemini, 503, None, now_ms);
    let app_503 = build_router(state_503);
    let status_503 = fetch_provider_status_json(&app_503, TEST_BRIDGE_TOKEN, None, None).await;
    assert_eq!(status_503["providers"]["gemini"]["ready"], true);
    assert_eq!(status_503["providers"]["gemini"]["error"], "unreachable");

    // 3. Outbound payload exceeding MAX_MCP_TOOL_PAYLOAD_BYTES (16 KiB) -> 500 + security headers.
    *oversized_sub.lock().unwrap() = true;
    // Use a distinct valid ls_addr to bypass the 2s snapshot cache.
    let over_payload_resp = app
        .oneshot(get_provider_status_req(
            None,
            Some(TEST_BRIDGE_TOKEN),
            Some("127.0.0.1:50199"),
        ))
        .await
        .unwrap();
    assert_eq!(
        over_payload_resp.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_security_headers(over_payload_resp.headers());
}

#[test]
fn build_ollama_and_openrouter_status_mark_stale_when_last_error_present() {
    let now_ms = 1_790_000_000_000;
    let empty_err = ProviderErrorSnapshot::default();

    let ollama_ok = OllamaQuotaRecord {
        snapshot: Some(OllamaBalanceSnapshot {
            included: Some(OllamaIncludedUsdBalance {
                balance_usd: 15.0,
                allowance_usd: 20.0,
                period_from: None,
                period_until: None,
            }),
            purchased_balance_usd: None,
            session: None,
            weekly: None,
            plan_tier: Some("pro".to_string()),
        }),
        fetched_at_ms: Some(now_ms - 1_000),
        next_allowed_poll_at_ms: now_ms + 60_000,
        last_error: Some("timeout".to_string()),
        last_attempt_at_ms: Some(now_ms - 500),
    };
    let ollama_entry = build_ollama_status(true, Some(&ollama_ok), &empty_err, now_ms);
    assert!(
        ollama_entry.stale,
        "fresh fetched_at_ms with last_error must mark Ollama stale"
    );

    let or_record = OpenRouterKeyStatusRecord {
        label: None,
        limit_usd: Some(20.0),
        limit_remaining_usd: Some(10.0),
        limit_reset: None,
        include_byok_in_limit: false,
        usage_usd: 10.0,
        usage_daily_usd: 1.0,
        usage_weekly_usd: 5.0,
        usage_monthly_usd: 10.0,
        byok_usage_usd: 0.0,
        byok_usage_daily_usd: 0.0,
        byok_usage_weekly_usd: 0.0,
        byok_usage_monthly_usd: 0.0,
        is_free_tier: false,
        rate_limit_requests: None,
        rate_limit_interval: None,
        free_model_daily_requests: None,
        fetched_at_ms: now_ms - 1_000,
        next_allowed_poll_at_ms: now_ms + 60_000,
        last_error: Some("503 upstream".to_string()),
    };
    let or_entry = build_openrouter_status(
        true,
        false,
        true,
        Some(&or_record),
        Some(now_ms - 1_000),
        &empty_err,
        now_ms,
    );
    assert!(
        or_entry.stale,
        "fresh fetched_at_ms with last_error must mark OpenRouter stale"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_collect_isolates_slow_codex_db_from_ollama_and_openrouter() {
    use companion_core::{
        AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, CodexSignInBinding,
        OllamaCredentials, OpenRouterCredentials, SecretString,
    };

    let now_ms = crate::bridge::status::current_epoch_ms();
    let auth_store = Arc::new(MemoryAuthStore::new());
    let binding = CodexSignInBinding::new_random();
    auth_store
        .save_codex(&CodexCredentials {
            schema_version: AUTH_SCHEMA_VERSION,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new("tok"),
            refresh_token: SecretString::new("ref"),
            id_token: None,
            account_id: "acct".to_string(),
            expires_at_ms: 4_102_444_800_000,
            plan_type: Some("pro".to_string()),
            email_hint: None,
            last_refresh_utc: "2025-05-15T12:00:00Z".to_string(),
            quota_binding: Some(binding),
        })
        .unwrap();
    auth_store
        .save_ollama(&OllamaCredentials::parse("ol_bridge_iso_1234").unwrap())
        .unwrap();
    auth_store
        .save_openrouter(&OpenRouterCredentials::new(SecretString::new(
            "sk-or-v1-bridge-iso-1234",
        )))
        .unwrap();

    // Codex DB blocks longer than SUBFETCH_TIMEOUT (1s); Ollama & OpenRouter must still populate!
    let slow_codex: CodexQuotaLoader = Arc::new(|_| {
        std::thread::sleep(Duration::from_millis(1_300));
        None
    });
    let fast_ollama: OllamaQuotaLoader = Arc::new(move || {
        Some(OllamaQuotaRecord {
            snapshot: Some(OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 12.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                purchased_balance_usd: None,
                session: None,
                weekly: None,
                plan_tier: Some("pro".to_string()),
            }),
            fetched_at_ms: Some(now_ms),
            next_allowed_poll_at_ms: now_ms + 60_000,
            last_error: None,
            last_attempt_at_ms: Some(now_ms),
        })
    });
    let fast_or: OpenRouterKeyStatusLoader = Arc::new(move || {
        Some(OpenRouterKeyStatusRecord {
            label: None,
            limit_usd: Some(50.0),
            limit_remaining_usd: Some(40.0),
            limit_reset: None,
            include_byok_in_limit: false,
            usage_usd: 10.0,
            usage_daily_usd: 1.0,
            usage_weekly_usd: 4.0,
            usage_monthly_usd: 10.0,
            byok_usage_usd: 0.0,
            byok_usage_daily_usd: 0.0,
            byok_usage_weekly_usd: 0.0,
            byok_usage_monthly_usd: 0.0,
            is_free_tier: false,
            rate_limit_requests: None,
            rate_limit_interval: None,
            free_model_daily_requests: None,
            fetched_at_ms: now_ms,
            next_allowed_poll_at_ms: now_ms + 60_000,
            last_error: None,
        })
    });

    let state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            auth_store: Some(auth_store),
            env_fallback: false,
            mcp_bridge_token: Some(TEST_BRIDGE_TOKEN.to_string()),
            codex_quota_loader: Some(slow_codex),
            ollama_quota_loader: Some(fast_ollama),
            openrouter_key_status_loader: Some(fast_or),
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);
    let json = fetch_provider_status_json(&app, TEST_BRIDGE_TOKEN, None, None).await;
    assert_eq!(json["providers"]["ollama"]["included_remaining_usd"], 12.0);
    assert_eq!(json["providers"]["openrouter"]["limit_remaining_usd"], 40.0);
    assert_eq!(
        json["providers"]["openai-codex"]["quota_source"],
        "unavailable"
    );
}
