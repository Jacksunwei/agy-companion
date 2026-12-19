use super::*;
use std::time::Duration;

#[tokio::test]
async fn sidecar_ui_serves_html_and_enforces_token_on_api() {
    let tmp = TempDir::new().expect("tmp");
    let ui = isolated_ui_server(&tmp);
    let router = build_sidecar_ui_router(ui, Some("secret-token-123".to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // GET / is readable without token (Antigravity readiness probe) and sets strict CSP.
    let root_resp = client
        .get(format!("http://{addr}/"))
        .send()
        .await
        .expect("get /");
    assert_eq!(root_resp.status(), StatusCode::OK);
    assert!(
        root_resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .is_some()
    );
    let html = root_resp.text().await.expect("html");
    assert!(html.contains("Antigravity Companion"));

    // POST /_api/get_settings without token -> 401.
    let unauth = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("unauth");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // POST /_api/get_settings with valid token but non-JSON Content-Type -> 415.
    let wrong_ct = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, "secret-token-123")
        .header(header::CONTENT_TYPE, "text/plain")
        .body("{}")
        .send()
        .await
        .expect("wrong_ct");
    assert_eq!(wrong_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // POST /_api/get_settings with valid token + JSON Content-Type -> 200 redacted SettingsSnapshot.
    let authed = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, "secret-token-123")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"conversation_id":"conv-test-123456"}"#)
        .send()
        .await
        .expect("authed");
    assert_eq!(authed.status(), StatusCode::OK);
    let json: serde_json::Value = authed.json().await.expect("json");
    assert!(json.get("config").is_some());
    assert!(json.get("proxy").is_some());
    assert!(json.get("account_plan").is_some());
    assert!(
        json.get("antigravity_subscription").is_none(),
        "standalone / no-LS sidecar must omit antigravity_subscription"
    );
    assert!(
        json.get("antigravity_subscription_state").is_none(),
        "standalone / no-LS sidecar must omit antigravity_subscription_state"
    );

    // POST /_api/save_settings persists nested config and API key (in AuthStore) without leaking plaintext.
    let save_ok = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, "secret-token-123")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"conversation_id":"conv-test-123456","providers":{"gemini":{"api_key":{"set":"AIzaSySidecarSaveTest1234"},"default_model":"gemini-4-neon"}}}"#)
        .send()
        .await
        .expect("save_ok");
    assert_eq!(save_ok.status(), StatusCode::OK);
    let saved_raw = save_ok.text().await.expect("saved text");
    assert!(
        !saved_raw.contains("AIzaSySidecarSaveTest1234"),
        "save_settings response must never leak plaintext API key"
    );
    let saved: serde_json::Value = serde_json::from_str(&saved_raw).expect("saved json");
    assert_eq!(
        saved["config"]["providers"]["gemini"]["default_model"].as_str(),
        Some("gemini-4-neon")
    );
    assert_eq!(
        saved["config"]["providers"]["gemini"]["api_key_configured"].as_bool(),
        Some(true)
    );
    assert_eq!(
        saved["config"]["providers"]["gemini"]["api_key_hint"].as_str(),
        Some("AIza...1234")
    );
    let cfg_path = tmp.path().join("config.json");
    let cfg_disk = std::fs::read_to_string(&cfg_path).expect("read config.json");
    assert!(
        !cfg_disk.contains("AIzaSySidecarSaveTest1234") && !cfg_disk.contains("api_key"),
        "config.json must not store plaintext API key"
    );
    let auth_store = companion_core::FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let stored_key = companion_core::AuthStore::load_gemini(&auth_store)
        .expect("load gemini auth")
        .expect("persisted creds");
    assert_eq!(stored_key.api_key.expose(), "AIzaSySidecarSaveTest1234");

    let save_unknown = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, "secret-token-123")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"unexpected_field":true}"#)
        .send()
        .await
        .expect("save_unknown");
    assert_eq!(save_unknown.status(), StatusCode::BAD_REQUEST);

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_overlays_ls_stats_preserving_proxy_cloudcode_and_rss_and_fails_open() {
    use companion_core::{
        CloudCodeStatsSnapshot, Config, CsrfToken, HealthResponse, LsEndpoint, SqliteUsageSink,
        StatsSnapshot, UsageStatsSnapshot,
    };
    use companion_providers::LsClient;
    use std::num::NonZeroU16;

    // 1. Mock proxy serving /health and /api/stats with cloudcode + proxy_rss_bytes.
    let mock_proxy_router = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(HealthResponse::ok(env!("CARGO_PKG_VERSION"))) }),
        )
        .route(
            "/api/stats",
            get(|| async {
                axum::Json(StatsSnapshot {
                    usage: UsageStatsSnapshot {
                        requests: 99,
                        prompt_tokens: 999,
                        ..Default::default()
                    },
                    cloudcode: CloudCodeStatsSnapshot {
                        mode: "auto".to_string(),
                        resolved_upstream: Some("https://cloudcode-pa.googleapis.com".to_string()),
                        last_catalog_refresh_at_ms: Some(1_700_000_000_000),
                        last_catalog_included_proxy_models: Some(true),
                    },
                    proxy_rss_bytes: Some(16_777_216),
                    max_context_tokens: None,
                    recent_calls: Vec::new(),
                    by_model: Vec::new(),
                })
            }),
        );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_port = proxy_listener.local_addr().expect("proxy addr").port();
    let proxy_srv = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, mock_proxy_router).await;
    });

    // 2. Mock LS serving model catalog + 1 Vertex Claude step for conv-overlay-01.
    let mock_ls_router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [{
                        "label": "Claude Opus 5.5 (High)",
                        "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                        "provider": "MODEL_PROVIDER_ANTHROPIC",
                        "modelId": "claude-opus-5-5-high"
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
                                "inputTokens": "500",
                                "cacheReadTokens": "1500",
                                "outputTokens": "120",
                                "responseOutputTokens": "100",
                                "thinkingOutputTokens": "20",
                                "apiProvider": "API_PROVIDER_ANTHROPIC_VERTEX",
                                "responseHeader": { "sessionID": "sess-1" }
                            }
                        }
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeTrajectoryGeneratorMetadata",
            post(|| async {
                axum::Json(serde_json::json!({
                    "generatorMetadata": [{
                        "chatModel": {
                            "chatStartMetadata": {
                                "contextWindowMetadata": {
                                    "maxContextTokens": "512000"
                                }
                            }
                        }
                    }]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/JetboxSubscribeToSummaries",
            post(|| async {
                let mut resp = Response::new(Body::from(vec![0u8, 0, 0, 0, 2, b'{', b'}']));
                *resp.status_mut() = StatusCode::OK;
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/connect+json"),
                );
                resp
            }),
        );
    let ls_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ls");
    let ls_port = ls_listener.local_addr().expect("ls addr").port();
    let ls_srv = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, mock_ls_router).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    cfg.proxy.port = NonZeroU16::new(proxy_port).expect("non-zero");
    cfg.save_secure(&cfg_path).expect("save cfg");

    let ui = isolated_ui_server(&tmp);
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
        CsrfToken::parse("csrf-sidecar-overlay-test-1234").expect("csrf"),
    )
    .expect("ls client");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let handle = crate::ls_collector::spawn_ls_collector(
        ls_client,
        sink,
        crate::ls_collector::LsCollectorConfig::default(),
        shutdown_rx,
    );

    let router = build_sidecar_ui_router_with_ls(ui, Some("tok-overlay".to_string()), Some(handle));
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let ui_addr = ui_listener.local_addr().expect("ui addr");
    let ui_srv = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, router).await;
    });

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let resp = client
        .post(format!("http://{ui_addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, "tok-overlay")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"conversation_id":"conv-overlay-01"}"#)
        .send()
        .await
        .expect("get_settings");
    assert_eq!(resp.status(), StatusCode::OK);
    let snap: SettingsSnapshot = resp.json().await.expect("snapshot");
    assert!(snap.ls_telemetry_active);
    assert_eq!(snap.last_catalog_refresh_at_ms, Some(1_700_000_000_000));
    let stats = snap.stats.expect("overlaid stats");
    assert_eq!(stats.usage.requests, 1);
    assert_eq!(stats.usage.prompt_tokens, 2000);
    assert_eq!(stats.usage.cached_tokens, 1500);
    // Preserved :24141 proxy cloudcode & proxy_rss_bytes, plus LS max_context_tokens!
    assert_eq!(stats.proxy_rss_bytes, Some(16_777_216));
    assert_eq!(stats.max_context_tokens, Some(512_000));
    assert_eq!(
        stats.cloudcode.resolved_upstream.as_deref(),
        Some("https://cloudcode-pa.googleapis.com")
    );

    let _ = shutdown_tx.send(true);
    ui_srv.abort();
    ls_srv.abort();
    proxy_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_overlays_antigravity_subscription_without_blocking_on_ls() {
    use companion_core::{CsrfToken, LsEndpoint, SqliteUsageSink};
    use companion_providers::LsClient;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct Harness {
        ui_addr: SocketAddr,
        http: reqwest::Client,
        hits: Arc<AtomicUsize>,
        release: Arc<tokio::sync::Notify>,
        _tmp: TempDir,
        _shutdown: tokio::sync::watch::Sender<bool>,
        servers: Vec<tokio::task::JoinHandle<()>>,
    }

    impl Harness {
        async fn start(quota_status: StatusCode) -> Self {
            let hits = Arc::new(AtomicUsize::new(0));
            let release = Arc::new(tokio::sync::Notify::new());
            let (status_hits, quota_hits) = (Arc::clone(&hits), Arc::clone(&hits));
            let quota_release = Arc::clone(&release);
            let mock_ls_router = Router::new()
                .route(
                    "/exa.language_server_pb.LanguageServerService/GetUserStatus",
                    post(move || {
                        status_hits.fetch_add(1, Ordering::SeqCst);
                        async {
                            axum::Json(serde_json::json!({"userStatus": {
                                "email": "user@example.com",
                                "userTier": {"id": "g1-pro-tier", "name": "Google AI Pro"}
                            }}))
                        }
                    }),
                )
                .route(
                    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary",
                    post(move || {
                        quota_hits.fetch_add(1, Ordering::SeqCst);
                        let release = Arc::clone(&quota_release);
                        async move {
                            release.notified().await;
                            (
                                quota_status,
                                axum::Json(serde_json::json!({"response": {"groups": [{
                                    "displayName": "Gemini Models",
                                    "buckets": [{"window": "weekly", "resetTime": "2025-12-03T07:02:57Z"}]
                                }]}})),
                            )
                        }
                    }),
                );
            let ls_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ls");
            let ls_port = ls_listener.local_addr().expect("ls addr").port();
            let ls_srv = tokio::spawn(async move {
                let _ = axum::serve(ls_listener, mock_ls_router).await;
            });
            tokio::task::yield_now().await;

            let tmp = TempDir::new().expect("tmp");
            let ui = isolated_ui_server(&tmp);
            let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
            let ls_client = LsClient::new(
                LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
                CsrfToken::parse("csrf-sidecar-subscription-test-1234").expect("csrf"),
            )
            .expect("ls client");
            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
            let handle = crate::ls_collector::spawn_ls_collector(
                ls_client,
                sink,
                crate::ls_collector::LsCollectorConfig::default(),
                shutdown_rx,
            );
            let router =
                build_sidecar_ui_router_with_ls(ui, Some("tok-sub".to_string()), Some(handle));
            let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
            let ui_addr = ui_listener.local_addr().expect("ui addr");
            let ui_srv = tokio::spawn(async move {
                let _ = axum::serve(ui_listener, router).await;
            });
            let http = reqwest::Client::builder().no_proxy().build().expect("http");
            Self {
                ui_addr,
                http,
                hits,
                release,
                _tmp: tmp,
                _shutdown: shutdown_tx,
                servers: vec![ls_srv, ui_srv],
            }
        }

        async fn subscription(&self) -> (serde_json::Value, serde_json::Value) {
            let resp = tokio::time::timeout(
                Duration::from_secs(5),
                self.http
                    .post(format!("http://{}/_api/get_settings", self.ui_addr))
                    .header(SIDECAR_TOKEN_HEADER, "tok-sub")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body("{}")
                    .send(),
            )
            .await
            .expect("get_settings must not wait on the LS")
            .expect("get_settings");
            assert_eq!(resp.status(), StatusCode::OK);
            let json: serde_json::Value = resp.json().await.expect("snapshot json");
            (
                json.get("antigravity_subscription")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
                json.get("antigravity_subscription_state")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
            )
        }

        async fn wait_for_hits(&self, expected: usize) {
            for _ in 0..100 {
                if self.hits.load(Ordering::SeqCst) >= expected {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("expected {expected} LS hits");
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.servers.iter().for_each(|s| s.abort());
        }
    }

    // Cold + concurrent polls return loading immediately while the quota RPC is held.
    let ok = Harness::start(StatusCode::OK).await;
    let ((first_sub, first_state), (second_sub, second_state)) =
        tokio::join!(ok.subscription(), ok.subscription());
    assert!(first_sub.is_null() && second_sub.is_null());
    assert_eq!(first_state, serde_json::json!("loading"));
    assert_eq!(second_state, serde_json::json!("loading"));
    ok.wait_for_hits(2).await;
    let (mid_sub, mid_state) = ok.subscription().await;
    assert!(mid_sub.is_null(), "still refreshing");
    assert_eq!(mid_state, serde_json::json!("loading"));
    ok.release.notify_one();

    let expected = serde_json::json!({
        "tier_name": "Google AI Pro",
        "email": "user@example.com",
        "groups": [{"display_name": "Gemini Models", "buckets": [
            {"window": "weekly", "remaining_fraction": 0.0,
             "resets_at_ms": 1_764_745_377_000_u64, "disabled": false}]}]
    });
    let mut seen = serde_json::Value::Null;
    let mut seen_state = serde_json::Value::Null;
    for _ in 0..100 {
        (seen, seen_state) = ok.subscription().await;
        if !seen.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(seen, expected);
    assert_eq!(seen_state, serde_json::json!("ready"));
    assert_eq!(ok.hits.load(Ordering::SeqCst), 2, "one refresh per TTL");

    // LS failures leave antigravity_subscription absent, report "unavailable", and cache for TTL.
    let failed = Harness::start(StatusCode::SERVICE_UNAVAILABLE).await;
    let (cold_fail_sub, cold_fail_state) = failed.subscription().await;
    assert!(cold_fail_sub.is_null());
    assert_eq!(cold_fail_state, serde_json::json!("loading"));
    failed.wait_for_hits(2).await;
    failed.release.notify_one();
    let mut failed_state = serde_json::Value::Null;
    for _ in 0..100 {
        let (sub, st) = failed.subscription().await;
        assert!(sub.is_null());
        failed_state = st;
        if failed_state == serde_json::json!("unavailable") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(failed_state, serde_json::json!("unavailable"));
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (sub, st) = failed.subscription().await;
        assert!(sub.is_null());
        assert_eq!(st, serde_json::json!("unavailable"));
    }
    assert_eq!(failed.hits.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_subscription_cache_state_machine_handles_errors_unauth_and_empty_tier() {
    use companion_core::{CsrfToken, LsEndpoint};
    use companion_providers::LsClient;
    use companion_ui::AntigravitySubscriptionState;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Copy)]
    enum MockMode {
        ConsumerOk,
        EmptyGroupsOk,
        Transient503,
        Unauthenticated401,
    }

    let mode = Arc::new(std::sync::Mutex::new(MockMode::ConsumerOk));
    let hits = Arc::new(AtomicUsize::new(0));
    let (status_mode, quota_mode) = (Arc::clone(&mode), Arc::clone(&mode));
    let (status_hits, quota_hits) = (Arc::clone(&hits), Arc::clone(&hits));

    let mock_ls_router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetUserStatus",
            post(move || {
                let m = *status_mode.lock().unwrap();
                status_hits.fetch_add(1, Ordering::SeqCst);
                async move {
                    match m {
                        MockMode::Unauthenticated401 => (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(serde_json::json!({"code": "unauthenticated"})),
                        ),
                        MockMode::Transient503 => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            axum::Json(serde_json::json!({"code": "unavailable"})),
                        ),
                        MockMode::ConsumerOk | MockMode::EmptyGroupsOk => (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({"userStatus": {
                                "email": "user@example.com",
                                "userTier": {"id": "g1-pro-tier", "name": "Google AI Pro"}
                            }})),
                        ),
                    }
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary",
            post(move || {
                let m = *quota_mode.lock().unwrap();
                quota_hits.fetch_add(1, Ordering::SeqCst);
                async move {
                    match m {
                        MockMode::Unauthenticated401 => (
                            StatusCode::UNAUTHORIZED,
                            axum::Json(serde_json::json!({"code": "unauthenticated"})),
                        ),
                        MockMode::Transient503 => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            axum::Json(serde_json::json!({"code": "unavailable"})),
                        ),
                        MockMode::EmptyGroupsOk => (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({"response": {"groups": []}})),
                        ),
                        MockMode::ConsumerOk => (
                            StatusCode::OK,
                            axum::Json(serde_json::json!({"response": {"groups": [{
                                "displayName": "Gemini Models",
                                "buckets": [{"window": "5h", "remainingFraction": 0.75}]
                            }]}})),
                        ),
                    }
                }
            }),
        );

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ls");
    let ls_port = ls_listener.local_addr().expect("ls addr").port();
    let ls_srv = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, mock_ls_router).await;
    });
    tokio::task::yield_now().await;

    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
        CsrfToken::parse("csrf-sub-cache-state-machine-123").expect("csrf"),
    )
    .expect("ls client");

    let ttl = Duration::from_millis(25);
    let error_ttl = Duration::from_millis(25);
    let cache = Arc::new(caches::AntigravitySubscriptionCache::with_ttls(
        ls_client, ttl, error_ttl,
    ));

    async fn poll_until<F>(
        cache: &Arc<caches::AntigravitySubscriptionCache>,
        pred: F,
    ) -> (
        Option<companion_ui::AntigravitySubscription>,
        Option<AntigravitySubscriptionState>,
    )
    where
        F: Fn(
            &(
                Option<companion_ui::AntigravitySubscription>,
                Option<AntigravitySubscriptionState>,
            ),
        ) -> bool,
    {
        for _ in 0..100 {
            let res = cache.get();
            if pred(&res) {
                return res;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cache.get()
    }

    // 1. Cold -> Loading -> Ready.
    let (sub, st) = cache.get();
    assert!(sub.is_none());
    assert_eq!(st, Some(AntigravitySubscriptionState::Loading));
    let (sub, st) = poll_until(&cache, |(s, _)| s.is_some()).await;
    assert_eq!(
        sub.as_ref().map(|s| s.tier_name.as_str()),
        Some("Google AI Pro")
    );
    assert_eq!(st, Some(AntigravitySubscriptionState::Ready));

    // 2. Warm Ready + TTL elapsed -> Transient 503 preserves stale Some(sub) + Ready.
    *mode.lock().unwrap() = MockMode::Transient503;
    tokio::time::sleep(Duration::from_millis(35)).await;
    let hits_before_transient = hits.load(Ordering::SeqCst);
    let (sub, st) = cache.get();
    assert!(sub.is_some());
    assert_eq!(st, Some(AntigravitySubscriptionState::Ready));
    for _ in 0..100 {
        if hits.load(Ordering::SeqCst) >= hits_before_transient + 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(15)).await;
    let (sub, st) = cache.get();
    assert!(
        sub.is_some(),
        "warm transient LS error must preserve cached subscription"
    );
    assert_eq!(st, Some(AntigravitySubscriptionState::Ready));

    // 3. Error TTL elapsed -> Unauthenticated 401 clears cached value -> (None, Some(Unavailable)).
    *mode.lock().unwrap() = MockMode::Unauthenticated401;
    tokio::time::sleep(Duration::from_millis(35)).await;
    let (sub, st) = poll_until(&cache, |(s, st)| {
        s.is_none() && *st == Some(AntigravitySubscriptionState::Unavailable)
    })
    .await;
    assert!(sub.is_none());
    assert_eq!(st, Some(AntigravitySubscriptionState::Unavailable));

    // 4. Error TTL elapsed -> Ok(None) (empty groups / org / signed-out) -> (None, None).
    *mode.lock().unwrap() = MockMode::EmptyGroupsOk;
    tokio::time::sleep(Duration::from_millis(35)).await;
    let (sub, st) = poll_until(&cache, |(s, st)| s.is_none() && st.is_none()).await;
    assert!(sub.is_none());
    assert_eq!(st, None);

    // 5. RefreshResetGuard resets refreshing = false when dropped without completing.
    let guard = cache.arm_refresh_guard_for_test();
    assert!(cache.is_refreshing());
    drop(guard);
    assert!(!cache.is_refreshing());

    // 6. TTL elapsed -> ConsumerOk restores (Some(sub), Some(Ready)).
    *mode.lock().unwrap() = MockMode::ConsumerOk;
    tokio::time::sleep(Duration::from_millis(35)).await;
    let (sub, st) = poll_until(&cache, |(s, _)| s.is_some()).await;
    assert!(sub.is_some());
    assert_eq!(st, Some(AntigravitySubscriptionState::Ready));

    ls_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_codex_oauth_endpoints_and_provider_test_connection() {
    use std::num::NonZeroU16;

    use companion_core::{Config, FileAuthStore};
    use companion_providers::CodexAuthOptions;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");

    fn make_jwt(payload_json: &str) -> String {
        fn b64url(input: &[u8]) -> String {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = String::new();
            for chunk in input.chunks(3) {
                let b0 = chunk[0] as u32;
                let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
                let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
                let triple = (b0 << 16) | (b1 << 8) | b2;
                out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
                out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
                if chunk.len() > 1 {
                    out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
                }
                if chunk.len() > 2 {
                    out.push(TABLE[(triple & 0x3f) as usize] as char);
                }
            }
            out
        }
        format!(
            "{}.{}.sig",
            b64url(br#"{"alg":"RS256","typ":"JWT"}"#),
            b64url(payload_json.as_bytes())
        )
    }

    let access_jwt = make_jwt(
        r#"{"exp":4102444800,"https://api.openai.com/auth":{"chatgpt_account_id":"acct_sidecar_999","chatgpt_plan_type":"plus"},"https://api.openai.com/profile":{"email":"dev@example.com"}}"#,
    );
    let refresh_secret = "rt_sidecar_secret_token";
    let captured_conv_ids: Arc<tokio::sync::Mutex<Vec<String>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let captured_conv_ids_clone = Arc::clone(&captured_conv_ids);
    let access_for_oauth = access_jwt.clone();
    let access_for_responses = access_jwt.clone();

    let mock_router = Router::new()
        .route(
            "/health",
            get(|| async {
                axum::Json(serde_json::json!({
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION"),
                    "protocol_version": 1
                }))
            }),
        )
        .route(
            "/api/stats",
            get(move |query: axum::extract::RawQuery| {
                let convs = Arc::clone(&captured_conv_ids_clone);
                async move {
                    if let Some(q) = query.0 {
                        convs.lock().await.push(q);
                    }
                    axum::Json(serde_json::json!({
                        "usage": {
                            "requests": 0,
                            "prompt_tokens": 0,
                            "cached_tokens": 0,
                            "output_tokens": 0,
                            "reasoning_tokens": 0,
                            "cache_hit_ratio": 0.0
                        },
                        "cloudcode": {
                            "mode": "auto",
                            "resolved_upstream": null,
                            "last_catalog_refresh_at_ms": null,
                            "last_catalog_included_proxy_models": null
                        },
                        "proxy_rss_bytes": null,
                        "recent_calls": [],
                        "by_model": []
                    }))
                }
            }),
        )
        .route(
            "/oauth/token",
            post(move || {
                let access = access_for_oauth.clone();
                async move {
                    axum::Json(serde_json::json!({
                        "access_token": access,
                        "refresh_token": refresh_secret,
                        "expires_in": 3600
                    }))
                }
            }),
        )
        .route(
            "/responses",
            post(move |headers: HeaderMap| {
                let expected = format!("Bearer {access_for_responses}");
                async move {
                    let ok = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        == Some(expected.as_str());
                    if ok {
                        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":4,\"output_tokens\":1}}}\n\n";
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            sse.to_string(),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"error":{"message":"unauthorized"}}"#.to_string(),
                        )
                    }
                }
            }),
        );

    let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_port = mock_listener.local_addr().expect("mock addr").port();
    let mock_server = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router).await;
    });

    let mut cfg = Config::default();
    cfg.proxy.port = NonZeroU16::new(mock_port).expect("non-zero");
    cfg.providers.codex.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&cfg_path).expect("save config");

    let auth_store: Arc<dyn AuthStore> =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("auth store"));
    let codex_auth = Arc::new(
        CodexAuthManager::with_options(
            Arc::clone(&auth_store),
            CodexAuthOptions {
                oauth_issuer: format!("http://127.0.0.1:{mock_port}"),
                callback_bind_port: 0,
                ..CodexAuthOptions::default()
            },
        )
        .expect("codex auth"),
    );

    let opts = UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        integration_options_override: Some(IntegrationOptions {
            shell: None,
            rc_file: Some(tmp.path().join(".zlogin")),
            binary_path: Some(tmp.path().join("agy-companion")),
            data_dir: Some(tmp.path().join("data")),
            follow_rc_symlink: false,
        }),
        hybrid_active_override: Some(true),
        auth_store_override: Some(Arc::clone(&auth_store)),
        codex_auth_override: Some(Arc::clone(&codex_auth)),
        ..UiServerOptions::default()
    };
    let ui = Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"));
    let token = "codex-sidecar-token-456";
    let router = build_sidecar_ui_router(ui, Some(token.to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let addr = listener.local_addr().expect("ui addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // 1. Auth (401), Content-Type (415), and deny_unknown_fields (400) across all 5 endpoints.
    for path in [
        "/_api/start_codex_login",
        "/_api/cancel_codex_login",
        "/_api/complete_codex_login",
        "/_api/disconnect_codex",
        "/_api/test_connection",
    ] {
        let no_tok = client
            .post(format!("http://{addr}{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("no_tok");
        assert_eq!(no_tok.status(), StatusCode::UNAUTHORIZED, "{path} 401");

        let bad_ct = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("bad_ct");
        assert_eq!(
            bad_ct.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{path} 415"
        );

        let unknown = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"unknown_field":1}"#)
            .send()
            .await
            .expect("unknown");
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST, "{path} 400");
    }

    // 2. Empty body and explicit provider on /_api/test_connection work; unauth codex returns ok=false.
    let default_conn = client
        .post(format!("http://{addr}/_api/test_connection"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("")
        .send()
        .await
        .expect("default test_connection");
    assert_eq!(default_conn.status(), StatusCode::OK);
    let default_json: serde_json::Value = default_conn.json().await.expect("default json");
    assert_eq!(default_json["ok"].as_bool(), Some(false));

    let codex_unauth = client
        .post(format!("http://{addr}/_api/test_connection"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"codex"}"#)
        .send()
        .await
        .expect("codex unauth");
    assert_eq!(codex_unauth.status(), StatusCode::OK);
    assert_eq!(
        codex_unauth.json::<serde_json::Value>().await.unwrap()["ok"].as_bool(),
        Some(false)
    );

    // 3. start_codex_login -> cancel_codex_login (with conversation_id forwarding).
    let start1 = client
        .post(format!("http://{addr}/_api/start_codex_login"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("start1");
    assert_eq!(start1.status(), StatusCode::OK);
    let start1_json: serde_json::Value = start1.json().await.expect("start1 json");
    assert_eq!(start1_json["callback_listening"].as_bool(), Some(true));
    assert_eq!(start1_json["manual_fallback"].as_bool(), Some(false));

    let cancel = client
        .post(format!("http://{addr}/_api/cancel_codex_login"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"conversation_id":"conv-cancel-1111"}"#)
        .send()
        .await
        .expect("cancel");
    assert_eq!(cancel.status(), StatusCode::OK);
    let cancel_json: serde_json::Value = cancel.json().await.expect("cancel json");
    assert_eq!(cancel_json["codex_login_pending"].as_bool(), Some(false));

    // 4. start_codex_login -> complete_codex_login (with conversation_id forwarding) -> test_connection(codex) ok.
    let start2 = client
        .post(format!("http://{addr}/_api/start_codex_login"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("start2");
    let start2_json: serde_json::Value = start2.json().await.expect("start2 json");
    let auth_url = start2_json["authorize_url"]
        .as_str()
        .expect("authorize_url");
    let state_param = auth_url
        .split('&')
        .find_map(|kv| kv.strip_prefix("state="))
        .expect("state");

    let complete = client
        .post(format!("http://{addr}/_api/complete_codex_login"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "callback_input": format!("http://localhost:1455/auth/callback?code=sc-code-1&state={state_param}"),
                "conversation_id": "conv-complete-2222"
            })
            .to_string(),
        )
        .send()
        .await
        .expect("complete");
    assert_eq!(complete.status(), StatusCode::OK);
    let complete_raw = complete.text().await.expect("complete text");
    assert!(!complete_raw.contains(&access_jwt));
    assert!(!complete_raw.contains(refresh_secret));
    let complete_json: serde_json::Value =
        serde_json::from_str(&complete_raw).expect("complete json");
    assert_eq!(
        complete_json["config"]["providers"]["codex"]["authenticated"].as_bool(),
        Some(true)
    );
    assert_eq!(
        complete_json["config"]["providers"]["codex"]["plan_type"].as_str(),
        Some("plus")
    );

    let codex_ok = client
        .post(format!("http://{addr}/_api/test_connection"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"codex"}"#)
        .send()
        .await
        .expect("codex ok");
    assert_eq!(codex_ok.status(), StatusCode::OK);
    let codex_ok_json: serde_json::Value = codex_ok.json().await.expect("codex ok json");
    assert_eq!(codex_ok_json["ok"].as_bool(), Some(true));

    // 5. disconnect_codex clears auth/codex.json and forwards conversation_id.
    let disc = client
        .post(format!("http://{addr}/_api/disconnect_codex"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"conversation_id":"conv-disconnect-3333"}"#)
        .send()
        .await
        .expect("disconnect");
    assert_eq!(disc.status(), StatusCode::OK);
    let disc_json: serde_json::Value = disc.json().await.expect("disc json");
    assert_eq!(
        disc_json["config"]["providers"]["codex"]["authenticated"].as_bool(),
        Some(false)
    );

    let queries = captured_conv_ids.lock().await.clone();
    assert!(
        queries.iter().any(|q| q.contains("conv-cancel-1111")),
        "cancel_codex_login must forward conversation_id: {queries:?}"
    );
    assert!(
        queries.iter().any(|q| q.contains("conv-complete-2222")),
        "complete_codex_login must forward conversation_id: {queries:?}"
    );
    assert!(
        queries.iter().any(|q| q.contains("conv-disconnect-3333")),
        "disconnect_codex must forward conversation_id: {queries:?}"
    );

    server.abort();
    mock_server.abort();
}

#[tokio::test]
async fn session_usage_cache_serves_one_read_per_ttl_and_never_invents_totals() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    seed_usage_rows(&usage_dir, SESSION_USAGE_TEST_CONV, 3);
    write_usage_config(&tmp, &usage_dir);
    let ui = isolated_ui_server(&tmp);

    let warm = SessionUsageCache::with_ttl(Arc::clone(&ui), Duration::from_secs(3_600));
    let first = warm.get(SESSION_USAGE_TEST_CONV).await.expect("totals");
    assert_eq!(first.totals.requests, 3);
    assert_eq!(
        first.last_persisted_at_utc.as_deref(),
        Some("2026-05-15T10:00:02Z"),
        "freshness comes from the newest row in the log"
    );

    // Destroy the log: a warm cache still answers, so the panel cannot blink to zero
    // between two polls that straddle a write.
    std::fs::remove_file(usage_dir.join("usage.db")).expect("remove db");
    let cached = warm.get(SESSION_USAGE_TEST_CONV).await.expect("from cache");
    assert_eq!(cached.totals.requests, 3);

    // A cold cache over the now-missing log reports "no calls yet" — a missing log is
    // an empty answer, not an outage — while an unreadable one is `None` (next test).
    let cold = SessionUsageCache::with_ttl(Arc::clone(&ui), Duration::ZERO);
    let no_calls = cold
        .get(SESSION_USAGE_TEST_CONV)
        .await
        .expect("a missing log is still an answer");
    assert_eq!(no_calls.totals.requests, 0);
}

#[tokio::test]
async fn session_usage_cache_maps_a_broken_log_to_unavailable_without_panicking() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage-broken");
    std::fs::create_dir_all(&usage_dir).expect("usage dir");
    std::fs::write(usage_dir.join("usage.db"), b"not a sqlite file").expect("write");
    write_usage_config(&tmp, &usage_dir);
    let ui = isolated_ui_server(&tmp);

    let cache = SessionUsageCache::with_ttl(Arc::clone(&ui), Duration::from_secs(3_600));
    assert!(
        cache.get(SESSION_USAGE_TEST_CONV).await.is_none(),
        "a corrupt log is unavailable, not a zero-call session"
    );
}

#[tokio::test]
async fn overlays_attach_session_usage_only_for_a_scoped_request() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    seed_usage_rows(&usage_dir, SESSION_USAGE_TEST_CONV, 2);
    write_usage_config(&tmp, &usage_dir);
    let ui = isolated_ui_server(&tmp);

    // `ls_collector: None` on purpose: the totals are DB-only, so an inactive or
    // unauthenticated LS must not blank them.
    let state = SidecarUiState {
        ui: Arc::clone(&ui),
        token: None,
        ls_collector: None,
        antigravity_subscription: None,
        ollama_balance: Arc::new(OllamaBalanceCache::new(Arc::clone(&ui))),
        session_usage: Arc::new(SessionUsageCache::new(Arc::clone(&ui))),
        agent_providers_status: Arc::new(AgentProvidersStatusCache::with_ttl_and_env(
            Arc::clone(&ui),
            Duration::from_secs(60),
            Duration::ZERO,
            companion_providers::agents::AgentRuntimeEnv::default(),
        )),
        update_manager: None,
        reopen_manager: None,
        ls_refresh_platform_override: None,
    };

    let mut pre_populated = fixture_settings_snapshot();
    pre_populated.antigravity_subscription_state =
        Some(companion_ui::AntigravitySubscriptionState::Loading);
    let scoped = apply_sidecar_overlays(&state, pre_populated, Some(SESSION_USAGE_TEST_CONV)).await;
    assert!(scoped.antigravity_subscription.is_none());
    assert!(scoped.antigravity_subscription_state.is_none());
    let usage = scoped.session_usage.expect("scoped payload carries totals");
    assert_eq!(usage.totals.requests, 2);
    assert_eq!(
        usage.scope.as_ref().map(|s| s.conversation_id.as_str()),
        Some(SESSION_USAGE_TEST_CONV)
    );

    let unscoped = apply_sidecar_overlays(&state, fixture_settings_snapshot(), None).await;
    assert!(
        unscoped.session_usage.is_none(),
        "an unscoped request must not report some other conversation's totals"
    );
}

#[tokio::test]
async fn a_readable_log_with_no_calls_yields_zero_totals_not_unavailable() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage-empty-scope");
    // A log that exists but has never seen this conversation.
    seed_usage_rows(&usage_dir, "00000000-0000-0000-0000-000000000004", 1);
    write_usage_config(&tmp, &usage_dir);
    let ui = isolated_ui_server(&tmp);
    let cache = SessionUsageCache::new(ui);

    let usage = cache
        .get(SESSION_USAGE_TEST_CONV)
        .await
        .expect("a readable log is an answer, not an outage");
    assert_eq!(usage.totals.requests, 0);
    assert_eq!(usage.scope.as_ref().map(|s| s.conversation_count), Some(0));
}

#[derive(Default)]
struct FakeSidecarReopenState {
    live: std::collections::HashMap<u32, String>,
    killed: Vec<(u32, String)>,
    next_pid: u32,
    main_result: Option<Result<crate::reopen::AntigravityMain, String>>,
}

#[derive(Clone, Default)]
struct FakeSidecarReopenPlatform(Arc<std::sync::Mutex<FakeSidecarReopenState>>);

impl FakeSidecarReopenPlatform {
    fn new_failing(message: &str) -> Self {
        let fake = Self::default();
        {
            let mut s = fake.0.lock().unwrap();
            s.next_pid = 7000;
            s.main_result = Some(Err(message.to_string()));
        }
        fake
    }

    fn set_main(&self, pid: u32) {
        let mut s = self.0.lock().unwrap();
        s.live.insert(pid, format!("main-token-{pid}"));
        s.main_result = Some(Ok(crate::reopen::AntigravityMain {
            pid,
            exe: std::env::temp_dir().join("Antigravity.exe"),
        }));
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeSidecarReopenState> {
        self.0.lock().unwrap()
    }
}

impl crate::reopen::ReopenPlatform for FakeSidecarReopenPlatform {
    fn find_antigravity_main(&self) -> Result<crate::reopen::AntigravityMain, String> {
        self.state()
            .main_result
            .clone()
            .unwrap_or_else(|| Err("Antigravity main process not found.".to_string()))
    }

    fn spawn_helper(
        &self,
        _command_line: &str,
        _cwd: &std::path::Path,
    ) -> Result<crate::reopen::SpawnedHelper, String> {
        let mut s = self.state();
        s.next_pid += 1;
        let pid = s.next_pid;
        let token = format!("token-{pid}");
        s.live.insert(pid, token.clone());
        Ok(crate::reopen::SpawnedHelper {
            pid,
            start_token: Some(token),
        })
    }

    fn process_start_token(&self, pid: u32) -> Option<String> {
        self.state().live.get(&pid).cloned()
    }

    fn kill_process(&self, pid: u32, start_token: &str) {
        let mut s = self.state();
        s.killed.push((pid, start_token.to_string()));
        if s.live.get(&pid).map(String::as_str) == Some(start_token) {
            s.live.remove(&pid);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_reopen_endpoints_enforce_auth_ct_schema_and_unavailable_state() {
    let tmp = TempDir::new().expect("tmp");
    let ui = isolated_ui_server(&tmp);
    let token = "reopen-auth-token";
    let router = build_sidecar_ui_router(ui, Some(token.to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    for path in [
        "/_api/reopen_with_companion",
        "/_api/cancel_reopen_with_companion",
    ] {
        // Missing token -> 401.
        let missing_tok = client
            .post(format!("http://{addr}{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("missing_tok");
        assert_eq!(
            missing_tok.status(),
            StatusCode::UNAUTHORIZED,
            "{path} missing token 401"
        );

        // Invalid token -> 401.
        let bad_tok = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, "wrong-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("bad_tok");
        assert_eq!(
            bad_tok.status(),
            StatusCode::UNAUTHORIZED,
            "{path} bad token 401"
        );

        // Non-JSON Content-Type -> 415.
        let wrong_ct = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("wrong_ct");
        assert_eq!(
            wrong_ct.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{path} 415"
        );

        // Unknown fields (deny_unknown_fields) -> 400 {"ok":false,"error":...}.
        let unknown = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"conversation_id":"conv-1","extra_field":true}"#)
            .send()
            .await
            .expect("unknown");
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST, "{path} 400");
        let unknown_json: serde_json::Value = unknown.json().await.expect("unknown json");
        assert_eq!(unknown_json["ok"], false);
        assert!(unknown_json["error"].as_str().is_some());

        // Malformed JSON -> 400 {"ok":false,"error":...}.
        let malformed = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{bad")
            .send()
            .await
            .expect("malformed");
        assert_eq!(
            malformed.status(),
            StatusCode::BAD_REQUEST,
            "{path} malformed 400"
        );
        let malformed_json: serde_json::Value = malformed.json().await.expect("malformed json");
        assert_eq!(malformed_json["ok"], false);

        // Missing reopen_manager -> 400 {"ok":false,"error": REOPEN_UNSUPPORTED_MESSAGE}.
        let unavailable = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("unavailable");
        assert_eq!(
            unavailable.status(),
            StatusCode::BAD_REQUEST,
            "{path} unavailable 400"
        );
        let unavailable_json: serde_json::Value =
            unavailable.json().await.expect("unavailable json");
        assert_eq!(unavailable_json["ok"], false);
        assert_eq!(
            unavailable_json["error"].as_str(),
            Some(REOPEN_UNSUPPORTED_MESSAGE)
        );
    }

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_reopen_lifecycle_overlays_pending_forwards_conversation_id_and_never_kills_main()
 {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    seed_usage_rows(&usage_dir, SESSION_USAGE_TEST_CONV, 2);
    write_usage_config(&tmp, &usage_dir);
    let ui = isolated_ui_server(&tmp);

    let fake = FakeSidecarReopenPlatform::new_failing(REOPEN_UNSUPPORTED_MESSAGE);
    let reopen_mgr = Arc::new(ReopenManager::with_platform(
        tmp.path(),
        tmp.path().join("config.json"),
        std::env::temp_dir().join("agy-companion.exe"),
        Arc::new(fake.clone()),
    ));

    let token = "reopen-lifecycle-tok";
    let router = build_sidecar_ui_router_with_reopen(
        ui,
        Some(token.to_string()),
        None,
        None,
        Some(reopen_mgr),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // 1. Platform error (non-Windows / missing main) -> 400 {"ok":false,"error":...}.
    let err_resp = client
        .post(format!("http://{addr}/_api/reopen_with_companion"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("platform error");
    assert_eq!(err_resp.status(), StatusCode::BAD_REQUEST);
    let err_json: serde_json::Value = err_resp.json().await.expect("err json");
    assert_eq!(err_json["ok"], false);
    assert_eq!(err_json["error"].as_str(), Some(REOPEN_UNSUPPORTED_MESSAGE));

    // Switch fake platform to a live Antigravity main process.
    let main_pid = 4242;
    fake.set_main(main_pid);

    // 2. Baseline get_settings omits reopen_pending (reads as false).
    let initial_resp = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("initial get_settings");
    assert_eq!(initial_resp.status(), StatusCode::OK);
    let initial_val: serde_json::Value = initial_resp.json().await.expect("initial json");
    assert!(initial_val.get("reopen_pending").is_none());
    let initial_snap: SettingsSnapshot =
        serde_json::from_value(initial_val).expect("initial snapshot");
    assert!(!initial_snap.reopen_pending);

    // 3. POST /_api/reopen_with_companion {} -> 200 with reopen_pending: true.
    let start_resp = client
        .post(format!("http://{addr}/_api/reopen_with_companion"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("start reopen");
    assert_eq!(start_resp.status(), StatusCode::OK);
    let start_val: serde_json::Value = start_resp.json().await.expect("start json");
    assert_eq!(start_val["reopen_pending"].as_bool(), Some(true));
    assert!(start_val.get("session_usage").is_none());

    // 4. Subsequent get_settings + save_settings observe reopen_pending: true and forward conversation_id.
    let poll_resp = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "conversation_id": SESSION_USAGE_TEST_CONV }).to_string())
        .send()
        .await
        .expect("poll get_settings");
    assert_eq!(poll_resp.status(), StatusCode::OK);
    let poll_snap: SettingsSnapshot = poll_resp.json().await.expect("poll snap");
    assert!(poll_snap.reopen_pending);
    assert_eq!(
        poll_snap.session_usage.as_ref().map(|u| u.totals.requests),
        Some(2)
    );

    let save_resp = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"providers":{"gemini":{"default_model":"gemini-4-neon"}}}"#)
        .send()
        .await
        .expect("save_settings while pending");
    assert_eq!(save_resp.status(), StatusCode::OK);
    let save_snap: SettingsSnapshot = save_resp.json().await.expect("save snap");
    assert!(save_snap.reopen_pending);

    // 5. POST /_api/cancel_reopen_with_companion {"conversation_id":...} -> kills only helper, not main.
    let cancel_resp = client
        .post(format!("http://{addr}/_api/cancel_reopen_with_companion"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "conversation_id": SESSION_USAGE_TEST_CONV }).to_string())
        .send()
        .await
        .expect("cancel reopen");
    assert_eq!(cancel_resp.status(), StatusCode::OK);
    let cancel_val: serde_json::Value = cancel_resp.json().await.expect("cancel json");
    assert!(cancel_val.get("reopen_pending").is_none());
    let cancel_snap: SettingsSnapshot =
        serde_json::from_value(cancel_val).expect("cancel snapshot");
    assert!(!cancel_snap.reopen_pending);
    assert_eq!(
        cancel_snap
            .session_usage
            .as_ref()
            .and_then(|u| u.scope.as_ref())
            .map(|s| s.conversation_id.as_str()),
        Some(SESSION_USAGE_TEST_CONV)
    );
    {
        let s = fake.state();
        assert_eq!(s.killed, vec![(7001, "token-7001".to_string())]);
        assert!(
            s.live.contains_key(&main_pid),
            "Antigravity main PID must never be killed"
        );
    }

    // 6. Start again with conversation_id, then cancel with empty body "".
    let start_scoped = client
        .post(format!("http://{addr}/_api/reopen_with_companion"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "conversation_id": SESSION_USAGE_TEST_CONV }).to_string())
        .send()
        .await
        .expect("start scoped");
    assert_eq!(start_scoped.status(), StatusCode::OK);
    let start_scoped_snap: SettingsSnapshot = start_scoped.json().await.expect("scoped snap");
    assert!(start_scoped_snap.reopen_pending);
    assert_eq!(
        start_scoped_snap
            .session_usage
            .as_ref()
            .and_then(|u| u.scope.as_ref())
            .map(|s| s.conversation_id.as_str()),
        Some(SESSION_USAGE_TEST_CONV)
    );

    let cancel_empty = client
        .post(format!("http://{addr}/_api/cancel_reopen_with_companion"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("")
        .send()
        .await
        .expect("cancel empty body");
    assert_eq!(cancel_empty.status(), StatusCode::OK);
    let cancel_empty_snap: SettingsSnapshot = cancel_empty.json().await.expect("cancel empty snap");
    assert!(!cancel_empty_snap.reopen_pending);

    let final_poll = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("final get_settings");
    assert_eq!(final_poll.status(), StatusCode::OK);
    let final_snap: SettingsSnapshot = final_poll.json().await.expect("final snap");
    assert!(!final_snap.reopen_pending);
    assert!(fake.state().live.contains_key(&main_pid));

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_openrouter_routes_enforce_s2_guards_and_serve_catalog_and_key() {
    let mock_or_router = Router::new()
        .route(
            "/models",
            get(|| async {
                axum::Json(serde_json::json!({
                    "data": [
                        {
                            "id": "anthropic/claude-sonnet-4.6",
                            "name": "Anthropic: Claude Sonnet 4.6",
                            "context_length": 200000,
                            "top_provider": { "max_completion_tokens": 32768 },
                            "pricing": {
                                "prompt": "0.000003",
                                "completion": "0.000015",
                                "input_cache_read": "0.0000003"
                            },
                            "supported_parameters": ["reasoning", "tools", "response_format"],
                            "architecture": { "input_modalities": ["text", "image"] }
                        },
                        {
                            "id": "deepseek/deepseek-r1",
                            "name": "DeepSeek: R1",
                            "context_length": 163840,
                            "pricing": {
                                "prompt": "0.00000055",
                                "completion": "0.00000219"
                            },
                            "supported_parameters": ["reasoning"]
                        }
                    ]
                }))
            }),
        )
        .route(
            "/key",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer sk-or-v1-sidecar-test-secret-9999" {
                    return (
                        StatusCode::UNAUTHORIZED,
                        axum::Json(
                            serde_json::json!({ "error": { "code": 401, "message": "bad key" } }),
                        ),
                    );
                }
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({
                        "data": {
                            "label": "sk-or-v1-sidecar",
                            "limit": 50.0,
                            "limit_remaining": 31.4,
                            "limit_reset": "monthly",
                            "include_byok_in_limit": false,
                            "usage": 18.6,
                            "usage_daily": 1.42,
                            "usage_weekly": 6.1,
                            "usage_monthly": 18.6,
                            "byok_usage": 0.85,
                            "byok_usage_daily": 0.2,
                            "byok_usage_weekly": 0.5,
                            "byok_usage_monthly": 0.85,
                            "is_free_tier": false
                        }
                    })),
                )
            }),
        );
    let or_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock openrouter");
    let or_addr = or_listener.local_addr().expect("mock openrouter addr");
    let or_srv = tokio::spawn(async move {
        let _ = axum::serve(or_listener, mock_or_router).await;
    });

    let tmp = TempDir::new().expect("tmp");
    let ui = isolated_ui_server(&tmp);
    let token = "or-sidecar-token-789";
    let router = build_sidecar_ui_router(ui, Some(token.to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    for path in ["/_api/get_openrouter_models", "/_api/get_openrouter_key"] {
        // 1. Missing token -> 401
        let no_token = client
            .post(format!("http://{addr}{path}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("no token");
        assert_eq!(
            no_token.status(),
            StatusCode::UNAUTHORIZED,
            "{path} missing token"
        );

        // 2. Wrong token -> 401
        let bad_token = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, "wrong-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("bad token");
        assert_eq!(
            bad_token.status(),
            StatusCode::UNAUTHORIZED,
            "{path} bad token"
        );

        // 3. Wrong Content-Type -> 415
        let bad_ct = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("bad ct");
        assert_eq!(
            bad_ct.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{path} non-json content-type"
        );

        // 4. GET rejected -> 405
        let get_resp = client
            .get(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .send()
            .await
            .expect("get");
        assert_eq!(
            get_resp.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{path} GET must return 405"
        );

        // 5. Unknown field -> 400 (deny_unknown_fields)
        let unknown = client
            .post(format!("http://{addr}{path}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"unknown_field":true}"#)
            .send()
            .await
            .expect("unknown");
        assert_eq!(
            unknown.status(),
            StatusCode::BAD_REQUEST,
            "{path} unknown field must return 400"
        );
    }

    // 6. Unconfigured get_openrouter_key -> 200 with configured: false.
    let unconfigured_key = client
        .post(format!("http://{addr}/_api/get_openrouter_key"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("unconfigured key");
    assert_eq!(unconfigured_key.status(), StatusCode::OK);
    let unconfigured_json: serde_json::Value =
        unconfigured_key.json().await.expect("unconfigured json");
    assert_eq!(unconfigured_json["configured"].as_bool(), Some(false));
    assert!(unconfigured_json.get("key_status").is_none());

    // 7. Save OpenRouter settings via POST /_api/save_settings without leaking plaintext key.
    let save_resp = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "providers": {
                    "openrouter": {
                        "api_key": { "set": "sk-or-v1-sidecar-test-secret-9999" },
                        "base_url": format!("http://127.0.0.1:{}", or_addr.port()),
                        "enabled_models": ["anthropic/claude-sonnet-4.6"]
                    }
                }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("save openrouter settings");
    assert_eq!(save_resp.status(), StatusCode::OK);
    let save_text = save_resp.text().await.expect("save text");
    assert!(
        !save_text.contains("sk-or-v1-sidecar-test-secret-9999"),
        "save_settings must never echo plaintext OpenRouter API key"
    );
    let save_json: serde_json::Value = serde_json::from_str(&save_text).expect("save json");
    assert_eq!(
        save_json["config"]["providers"]["openrouter"]["api_key_configured"].as_bool(),
        Some(true)
    );

    // 8. POST /_api/get_openrouter_models -> 200 with live filtered catalog + Policy 3 fields.
    let models_resp = client
        .post(format!("http://{addr}/_api/get_openrouter_models"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"query":"claude","scope":"coding","force_refresh":true}"#)
        .send()
        .await
        .expect("get_openrouter_models");
    assert_eq!(models_resp.status(), StatusCode::OK);
    let models_json: serde_json::Value = models_resp.json().await.expect("models json");
    assert_eq!(models_json["total_count"].as_u64(), Some(2));
    assert!(models_json["coding_ready_count"].as_u64().is_some());
    assert!(models_json["zdr_fetched"].as_bool().is_some());
    let filtered = models_json["models"].as_array().expect("models array");
    assert_eq!(filtered.len(), 1);
    assert_eq!(
        filtered[0]["id"].as_str(),
        Some("anthropic/claude-sonnet-4.6")
    );

    // 8b. Toggling zdr_only via POST /_api/save_settings persists and echoes zdr_only: true.
    let zdr_resp = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"providers":{"openrouter":{"zdr_only":true}}}"#)
        .send()
        .await
        .expect("save zdr_only");
    assert_eq!(zdr_resp.status(), StatusCode::OK);
    let zdr_json: serde_json::Value = zdr_resp.json().await.expect("zdr json");
    assert_eq!(
        zdr_json["config"]["providers"]["openrouter"]["zdr_only"].as_bool(),
        Some(true)
    );

    // 9. POST /_api/get_openrouter_key -> 200 with live spend/limit snapshot.
    let key_resp = client
        .post(format!("http://{addr}/_api/get_openrouter_key"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"force_refresh":true}"#)
        .send()
        .await
        .expect("get_openrouter_key");
    assert_eq!(key_resp.status(), StatusCode::OK);
    let key_json: serde_json::Value = key_resp.json().await.expect("key json");
    assert_eq!(key_json["configured"].as_bool(), Some(true));
    assert_eq!(key_json["stale"].as_bool(), Some(false));
    assert_eq!(key_json["key_status"]["limit_usd"].as_f64(), Some(50.0));
    assert_eq!(
        key_json["key_status"]["limit_remaining_usd"].as_f64(),
        Some(31.4)
    );

    // 10. POST /_api/test_connection for OpenRouter -> 200 ok.
    let test_conn = client
        .post(format!("http://{addr}/_api/test_connection"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"openrouter"}"#)
        .send()
        .await
        .expect("test_connection openrouter");
    assert_eq!(test_conn.status(), StatusCode::OK);
    let test_json: serde_json::Value = test_conn.json().await.expect("test json");
    assert_eq!(test_json["ok"].as_bool(), Some(true));

    server.abort();
    or_srv.abort();
}
