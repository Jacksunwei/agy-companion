use super::*;
use companion_core::integration::IntegrationOptions;
use companion_ui::UiHtmlSource;
use tempfile::TempDir;

fn isolated_ui_server(tmp: &TempDir) -> Arc<CompanionUiServer> {
    let cfg_path = tmp.path().join("config.json");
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
        ..UiServerOptions::default()
    };
    Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"))
}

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

        async fn subscription(&self) -> serde_json::Value {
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
            json.get("antigravity_subscription")
                .cloned()
                .unwrap_or(serde_json::Value::Null)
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

    // Cold + concurrent polls return immediately while the quota RPC is held.
    let ok = Harness::start(StatusCode::OK).await;
    let (first, second) = tokio::join!(ok.subscription(), ok.subscription());
    assert!(first.is_null() && second.is_null());
    ok.wait_for_hits(2).await;
    assert!(ok.subscription().await.is_null(), "still refreshing");
    ok.release.notify_one();

    let expected = serde_json::json!({
        "tier_name": "Google AI Pro",
        "email": "user@example.com",
        "groups": [{"display_name": "Gemini Models", "buckets": [
            {"window": "weekly", "remaining_fraction": 0.0,
             "resets_at_ms": 1_764_745_377_000_u64, "disabled": false}]}]
    });
    let mut seen = serde_json::Value::Null;
    for _ in 0..100 {
        seen = ok.subscription().await;
        if !seen.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(seen, expected);
    assert_eq!(ok.hits.load(Ordering::SeqCst), 2, "one refresh per TTL");

    // LS failures leave the field absent and are cached for the TTL as well.
    let failed = Harness::start(StatusCode::SERVICE_UNAVAILABLE).await;
    assert!(failed.subscription().await.is_null());
    failed.wait_for_hits(2).await;
    failed.release.notify_one();
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(failed.subscription().await.is_null());
    }
    assert_eq!(failed.hits.load(Ordering::SeqCst), 2);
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
async fn sidecar_ui_update_endpoints_enforce_auth_ct_deny_unknown_and_drive_lifecycle() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let data_dir = tmp.path().join("data");

    let npm_hits = Arc::new(AtomicUsize::new(0));
    let npm_hits_srv = Arc::clone(&npm_hits);
    let mock_registry = Router::new().route(
        "/latest",
        get(move || {
            let hits = Arc::clone(&npm_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                r#"{"version":"0.9.0"}"#
            }
        }),
    );
    let reg_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind reg");
    let reg_addr = reg_listener.local_addr().expect("reg addr");
    let reg_server = tokio::spawn(async move {
        let _ = axum::serve(reg_listener, mock_registry).await;
    });

    #[cfg(unix)]
    let fake_exe = {
        use std::os::unix::fs::PermissionsExt;
        let p = tmp.path().join("fake-npx");
        std::fs::write(&p, "#!/bin/sh\nsleep 0.1\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        Some(p)
    };
    #[cfg(not(unix))]
    let fake_exe: Option<PathBuf> = None;

    let mut upd_opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir);
    upd_opts.current_version = "0.1.0".to_string();
    upd_opts.npm_registry_url = format!("http://{reg_addr}/latest");
    upd_opts.disabled_by_env = Some(false);
    upd_opts.default_channel_override = Some(InstallChannel::Npx);
    upd_opts.scheduler_config.manual_cooldown = Duration::from_secs(60);
    upd_opts.executable_override = Some(fake_exe.clone());
    let upd_mgr = Arc::new(UpdateManager::new(upd_opts).expect("update manager"));

    let upd_for_snap = Arc::clone(&upd_mgr);
    let ui_opts = UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        probe_timeout: std::time::Duration::from_millis(100),
        integration_options_override: Some(IntegrationOptions {
            shell: None,
            rc_file: Some(tmp.path().join(".zlogin")),
            binary_path: Some(tmp.path().join("agy-companion")),
            data_dir: Some(tmp.path().join("int-data")),
            follow_rc_symlink: false,
        }),
        hybrid_active_override: Some(true),
        update_status_provider: Some(Arc::new(move |cfg| {
            Some(upd_for_snap.snapshot_for_config(cfg))
        })),
        ..UiServerOptions::default()
    };
    let ui = Arc::new(CompanionUiServer::with_options(cfg_path, ui_opts).expect("ui"));

    let token = "update-secret-tok";
    let router = build_sidecar_ui_router_with_ls_and_update(
        ui,
        Some(token.to_string()),
        None,
        Some(upd_mgr),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let addr = listener.local_addr().expect("ui addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // All 3 endpoints enforce 401 without token, 415 without JSON CT, 400 on unknown fields, 405 on GET.
    for endpoint in [
        "/_api/get_update_status",
        "/_api/check_update",
        "/_api/start_upgrade",
    ] {
        let get_resp = client
            .get(format!("http://{addr}{endpoint}"))
            .send()
            .await
            .expect("get");
        assert_eq!(get_resp.status(), StatusCode::METHOD_NOT_ALLOWED);

        let unauth = client
            .post(format!("http://{addr}{endpoint}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("unauth");
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let bad_ct = client
            .post(format!("http://{addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("bad ct");
        assert_eq!(bad_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

        let bad_body = client
            .post(format!("http://{addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"unknown_field":1}"#)
            .send()
            .await
            .expect("bad body");
        assert_eq!(bad_body.status(), StatusCode::BAD_REQUEST);
    }

    // 1. Initial get_update_status returns up_to_date + security headers.
    let init = client
        .post(format!("http://{addr}/_api/get_update_status"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("init status");
    assert_eq!(init.status(), StatusCode::OK);
    assert_eq!(
        init.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        init.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let init_json: serde_json::Value = init.json().await.expect("init json");
    assert_eq!(init_json["state"], "up_to_date");
    assert_eq!(init_json["checking"], false);
    assert_eq!(init_json["auto_check_enabled"], true);
    assert_eq!(init_json["auto_check_disabled_by_env"], false);
    assert!(init_json.get("check_error").is_none());
    assert!(init_json.get("manual_cooldown_remaining_secs").is_none());

    // 2. check_update hits mock registry -> available; immediate second call hits 60s cooldown.
    let checked = client
        .post(format!("http://{addr}/_api/check_update"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("check");
    assert_eq!(checked.status(), StatusCode::OK);
    let checked_json: serde_json::Value = checked.json().await.expect("checked json");
    assert_eq!(checked_json["state"], "available");
    assert_eq!(checked_json["latest_version"], "0.9.0");
    assert_eq!(checked_json["checking"], false);
    assert!(checked_json["last_attempt_at_ms"].as_u64().is_some());
    assert!(checked_json.get("manual_cooldown_remaining_secs").is_none());
    assert_eq!(checked_json["auto_check_enabled"], true);
    assert_eq!(checked_json["auto_check_disabled_by_env"], false);
    assert_eq!(npm_hits.load(Ordering::SeqCst), 1);

    let cooldown = client
        .post(format!("http://{addr}/_api/check_update"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("cooldown");
    assert_eq!(cooldown.status(), StatusCode::OK);
    let cooldown_json: serde_json::Value = cooldown.json().await.expect("cooldown json");
    assert!(
        cooldown_json["manual_cooldown_remaining_secs"]
            .as_u64()
            .is_some_and(|secs| secs > 0 && secs <= 60),
        "throttled check_update must report manual_cooldown_remaining_secs: {cooldown_json}"
    );
    assert_eq!(
        npm_hits.load(Ordering::SeqCst),
        1,
        "60s cooldown must suppress duplicate check"
    );

    // 3. get_settings includes populated `update` snapshot without stale cooldown.
    let settings = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("settings");
    assert_eq!(settings.status(), StatusCode::OK);
    let settings_json: serde_json::Value = settings.json().await.expect("settings json");
    assert_eq!(settings_json["update"]["state"], "available");
    assert_eq!(settings_json["update"]["latest_version"], "0.9.0");
    assert_eq!(settings_json["update"]["auto_check_enabled"], true);
    assert_eq!(settings_json["update"]["auto_check_disabled_by_env"], false);
    assert!(
        settings_json["update"]
            .get("manual_cooldown_remaining_secs")
            .is_none(),
        "get_settings must not carry stale manual_cooldown_remaining_secs"
    );

    // 4. start_upgrade transitions to upgrading -> upgraded on Unix with fake exe.
    #[cfg(unix)]
    {
        let started = client
            .post(format!("http://{addr}/_api/start_upgrade"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("start upgrade");
        assert_eq!(started.status(), StatusCode::OK);
        let started_json: serde_json::Value = started.json().await.expect("started json");
        assert_eq!(started_json["state"], "upgrading");
    }

    server.abort();
    reg_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_get_clears_converged_upgraded_status_on_panel_reload() {
    use companion_core::{
        LastUpgradeRecord, UpdateState, UpgradeOutcome, save_update_state, update_state_path,
    };

    let tmp = TempDir::new().expect("tmp");
    let data_dir = tmp.path().join("data");
    let cfg_path = tmp.path().join("config.json");
    let state_path = update_state_path(&data_dir);

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    save_update_state(
        &state_path,
        &UpdateState {
            checked_at_ms: Some(now_ms),
            latest_version: Some("0.2.0".to_string()),
            last_upgrade: Some(LastUpgradeRecord {
                target_version: "0.2.0".to_string(),
                started_at_ms: now_ms.saturating_sub(5_000),
                finished_at_ms: None,
                outcome: UpgradeOutcome::Upgrading,
                error: None,
            }),
            ..UpdateState::new(InstallChannel::Npx)
        },
    )
    .expect("seed update state");

    let mut upd_opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir);
    upd_opts.current_version = "0.2.0".to_string();
    upd_opts.disabled_by_env = Some(false);
    upd_opts.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
    let upd_mgr = Arc::new(UpdateManager::new(upd_opts).expect("update manager"));

    let upd_for_snap = Arc::clone(&upd_mgr);
    let ui_opts = UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        probe_timeout: std::time::Duration::from_millis(100),
        integration_options_override: Some(IntegrationOptions {
            shell: None,
            rc_file: Some(tmp.path().join(".zlogin")),
            binary_path: Some(tmp.path().join("agy-companion")),
            data_dir: Some(tmp.path().join("int-data")),
            follow_rc_symlink: false,
        }),
        hybrid_active_override: Some(true),
        update_status_provider: Some(Arc::new(move |cfg| {
            Some(upd_for_snap.snapshot_for_config(cfg))
        })),
        ..UiServerOptions::default()
    };
    let ui = Arc::new(CompanionUiServer::with_options(cfg_path, ui_opts).expect("ui"));

    let token = "reload-ack-tok";
    let router = build_sidecar_ui_router_with_ls_and_update(
        ui,
        Some(token.to_string()),
        None,
        Some(upd_mgr),
    );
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

    // Before GET /, both get_update_status and get_settings report "upgraded".
    let before_status: serde_json::Value = client
        .post(format!("http://{addr}/_api/get_update_status"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("before status")
        .json()
        .await
        .expect("before status json");
    assert_eq!(before_status["state"], "upgraded");

    // GET / simulates the Aux Panel loading/reloading the upgraded UI HTML.
    let index_resp = client
        .get(format!("http://{addr}/"))
        .send()
        .await
        .expect("get index");
    assert_eq!(index_resp.status(), StatusCode::OK);

    // After GET /, converged Upgraded has cleared to up_to_date.
    let after_status: serde_json::Value = client
        .post(format!("http://{addr}/_api/get_update_status"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("after status")
        .json()
        .await
        .expect("after status json");
    assert_eq!(after_status["state"], "up_to_date");

    let after_settings: serde_json::Value = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("after settings")
        .json()
        .await
        .expect("after settings json");
    assert_eq!(after_settings["update"]["state"], "up_to_date");

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_settings_check_for_updates_toggles_auto_check_immediately_and_honors_env_precedence()
{
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use companion_core::JitterMode;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let data_dir = tmp.path().join("data");

    let npm_hits = Arc::new(AtomicUsize::new(0));
    let npm_hits_srv = Arc::clone(&npm_hits);
    let mock_registry = Router::new().route(
        "/latest",
        get(move || {
            let hits = Arc::clone(&npm_hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                r#"{"version":"0.9.5"}"#
            }
        }),
    );
    let reg_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind reg");
    let reg_addr = reg_listener.local_addr().expect("reg addr");
    let reg_server = tokio::spawn(async move {
        let _ = axum::serve(reg_listener, mock_registry).await;
    });

    let mut upd_opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
    upd_opts.current_version = "0.1.0".to_string();
    upd_opts.npm_registry_url = format!("http://{reg_addr}/latest");
    upd_opts.disabled_by_env = Some(false);
    upd_opts.default_channel_override = Some(InstallChannel::Npx);
    upd_opts.startup_delay = Duration::ZERO;
    upd_opts.heartbeat_interval = Duration::from_secs(3600);
    upd_opts.jitter_mode = JitterMode::FixedPermyriad(0);
    upd_opts.scheduler_config.wake_grace_base = Duration::ZERO;
    upd_opts.scheduler_config.wake_grace_max_jitter = Duration::ZERO;
    upd_opts.scheduler_config.min_auto_attempt_gap = Duration::ZERO;
    upd_opts.executable_override = Some(None);
    let upd_mgr = Arc::new(UpdateManager::new(upd_opts).expect("update manager"));

    let upd_for_snap = Arc::clone(&upd_mgr);
    let ui_opts = UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        probe_timeout: std::time::Duration::from_millis(100),
        integration_options_override: Some(IntegrationOptions {
            shell: None,
            rc_file: Some(tmp.path().join(".zlogin")),
            binary_path: Some(tmp.path().join("agy-companion")),
            data_dir: Some(tmp.path().join("int-data")),
            follow_rc_symlink: false,
        }),
        hybrid_active_override: Some(true),
        update_status_provider: Some(Arc::new(move |cfg| {
            Some(upd_for_snap.snapshot_for_config(cfg))
        })),
        ..UiServerOptions::default()
    };
    let ui = Arc::new(CompanionUiServer::with_options(cfg_path.clone(), ui_opts).expect("ui"));
    let token = "save-auto-check-tok";
    let router = build_sidecar_ui_router_with_ls_and_update(
        ui,
        Some(token.to_string()),
        None,
        Some(Arc::clone(&upd_mgr)),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let addr = listener.local_addr().expect("ui addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // 1. Disable automatic checks via save_settings: persists 0600 config.json and reflects immediately.
    let disable_resp = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"check_for_updates":false}"#)
        .send()
        .await
        .expect("disable save");
    assert_eq!(disable_resp.status(), StatusCode::OK);
    let disable_json: serde_json::Value = disable_resp.json().await.expect("disable json");
    assert_eq!(disable_json["config"]["check_for_updates"], false);
    assert_eq!(disable_json["update"]["state"], "up_to_date");
    assert_eq!(disable_json["update"]["auto_check_enabled"], false);
    assert_eq!(disable_json["update"]["auto_check_disabled_by_env"], false);

    assert!(cfg_path.is_file(), "config.json must be written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&cfg_path)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    assert_eq!(
        Config::load_or_default(&cfg_path)
            .expect("reload cfg")
            .check_for_updates,
        Some(false)
    );

    // Start background loop while disabled: Startup + wake nudge must make 0 HTTP calls.
    let (bg_tx, bg_rx) = tokio::sync::watch::channel(false);
    let bg_handle = upd_mgr.spawn_background_loop(bg_rx);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(npm_hits.load(Ordering::SeqCst), 0);

    let wake_disabled = client
        .post(format!("http://{addr}/_api/get_update_status"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"wake":true,"online":true}"#)
        .send()
        .await
        .expect("wake disabled");
    assert_eq!(wake_disabled.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(npm_hits.load(Ordering::SeqCst), 0);

    // 2. Re-enable automatic checks via save_settings: immediately flips auto_check_enabled
    // and nudges the background loop to run a due check.
    let enable_resp = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"check_for_updates":true}"#)
        .send()
        .await
        .expect("enable save");
    assert_eq!(enable_resp.status(), StatusCode::OK);
    let enable_json: serde_json::Value = enable_resp.json().await.expect("enable json");
    assert_eq!(enable_json["config"]["check_for_updates"], true);
    assert_eq!(enable_json["update"]["auto_check_enabled"], true);
    assert_eq!(enable_json["update"]["auto_check_disabled_by_env"], false);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while npm_hits.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        npm_hits.load(Ordering::SeqCst),
        1,
        "re-enabling check_for_updates must immediately trigger a due background check"
    );
    let post_check: serde_json::Value = client
        .post(format!("http://{addr}/_api/get_update_status"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("post check")
        .json()
        .await
        .expect("post check json");
    assert_eq!(post_check["state"], "available");
    assert_eq!(post_check["latest_version"], "0.9.5");

    // 3. Rejected save_settings (e.g. non-loopback host) must NOT mutate UpdateManager state.
    let rejected = client
        .post(format!("http://{addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"check_for_updates":false,"proxy":{"host":"0.0.0.0"}}"#)
        .send()
        .await
        .expect("rejected save");
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let still_enabled: serde_json::Value = client
        .post(format!("http://{addr}/_api/get_update_status"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("still enabled")
        .json()
        .await
        .expect("still enabled json");
    assert_eq!(still_enabled["auto_check_enabled"], true);

    let _ = bg_tx.send(true);
    bg_handle.abort();
    server.abort();

    // 4. Env precedence: save_settings persists config cleanly while env hard-disable wins.
    let env_cfg_path = tmp.path().join("env-config.json");
    let env_data_dir = tmp.path().join("env-data");
    let mut env_upd_opts = UpdateManagerOptions::for_paths(env_cfg_path.clone(), env_data_dir);
    env_upd_opts.current_version = "0.1.0".to_string();
    env_upd_opts.npm_registry_url = format!("http://{reg_addr}/latest");
    env_upd_opts.disabled_by_env = Some(true);
    env_upd_opts.default_channel_override = Some(InstallChannel::Npx);
    env_upd_opts.executable_override = Some(None);
    let env_mgr = Arc::new(UpdateManager::new(env_upd_opts).expect("env mgr"));

    let env_mgr_snap = Arc::clone(&env_mgr);
    let env_ui_opts = UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        probe_timeout: std::time::Duration::from_millis(100),
        integration_options_override: Some(IntegrationOptions {
            shell: None,
            rc_file: Some(tmp.path().join(".zlogin")),
            binary_path: Some(tmp.path().join("agy-companion")),
            data_dir: Some(tmp.path().join("env-int-data")),
            follow_rc_symlink: false,
        }),
        hybrid_active_override: Some(true),
        update_status_provider: Some(Arc::new(move |cfg| {
            Some(env_mgr_snap.snapshot_for_config(cfg))
        })),
        ..UiServerOptions::default()
    };
    let env_ui =
        Arc::new(CompanionUiServer::with_options(env_cfg_path.clone(), env_ui_opts).expect("ui"));
    let env_router = build_sidecar_ui_router_with_ls_and_update(
        env_ui,
        Some(token.to_string()),
        None,
        Some(env_mgr),
    );
    let env_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind env ui");
    let env_addr = env_listener.local_addr().expect("env addr");
    let env_server = tokio::spawn(async move {
        let _ = axum::serve(env_listener, env_router).await;
    });

    let env_save = client
        .post(format!("http://{env_addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"check_for_updates":true}"#)
        .send()
        .await
        .expect("env save");
    assert_eq!(env_save.status(), StatusCode::OK);
    let env_json: serde_json::Value = env_save.json().await.expect("env json");
    assert_eq!(env_json["config"]["check_for_updates"], true);
    assert_eq!(env_json["update"]["state"], "disabled");
    assert_eq!(env_json["update"]["auto_check_enabled"], false);
    assert_eq!(env_json["update"]["auto_check_disabled_by_env"], true);
    assert_eq!(
        Config::load_or_default(&env_cfg_path)
            .expect("reload env cfg")
            .check_for_updates,
        Some(true)
    );
    assert_eq!(npm_hits.load(Ordering::SeqCst), 1);

    env_server.abort();
    reg_server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_settings_and_get_update_status_accept_wake_online_empty_reject_unknown_and_nudge_nonblockingly()
 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use companion_core::{
        CheckBackoffKind, JitterMode, UpdateState, save_update_state, update_state_path,
    };

    use crate::update_manager::{FetchVersionFuture, FetchVersionOutcome, VersionFetcher};

    struct GatedFetcher {
        hits: Arc<AtomicUsize>,
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    impl VersionFetcher for GatedFetcher {
        fn fetch_latest<'a>(
            &'a self,
            _channel: InstallChannel,
            _if_none_match: Option<&'a str>,
            _wall_now_ms: u64,
        ) -> FetchVersionFuture<'a> {
            Box::pin(async move {
                self.hits.fetch_add(1, Ordering::SeqCst);
                self.started.notify_one();
                self.release.notified().await;
                Ok(FetchVersionOutcome::Modified {
                    latest_version: "0.9.9".to_string(),
                    etag: None,
                })
            })
        }
    }

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let data_dir = tmp.path().join("data");

    // Bind and drop an ephemeral loopback port so get_settings never probes :24141 and
    // stays fast and hermetic across Windows TCP SYN-retransmit semantics.
    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind closed");
        l.local_addr().expect("closed addr").port()
    };
    let mut isolated_cfg = Config::default();
    isolated_cfg.proxy.port = std::num::NonZeroU16::new(closed_port).expect("non-zero");
    isolated_cfg
        .save_secure(&cfg_path)
        .expect("save isolated cfg");

    // Seed a persisted TransientOffline backoff so Startup does 0 fetches and enters the
    // main select! loop immediately, while UiOnline ({ wake: true, online: true }) clears
    // the offline cooldown and triggers the gated fetch asynchronously.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    save_update_state(
        &update_state_path(&data_dir),
        &UpdateState {
            backoff_kind: Some(CheckBackoffKind::TransientOffline),
            backoff_until_ms: Some(now_ms.saturating_add(900_000)),
            consecutive_errors: 1,
            last_check_error: Some("offline".to_string()),
            ..UpdateState::new(InstallChannel::Direct)
        },
    )
    .expect("seed offline backoff state");

    let hits = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let fetcher = Arc::new(GatedFetcher {
        hits: Arc::clone(&hits),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    });

    let mut upd_opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir);
    upd_opts.current_version = "0.1.0".to_string();
    upd_opts.disabled_by_env = Some(false);
    upd_opts.default_channel_override = Some(InstallChannel::Direct);
    upd_opts.executable_override = Some(None);
    upd_opts.startup_delay = Duration::ZERO;
    upd_opts.heartbeat_interval = Duration::from_secs(3600);
    upd_opts.jitter_mode = JitterMode::FixedPermyriad(0);
    upd_opts.scheduler_config.wake_grace_base = Duration::ZERO;
    upd_opts.scheduler_config.wake_grace_max_jitter = Duration::ZERO;
    upd_opts.scheduler_config.online_grace_cap = Duration::ZERO;
    upd_opts.scheduler_config.min_auto_attempt_gap = Duration::ZERO;
    upd_opts.fetcher = Some(fetcher);
    let upd_mgr = Arc::new(UpdateManager::new(upd_opts).expect("update manager"));

    let (bg_tx, bg_rx) = tokio::sync::watch::channel(false);
    let bg_handle = upd_mgr.spawn_background_loop(bg_rx);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "Startup must honor persisted TransientOffline backoff before online nudge"
    );

    let upd_for_snap = Arc::clone(&upd_mgr);
    let ui_opts = UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        probe_timeout: std::time::Duration::from_millis(100),
        integration_options_override: Some(IntegrationOptions {
            shell: None,
            rc_file: Some(tmp.path().join(".zlogin")),
            binary_path: Some(tmp.path().join("agy-companion")),
            data_dir: Some(tmp.path().join("int-data")),
            follow_rc_symlink: false,
        }),
        hybrid_active_override: Some(true),
        update_status_provider: Some(Arc::new(move |cfg| {
            Some(upd_for_snap.snapshot_for_config(cfg))
        })),
        ..UiServerOptions::default()
    };
    let ui = Arc::new(CompanionUiServer::with_options(cfg_path, ui_opts).expect("ui"));
    let token = "wake-nudge-tok";
    let router = build_sidecar_ui_router_with_ls_and_update(
        ui,
        Some(token.to_string()),
        None,
        Some(upd_mgr),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let addr = listener.local_addr().expect("ui addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");

    // 1. Unknown fields rejected with 400 on get_settings, get_update_status, and codex endpoints.
    for (endpoint, body) in [
        ("/_api/get_settings", r#"{"unknown_field":true}"#),
        ("/_api/get_update_status", r#"{"unknown_field":true}"#),
        ("/_api/cancel_codex_login", r#"{"wake":true}"#),
        ("/_api/disconnect_codex", r#"{"online":true}"#),
    ] {
        let bad = client
            .post(format!("http://{addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .expect("bad body");
        assert_eq!(
            bad.status(),
            StatusCode::BAD_REQUEST,
            "{endpoint} must reject {body}"
        );
    }

    // 2. POST /_api/get_settings { wake: true, online: true } returns 200 immediately
    // without waiting on the gated upstream fetcher (which blocks indefinitely until
    // `release.notify_one()`), and nudges the background loop.
    let wake_settings = tokio::time::timeout(
        Duration::from_secs(5),
        client
            .post(format!("http://{addr}/_api/get_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"wake":true,"online":true}"#)
            .send(),
    )
    .await
    .expect("get_settings must not block on upstream fetch")
    .expect("get_settings response");
    assert_eq!(wake_settings.status(), StatusCode::OK);
    let ws_json: serde_json::Value = wake_settings.json().await.expect("ws json");
    assert_eq!(ws_json["update"]["channel"], "direct");
    assert_eq!(ws_json["update"]["can_one_click_upgrade"], false);
    assert_eq!(ws_json["update"]["check_error"], "offline");

    // Wait until the nudged background fetcher is in-flight.
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("background fetcher must start after wake nudge");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 3. While fetch is in-flight, empty-body and { wake: true } get_update_status
    // return 200 immediately and report checking == true.
    for body in ["", "{}", r#"{"wake":true}"#] {
        let resp = tokio::time::timeout(
            Duration::from_secs(5),
            client
                .post(format!("http://{addr}/_api/get_update_status"))
                .header(SIDECAR_TOKEN_HEADER, token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body)
                .send(),
        )
        .await
        .expect("get_update_status must not block")
        .expect("status resp");
        assert_eq!(resp.status(), StatusCode::OK, "body={body:?}");
        let json: serde_json::Value = resp.json().await.expect("status json");
        assert_eq!(json["checking"], true);
    }

    // Release fetcher and verify final available snapshot via empty-body get_settings & get_update_status.
    release.notify_one();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut final_json = serde_json::Value::Null;
    while tokio::time::Instant::now() < deadline {
        let resp: serde_json::Value = client
            .post(format!("http://{addr}/_api/get_update_status"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("")
            .send()
            .await
            .expect("poll final")
            .json()
            .await
            .expect("poll final json");
        if resp["state"] == "available" && resp["checking"] == false {
            final_json = resp;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(final_json["state"], "available");
    assert_eq!(final_json["latest_version"], "0.9.9");
    assert_eq!(final_json["checking"], false);
    assert!(final_json["last_attempt_at_ms"].as_u64().is_some());
    assert!(
        final_json.get("check_error").is_none(),
        "successful fetch must clear check_error"
    );

    let empty_settings = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("")
        .send()
        .await
        .expect("empty settings");
    assert_eq!(empty_settings.status(), StatusCode::OK);

    let _ = bg_tx.send(true);
    bg_handle.abort();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_ollama_balance_nonblocking_single_flight_and_stale_while_revalidate() {
    use std::num::NonZeroU16;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use companion_core::ollama_quota::OllamaQuotaStore;
    use companion_core::{
        AuthStore, FileAuthStore, OllamaBalanceSnapshot, OllamaCredentials,
        OllamaIncludedUsdBalance,
    };

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");

    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind closed");
        l.local_addr().expect("closed addr").port()
    };

    let hits = Arc::new(AtomicUsize::new(0));
    let (started_tx, mut started_rx) = tokio::sync::watch::channel(0usize);
    let (release_tx, release_rx) = tokio::sync::watch::channel(0usize);
    let amount = Arc::new(std::sync::Mutex::new(15.0_f64));

    let hits_c = Arc::clone(&hits);
    let amount_c = Arc::clone(&amount);

    let mock_router = Router::new().route(
        "/api/balance",
        get(move || {
            let hits = Arc::clone(&hits_c);
            let started_tx = started_tx.clone();
            let mut release_rx = release_rx.clone();
            let amount = Arc::clone(&amount_c);
            async move {
                let seq = hits.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = started_tx.send(seq);
                let _ = release_rx.wait_for(|&r| r >= seq).await;
                let bal = *amount.lock().unwrap();
                axum::Json(serde_json::json!({
                    "plan": "pro",
                    "included": { "balance_usd": bal, "allowance_usd": 20.0 }
                }))
            }
        }),
    );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_port = mock_listener.local_addr().expect("mock addr").port();
    let mock_srv = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router).await;
    });
    tokio::task::yield_now().await;

    let mut cfg = Config::default();
    cfg.proxy.port = NonZeroU16::new(closed_port).expect("non-zero");
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.ollama.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&cfg_path).expect("save cfg");

    let ui = Arc::new(
        CompanionUiServer::with_options(
            cfg_path.clone(),
            UiServerOptions {
                ui_html_source: UiHtmlSource::Fixed(None),
                env_api_key_fallback: false,
                probe_timeout: Duration::from_millis(100),
                integration_options_override: Some(IntegrationOptions {
                    shell: None,
                    rc_file: Some(tmp.path().join(".zlogin")),
                    binary_path: Some(tmp.path().join("agy-companion")),
                    data_dir: Some(tmp.path().join("data")),
                    follow_rc_symlink: false,
                }),
                hybrid_active_override: Some(true),
                ..UiServerOptions::default()
            },
        )
        .expect("ui server"),
    );
    let router = build_sidecar_ui_router(ui, Some("tok-ollama-1".to_string()));
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let ui_addr = ui_listener.local_addr().expect("ui addr");
    let ui_srv = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, router).await;
    });
    let client = reqwest::Client::builder().no_proxy().build().expect("http");

    let get_snap = || async {
        let resp = tokio::time::timeout(
            Duration::from_secs(3),
            client
                .post(format!("http://{ui_addr}/_api/get_settings"))
                .header(SIDECAR_TOKEN_HEADER, "tok-ollama-1")
                .header(header::CONTENT_TYPE, "application/json")
                .body("{}")
                .send(),
        )
        .await
        .expect("get_settings must not block on Ollama /api/balance")
        .expect("get_settings resp");
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json::<SettingsSnapshot>().await.expect("snapshot")
    };

    // 1. Unauthenticated: omits ollama_balance and makes 0 HTTP calls.
    let unauth_snap = get_snap().await;
    assert!(unauth_snap.ollama_balance.is_none());
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 2. Cold authenticated: concurrent calls return immediately with refreshing=true, snapshot=None,
    //    and single-flight hits /api/balance exactly once.
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    auth_store
        .save_ollama(&OllamaCredentials::parse("ol_sidecar_test_1111").unwrap())
        .expect("save ollama");

    let (s1, s2) = tokio::join!(get_snap(), get_snap());
    assert!(
        s1.ollama_balance
            .as_ref()
            .is_some_and(|b| b.refreshing && b.snapshot.is_none())
    );
    assert!(
        s2.ollama_balance
            .as_ref()
            .is_some_and(|b| b.refreshing && b.snapshot.is_none())
    );
    tokio::time::timeout(Duration::from_secs(2), started_rx.wait_for(|&n| n >= 1))
        .await
        .expect("background fetch started")
        .expect("started watch");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let _ = release_tx.send(1);
    let mut settled = None;
    for _ in 0..100 {
        let s = get_snap().await;
        if let Some(ref bal) = s.ollama_balance
            && !bal.refreshing
            && bal.snapshot.is_some()
        {
            settled = Some(bal.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let settled = settled.expect("cold balance settled");
    assert_eq!(
        settled
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        15.0
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Subsequent poll within 120s TTL makes 0 new HTTP calls.
    let cached = get_snap().await;
    assert!(!cached.ollama_balance.unwrap().refreshing);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 3. Stale while revalidating: seed expired next_allowed_poll_at_ms -> returns stale snapshot
    //    immediately with refreshing=true while gated, then updates on release.
    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let store = OllamaQuotaStore::new(&usage_dir).expect("store");
    store
        .record_success(
            &OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 11.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                ..Default::default()
            },
            now_ms,
            now_ms.saturating_sub(1_000),
        )
        .expect("seed expired");

    *amount.lock().unwrap() = 8.5;
    let stale_snap = get_snap().await;
    let stale_bal = stale_snap.ollama_balance.expect("stale bal");
    assert!(stale_bal.refreshing);
    assert_eq!(
        stale_bal
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        11.0
    );
    tokio::time::timeout(Duration::from_secs(2), started_rx.wait_for(|&n| n >= 2))
        .await
        .expect("stale refresh started")
        .expect("started watch");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let _ = release_tx.send(2);
    let mut refreshed = None;
    for _ in 0..100 {
        let s = get_snap().await;
        if let Some(ref bal) = s.ollama_balance
            && !bal.refreshing
            && bal
                .snapshot
                .as_ref()
                .and_then(|x| x.included.as_ref())
                .map(|i| i.balance_usd)
                == Some(8.5)
        {
            refreshed = Some(bal.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(refreshed.is_some());

    ui_srv.abort();
    mock_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_ollama_balance_respects_429_cooldown_across_restarts_and_preserves_stale() {
    use std::num::NonZeroU16;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::response::IntoResponse;
    use companion_core::ollama_quota::OllamaQuotaStore;
    use companion_core::{
        AuthStore, FileAuthStore, OllamaBalanceSnapshot, OllamaCredentials,
        OllamaIncludedUsdBalance,
    };

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");

    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind closed");
        l.local_addr().expect("closed addr").port()
    };

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let mock_router = Router::new().route(
        "/api/balance",
        get(move || {
            let hits = Arc::clone(&hits_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let mut resp = (
                    StatusCode::TOO_MANY_REQUESTS,
                    r#"{"error":"too many requests"}"#,
                )
                    .into_response();
                resp.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("300"));
                resp
            }
        }),
    );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_port = mock_listener.local_addr().expect("mock addr").port();
    let mock_srv = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router).await;
    });
    tokio::task::yield_now().await;

    let mut cfg = Config::default();
    cfg.proxy.port = NonZeroU16::new(closed_port).expect("non-zero");
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.ollama.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&cfg_path).expect("save cfg");

    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    auth_store
        .save_ollama(&OllamaCredentials::parse("ol_sidecar_429_test_1111").unwrap())
        .expect("save ollama");

    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    OllamaQuotaStore::new(&usage_dir)
        .expect("store")
        .record_success(
            &OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 14.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                ..Default::default()
            },
            now_ms.saturating_sub(300_000),
            now_ms.saturating_sub(1_000),
        )
        .expect("seed");

    let ui1 = isolated_ui_server(&tmp);
    let router1 = build_sidecar_ui_router(ui1, Some("tok-429".to_string()));
    let l1 = TcpListener::bind("127.0.0.1:0").await.expect("bind ui1");
    let addr1 = l1.local_addr().expect("addr1");
    let srv1 = tokio::spawn(async move {
        let _ = axum::serve(l1, router1).await;
    });
    let client = reqwest::Client::builder().no_proxy().build().expect("http");

    // Trigger background 429 refresh and wait until settled.
    let mut after_429 = None;
    for _ in 0..100 {
        let resp = client
            .post(format!("http://{addr1}/_api/get_settings"))
            .header(SIDECAR_TOKEN_HEADER, "tok-429")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("get_settings 1");
        let snap: SettingsSnapshot = resp.json().await.expect("snap 1");
        if let Some(ref bal) = snap.ollama_balance
            && !bal.refreshing
            && bal.last_error.is_some()
        {
            after_429 = Some(bal.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let after_429 = after_429.expect("429 settled");
    assert_eq!(
        after_429
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        14.0
    );
    assert!(after_429.next_allowed_poll_at_ms >= now_ms + 290_000);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Simulate sidecar restart with a brand-new router on the same config & usage_dir.
    srv1.abort();
    let ui2 = isolated_ui_server(&tmp);
    let router2 = build_sidecar_ui_router(ui2, Some("tok-429-b".to_string()));
    let l2 = TcpListener::bind("127.0.0.1:0").await.expect("bind ui2");
    let addr2 = l2.local_addr().expect("addr2");
    let srv2 = tokio::spawn(async move {
        let _ = axum::serve(l2, router2).await;
    });

    let restarted: SettingsSnapshot = client
        .post(format!("http://{addr2}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, "tok-429-b")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("get_settings 2")
        .json()
        .await
        .expect("snap 2");
    let bal2 = restarted
        .ollama_balance
        .expect("persisted stale after restart");
    assert!(!bal2.refreshing);
    assert_eq!(
        bal2.snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        14.0
    );
    assert!(bal2.last_error.is_some());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "must not re-poll during persisted 429 cooldown"
    );

    srv2.abort();
    mock_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_ollama_balance_invalidates_and_refreshes_on_key_replace_clear_and_test() {
    use std::num::NonZeroU16;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use companion_core::ollama_quota::OllamaQuotaStore;
    use companion_core::{AuthStore, FileAuthStore, OllamaCredentials};

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");

    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind closed");
        l.local_addr().expect("closed addr").port()
    };

    let hits = Arc::new(AtomicUsize::new(0));
    let (alpha_started_tx, mut alpha_started_rx) = tokio::sync::watch::channel(false);
    let (alpha_release_tx, alpha_release_rx) = tokio::sync::watch::channel(false);

    let hits_c = Arc::clone(&hits);

    let mock_router = Router::new().route(
        "/api/balance",
        get(move |headers: HeaderMap| {
            let hits = Arc::clone(&hits_c);
            let alpha_started_tx = alpha_started_tx.clone();
            let mut alpha_release_rx = alpha_release_rx.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                if auth == "Bearer ol_alpha_race_key_1111" {
                    let _ = alpha_started_tx.send(true);
                    let _ = alpha_release_rx.wait_for(|&released| released).await;
                    axum::Json(serde_json::json!({
                        "included": { "balance_usd": 99.0, "allowance_usd": 100.0 }
                    }))
                } else {
                    axum::Json(serde_json::json!({
                        "included": { "balance_usd": 7.5, "allowance_usd": 20.0 }
                    }))
                }
            }
        }),
    );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_port = mock_listener.local_addr().expect("mock addr").port();
    let mock_srv = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_router).await;
    });
    tokio::task::yield_now().await;

    let mut cfg = Config::default();
    cfg.proxy.port = NonZeroU16::new(closed_port).expect("non-zero");
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.ollama.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&cfg_path).expect("save cfg");

    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    auth_store
        .save_ollama(&OllamaCredentials::parse("ol_alpha_race_key_1111").unwrap())
        .expect("save alpha");

    let ui = isolated_ui_server(&tmp);
    let token = "tok-race";
    let router = build_sidecar_ui_router(ui, Some(token.to_string()));
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let ui_addr = ui_listener.local_addr().expect("ui addr");
    let ui_srv = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, router).await;
    });
    let client = reqwest::Client::builder().no_proxy().build().expect("http");

    // 1. Trigger in-flight KeyA poll.
    let s1: SettingsSnapshot = client
        .post(format!("http://{ui_addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("s1")
        .json()
        .await
        .expect("s1 json");
    assert!(s1.ollama_balance.unwrap().refreshing);
    tokio::time::timeout(
        Duration::from_secs(2),
        alpha_started_rx.wait_for(|&started| started),
    )
    .await
    .expect("alpha started")
    .expect("alpha started watch");

    // 2. Replace KeyA -> KeyB via /_api/save_settings while Alpha is parked on watch gate.
    let replaced: SettingsSnapshot = client
        .post(format!("http://{ui_addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"providers":{"ollama":{"api_key":{"set":"ol_beta_fresh_key_2222"}}}}"#)
        .send()
        .await
        .expect("replace")
        .json()
        .await
        .expect("replace json");
    assert!(replaced.config.providers.ollama.api_key_configured);

    // Release Alpha; verify Alpha's $99 balance never lands and Beta's $7.50 settles cleanly.
    let _ = alpha_release_tx.send(true);
    let mut beta_bal = None;
    for _ in 0..100 {
        let s: SettingsSnapshot = client
            .post(format!("http://{ui_addr}/_api/get_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("poll beta")
            .json()
            .await
            .expect("poll beta json");
        if let Some(ref b) = s.ollama_balance
            && !b.refreshing
            && b.snapshot.is_some()
        {
            beta_bal = Some(b.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let beta_bal = beta_bal.expect("beta settled");
    assert_eq!(
        beta_bal
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        7.5
    );

    // 3. Rejected /_api/save_settings does NOT clear or invalidate cached balance.
    let bad_save = client
        .post(format!("http://{ui_addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"providers":{"ollama":{"base_url":"http://evil.example.com"}}}"#)
        .send()
        .await
        .expect("bad save");
    assert_eq!(bad_save.status(), StatusCode::BAD_REQUEST);
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_some()
    );

    // 4. /_api/test_connection {"provider":"ollama"} succeeds and updates DB cleanly.
    let test_resp = client
        .post(format!("http://{ui_addr}/_api/test_connection"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"provider":"ollama"}"#)
        .send()
        .await
        .expect("test conn");
    assert_eq!(test_resp.status(), StatusCode::OK);
    let test_json: serde_json::Value = test_resp.json().await.expect("test json");
    assert_eq!(test_json["ok"], true);

    // 5. Clear key via /_api/save_settings removes ollama_balance and clears ollama-quota.db.
    let cleared: SettingsSnapshot = client
        .post(format!("http://{ui_addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"providers":{"ollama":{"api_key":"clear"}}}"#)
        .send()
        .await
        .expect("clear")
        .json()
        .await
        .expect("clear json");
    assert!(cleared.ollama_balance.is_none());
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_none()
    );

    ui_srv.abort();
    mock_srv.abort();
}

fn write_usage_config(tmp: &TempDir, usage_dir: &std::path::Path) {
    let cfg_path = tmp.path().join("config.json");
    let value = serde_json::json!({ "schema_version": 1, "usage_dir": usage_dir });
    std::fs::write(&cfg_path, serde_json::to_vec(&value).expect("config json"))
        .expect("write config.json");
}

fn seed_usage_rows(usage_dir: &std::path::Path, conversation_id: &str, requests: u64) {
    std::fs::create_dir_all(usage_dir).expect("usage dir");
    let sink = companion_core::SqliteUsageSink::new(usage_dir).expect("sink");
    for index in 0..requests {
        let event = companion_core::UsageEvent {
            timestamp_utc: format!("2026-05-15T10:00:{index:02}Z"),
            request_id: format!("req-{index}"),
            provider: "ollama".to_string(),
            model: "deepseek-v4.1-flash:1017".to_string(),
            input_tokens: 1_000,
            output_tokens: 10,
            cached_tokens: 900,
            reasoning_tokens: 0,
            latency_ms: 1_000,
            source: "proxy".to_string(),
            response_id: None,
            conversation_id: Some(conversation_id.to_string()),
            root_conversation_id: Some(conversation_id.to_string()),
            parent_conversation_id: None,
            cache_write_tokens: 0,
            ttft_ms: None,
            model_display_name: None,
            telemetry_source: companion_core::TelemetrySource::Proxy,
            cascade_step_index: None,
            project: None,
        };
        sink.record_checked(&event).expect("record usage event");
    }
}

const SESSION_USAGE_TEST_CONV: &str = "00000000-0000-0000-0000-000000000001";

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

fn fixture_settings_snapshot() -> SettingsSnapshot {
    const ACTIVE_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/settings_snapshot_active.json");
    serde_json::from_str(ACTIVE_FIXTURE).expect("deserialize settings fixture")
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
        update_manager: None,
        reopen_manager: None,
        ls_refresh_platform_override: None,
    };

    let scoped = apply_sidecar_overlays(
        &state,
        fixture_settings_snapshot(),
        Some(SESSION_USAGE_TEST_CONV),
    )
    .await;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_macos_force_refreshes_ls_catalog_on_catalog_mutations_and_skips_non_catalog() {
    use companion_core::{
        Config, CsrfToken, FileAuthStore, HealthResponse, LsEndpoint, SqliteUsageSink,
        StatsSnapshot,
    };
    use companion_providers::{CodexAuthOptions, LsClient};
    use std::num::NonZeroU16;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Valid unsigned test JWT payload for complete_codex_login.
    fn b64url(input: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in input.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
            let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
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
    let access_jwt = format!(
        "{}.{}.sig",
        b64url(br#"{"alg":"RS256","typ":"JWT"}"#),
        b64url(
            br#"{"exp":4102444800,"https://api.openai.com/auth":{"chatgpt_account_id":"acct_ls_refresh","chatgpt_plan_type":"plus"}}"#
        )
    );
    let access_for_oauth = access_jwt.clone();

    // 1. Mock proxy + Codex OAuth token endpoint.
    let mock_proxy_router = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(HealthResponse::ok(env!("CARGO_PKG_VERSION"))) }),
        )
        .route(
            "/api/stats",
            get(|| async { axum::Json(StatsSnapshot::default()) }),
        )
        .route(
            "/oauth/token",
            post(move || {
                let access = access_for_oauth.clone();
                async move {
                    axum::Json(serde_json::json!({
                        "access_token": access,
                        "refresh_token": "rt_ls_refresh_test",
                        "expires_in": 3600
                    }))
                }
            }),
        );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_port = proxy_listener.local_addr().expect("proxy addr").port();
    let proxy_srv = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, mock_proxy_router).await;
    });

    // 2. Mock LS recording GetAvailableModels calls and request bodies.
    let ls_refresh_hits = Arc::new(AtomicUsize::new(0));
    let ls_refresh_bodies = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let hits_clone = Arc::clone(&ls_refresh_hits);
    let bodies_clone = Arc::clone(&ls_refresh_bodies);

    let mock_ls_router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetAvailableModels",
            post(move |body: axum::body::Bytes| {
                let hits = Arc::clone(&hits_clone);
                let bodies = Arc::clone(&bodies_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    bodies
                        .lock()
                        .await
                        .push(String::from_utf8_lossy(&body).to_string());
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"response":{"clientModelConfigs":[]}}"#,
                    )
                }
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
    cfg.providers.codex.base_url = format!("http://127.0.0.1:{proxy_port}");
    cfg.save_secure(&cfg_path).expect("save cfg");

    let auth_store: Arc<dyn AuthStore> =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("auth store"));
    let codex_auth = Arc::new(
        CodexAuthManager::with_options(
            Arc::clone(&auth_store),
            CodexAuthOptions {
                oauth_issuer: format!("http://127.0.0.1:{proxy_port}"),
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

    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
        CsrfToken::parse("csrf-ls-refresh-test-1234").expect("csrf"),
    )
    .expect("ls client");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let collector = crate::ls_collector::spawn_ls_collector(
        ls_client,
        sink,
        crate::ls_collector::LsCollectorConfig::default(),
        shutdown_rx,
    );

    let token = "tok-ls-refresh";
    let router = build_sidecar_ui_router_with_ls_platform_override(
        ui,
        Some(token.to_string()),
        Some(collector),
        Some(HostPlatform::Macos),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let ui_addr = ui_listener.local_addr().expect("ui addr");
    let ui_srv = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder().no_proxy().build().expect("http");

    // 1. Poll get_settings never triggers LS catalog refresh.
    let poll_json: serde_json::Value = client
        .post(format!("http://{ui_addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("get_settings")
        .json()
        .await
        .expect("poll json");
    assert!(poll_json.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), 0);

    // 2. Catalog-affecting saves trigger GetAvailableModels({ forceRefresh: true }) and set ls_catalog_refreshed=true.
    for (idx, payload) in [
        r#"{"providers":{"gemini":{"default_model":"gemini-4-neon"}}}"#,
        r#"{"account_plan":"personal"}"#,
        r#"{"providers":{"openrouter":{"enabled_models":["anthropic/claude-sonnet-4.6"]}}}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let resp = client
            .post(format!("http://{ui_addr}/_api/save_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .expect("catalog save");
        assert_eq!(resp.status(), StatusCode::OK);
        let json: serde_json::Value = resp.json().await.expect("save json");
        assert_eq!(
            json.get("ls_catalog_refreshed").and_then(|v| v.as_bool()),
            Some(true),
            "catalog save #{idx} must set ls_catalog_refreshed=true"
        );
        assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), idx + 1);
    }

    // 3. Non-catalog saves skip LS refresh and omit ls_catalog_refreshed.
    for payload in [
        r#"{"check_for_updates":false}"#,
        r#"{"providers":{"openrouter":{"zdr_only":true}}}"#,
        r#"{"providers":{"openrouter":{"timeout_secs":90}}}"#,
    ] {
        let resp = client
            .post(format!("http://{ui_addr}/_api/save_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .expect("non-catalog save");
        assert_eq!(resp.status(), StatusCode::OK);
        let json: serde_json::Value = resp.json().await.expect("non-catalog json");
        assert!(
            json.get("ls_catalog_refreshed").is_none(),
            "non-catalog save must omit ls_catalog_refreshed: {payload}"
        );
    }
    assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), 3);

    // 4. complete_codex_login and disconnect_codex trigger LS refresh and set ls_catalog_refreshed=true.
    let start_json: serde_json::Value = client
        .post(format!("http://{ui_addr}/_api/start_codex_login"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("start_codex_login")
        .json()
        .await
        .expect("start json");
    let state_param = start_json["authorize_url"]
        .as_str()
        .expect("authorize_url")
        .split('&')
        .find_map(|kv| kv.strip_prefix("state="))
        .expect("state");

    let complete_resp = client
        .post(format!("http://{ui_addr}/_api/complete_codex_login"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "callback_input": format!("http://localhost:1455/auth/callback?code=code-1&state={state_param}")
            })
            .to_string(),
        )
        .send()
        .await
        .expect("complete_codex_login");
    assert_eq!(complete_resp.status(), StatusCode::OK);
    let complete_json: serde_json::Value = complete_resp.json().await.expect("complete json");
    assert_eq!(
        complete_json
            .get("ls_catalog_refreshed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), 4);

    let disconnect_resp = client
        .post(format!("http://{ui_addr}/_api/disconnect_codex"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("disconnect_codex");
    assert_eq!(disconnect_resp.status(), StatusCode::OK);
    let disconnect_json: serde_json::Value = disconnect_resp.json().await.expect("disconnect json");
    assert_eq!(
        disconnect_json
            .get("ls_catalog_refreshed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), 5);

    let bodies = ls_refresh_bodies.lock().await;
    assert_eq!(bodies.len(), 5);
    assert!(bodies.iter().all(|b| b == r#"{"forceRefresh":true}"#));

    let _ = shutdown_tx.send(true);
    ui_srv.abort();
    ls_srv.abort();
    proxy_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_ls_catalog_refresh_fails_open_and_gates_on_platform_hybrid_and_reachability() {
    use companion_core::{
        Config, CsrfToken, HealthResponse, LsEndpoint, SqliteUsageSink, StatsSnapshot,
    };
    use companion_providers::LsClient;
    use std::num::NonZeroU16;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // Mock proxy.
    let mock_proxy_router = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(HealthResponse::ok(env!("CARGO_PKG_VERSION"))) }),
        )
        .route(
            "/api/stats",
            get(|| async { axum::Json(StatsSnapshot::default()) }),
        );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_port = proxy_listener.local_addr().expect("proxy addr").port();
    let proxy_srv = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, mock_proxy_router).await;
    });

    // Closed port for unreachable proxy test.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind closed");
    let closed_port = closed_listener.local_addr().expect("closed addr").port();
    drop(closed_listener);

    // Mock LS that can be switched between 200 and 500.
    let ls_hits = Arc::new(AtomicUsize::new(0));
    let ls_fail = Arc::new(AtomicBool::new(false));
    let hits_clone = Arc::clone(&ls_hits);
    let fail_clone = Arc::clone(&ls_fail);
    let mock_ls_router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetAvailableModels",
            post(move || {
                let hits = Arc::clone(&hits_clone);
                let fail = Arc::clone(&fail_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if fail.load(Ordering::SeqCst) {
                        (StatusCode::INTERNAL_SERVER_ERROR, "ls boom")
                    } else {
                        (StatusCode::OK, "{}")
                    }
                }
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

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let token = "tok-gate";

    async fn run_save_case(
        client: &reqwest::Client,
        token: &str,
        proxy_port: u16,
        hybrid_active: bool,
        platform: HostPlatform,
        ls_port: Option<u16>,
    ) -> serde_json::Value {
        let tmp = TempDir::new().expect("tmp");
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = Config::default();
        cfg.proxy.port = NonZeroU16::new(proxy_port).expect("non-zero");
        cfg.save_secure(&cfg_path).expect("save cfg");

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
            hybrid_active_override: Some(hybrid_active),
            ..UiServerOptions::default()
        };
        let ui = Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"));

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let collector = ls_port.map(|port| {
            let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
            let ls_client = LsClient::new(
                LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
                CsrfToken::parse("csrf-gate-test-1234").expect("csrf"),
            )
            .expect("ls client");
            crate::ls_collector::spawn_ls_collector(
                ls_client,
                sink,
                crate::ls_collector::LsCollectorConfig::default(),
                shutdown_rx,
            )
        });

        let router = build_sidecar_ui_router_with_ls_platform_override(
            ui,
            Some(token.to_string()),
            collector,
            Some(platform),
        );
        let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
        let ui_addr = ui_listener.local_addr().expect("ui addr");
        let ui_srv = tokio::spawn(async move {
            let _ = axum::serve(ui_listener, router).await;
        });
        tokio::task::yield_now().await;

        let resp = client
            .post(format!("http://{ui_addr}/_api/save_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"providers":{"gemini":{"default_model":"gemini-4-neon"}}}"#)
            .send()
            .await
            .expect("save_settings");
        assert_eq!(resp.status(), StatusCode::OK);
        let json: serde_json::Value = resp.json().await.expect("save json");
        assert_eq!(
            json["config"]["providers"]["gemini"]["default_model"].as_str(),
            Some("gemini-4-neon")
        );

        let _ = shutdown_tx.send(true);
        ui_srv.abort();
        json
    }

    // 1. Non-macOS platforms (Linux, Windows) skip LS RPC and omit ls_catalog_refreshed.
    for platform in [HostPlatform::Linux, HostPlatform::Windows] {
        let json = run_save_case(&client, token, proxy_port, true, platform, Some(ls_port)).await;
        assert!(json.get("ls_catalog_refreshed").is_none());
    }
    assert_eq!(ls_hits.load(Ordering::SeqCst), 0);

    // 2. macOS with !hybrid_active skips LS RPC and omits ls_catalog_refreshed.
    let not_hybrid = run_save_case(
        &client,
        token,
        proxy_port,
        false,
        HostPlatform::Macos,
        Some(ls_port),
    )
    .await;
    assert!(not_hybrid.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 0);

    // 3. macOS with unreachable proxy skips LS RPC and omits ls_catalog_refreshed.
    let offline = run_save_case(
        &client,
        token,
        closed_port,
        true,
        HostPlatform::Macos,
        Some(ls_port),
    )
    .await;
    assert!(offline.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 0);

    // 4. macOS with missing ls_collector succeeds and omits ls_catalog_refreshed.
    let no_ls = run_save_case(&client, token, proxy_port, true, HostPlatform::Macos, None).await;
    assert!(no_ls.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 0);

    // 5. macOS with LS returning HTTP 500 is non-fatal: save returns 200 OK and omits ls_catalog_refreshed.
    ls_fail.store(true, Ordering::SeqCst);
    let ls_err = run_save_case(
        &client,
        token,
        proxy_port,
        true,
        HostPlatform::Macos,
        Some(ls_port),
    )
    .await;
    assert!(ls_err.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);

    ls_srv.abort();
    proxy_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_ui_opencode_go_endpoints_enforce_auth_ct_unknown_fields_and_ls_refresh_gating() {
    use companion_core::{
        Config, CsrfToken, HealthResponse, LsEndpoint, SqliteUsageSink, StatsSnapshot,
    };
    use companion_providers::LsClient;
    use std::num::NonZeroU16;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Mock proxy.
    let mock_proxy_router = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(HealthResponse::ok(env!("CARGO_PKG_VERSION"))) }),
        )
        .route(
            "/api/stats",
            get(|| async { axum::Json(StatsSnapshot::default()) }),
        );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_port = proxy_listener.local_addr().expect("proxy addr").port();
    let proxy_srv = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, mock_proxy_router).await;
    });

    // Closed port for unreachable proxy test.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind closed");
    let closed_port = closed_listener.local_addr().expect("closed addr").port();
    drop(closed_listener);

    // 2. Mock LS recording GetAvailableModels calls.
    let ls_hits = Arc::new(AtomicUsize::new(0));
    let ls_bodies = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let hits_clone = Arc::clone(&ls_hits);
    let bodies_clone = Arc::clone(&ls_bodies);
    let mock_ls_router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetAvailableModels",
            post(move |body: axum::body::Bytes| {
                let hits = Arc::clone(&hits_clone);
                let bodies = Arc::clone(&bodies_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    bodies
                        .lock()
                        .await
                        .push(String::from_utf8_lossy(&body).to_string());
                    (StatusCode::OK, "{}")
                }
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

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let token = "tok-opencode-go";

    // Helper spinning up an isolated sidecar UI server with given gating parameters.
    async fn spawn_ocgo_ui(
        token: &str,
        proxy_port: u16,
        hybrid_active: bool,
        platform: HostPlatform,
        ls_port: Option<u16>,
    ) -> (
        SocketAddr,
        TempDir,
        tokio::sync::watch::Sender<bool>,
        tokio::task::JoinHandle<()>,
    ) {
        let tmp = TempDir::new().expect("tmp");
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = Config::default();
        cfg.proxy.port = NonZeroU16::new(proxy_port).expect("non-zero");
        cfg.save_secure(&cfg_path).expect("save cfg");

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
            hybrid_active_override: Some(hybrid_active),
            ..UiServerOptions::default()
        };
        let ui = Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"));

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let collector = ls_port.map(|port| {
            let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
            let ls_client = LsClient::new(
                LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
                CsrfToken::parse("csrf-ocgo-gate-test-1234").expect("csrf"),
            )
            .expect("ls client");
            crate::ls_collector::spawn_ls_collector(
                ls_client,
                sink,
                crate::ls_collector::LsCollectorConfig::default(),
                shutdown_rx,
            )
        });

        let router = build_sidecar_ui_router_with_ls_platform_override(
            ui,
            Some(token.to_string()),
            collector,
            Some(platform),
        );
        let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
        let ui_addr = ui_listener.local_addr().expect("ui addr");
        let ui_srv = tokio::spawn(async move {
            let _ = axum::serve(ui_listener, router).await;
        });
        tokio::task::yield_now().await;
        (ui_addr, tmp, shutdown_tx, ui_srv)
    }

    // A. Auth (401 missing + wrong token), Content-Type (415), and deny_unknown_fields (400)
    // across all three /_api/*_opencode_go endpoints, plus happy-path get/save/test on macOS ready.
    let (ready_addr, _ready_tmp, ready_tx, ready_srv) =
        spawn_ocgo_ui(token, proxy_port, true, HostPlatform::Macos, Some(ls_port)).await;

    for endpoint in [
        "/_api/get_opencode_go",
        "/_api/save_opencode_go",
        "/_api/test_opencode_go",
    ] {
        let missing_tok = client
            .post(format!("http://{ready_addr}{endpoint}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("missing token");
        assert_eq!(
            missing_tok.status(),
            StatusCode::UNAUTHORIZED,
            "{endpoint} missing token -> 401"
        );

        let wrong_tok = client
            .post(format!("http://{ready_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, "wrong-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("wrong token");
        assert_eq!(
            wrong_tok.status(),
            StatusCode::UNAUTHORIZED,
            "{endpoint} wrong token -> 401"
        );

        let wrong_ct = client
            .post(format!("http://{ready_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("wrong ct");
        assert_eq!(
            wrong_ct.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{endpoint} wrong content-type -> 415"
        );

        let unknown = client
            .post(format!("http://{ready_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"unknown_field":true}"#)
            .send()
            .await
            .expect("unknown field");
        assert_eq!(
            unknown.status(),
            StatusCode::BAD_REQUEST,
            "{endpoint} unknown field -> 400"
        );
    }
    assert_eq!(ls_hits.load(Ordering::SeqCst), 0);

    // GET status omits ls_catalog_refreshed and never triggers LS refresh.
    let get_resp = client
        .post(format!("http://{ready_addr}/_api/get_opencode_go"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("get_opencode_go");
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_json: serde_json::Value = get_resp.json().await.expect("get json");
    assert_eq!(get_json["api_key_configured"].as_bool(), Some(false));
    assert!(get_json.get("ls_catalog_refreshed").is_none());

    // TEST without API key returns 200 ok=false.
    let test_resp = client
        .post(format!("http://{ready_addr}/_api/test_opencode_go"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("test_opencode_go");
    assert_eq!(test_resp.status(), StatusCode::OK);
    let test_json: serde_json::Value = test_resp.json().await.expect("test json");
    assert_eq!(test_json["ok"].as_bool(), Some(false));

    // No-op SAVE ({}) skips LS refresh and omits ls_catalog_refreshed.
    let noop_resp = client
        .post(format!("http://{ready_addr}/_api/save_opencode_go"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("noop save");
    assert_eq!(noop_resp.status(), StatusCode::OK);
    let noop_json: serde_json::Value = noop_resp.json().await.expect("noop json");
    assert!(noop_json.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 0);

    // B. macOS + hybrid_active=true + reachable proxy -> refreshes LS catalog & sets ls_catalog_refreshed=true.
    let save_resp = client
        .post(format!("http://{ready_addr}/_api/save_opencode_go"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"api_key":{"set":"sk-ocgo-sidecar-secret-1234"},"enabled_models":["glm-5.4"]}"#)
        .send()
        .await
        .expect("ready save");
    assert_eq!(save_resp.status(), StatusCode::OK);
    let save_raw = save_resp.text().await.expect("save text");
    assert!(
        !save_raw.contains("sk-ocgo-sidecar-secret-1234"),
        "save_opencode_go must never echo plaintext API key"
    );
    let save_json: serde_json::Value = serde_json::from_str(&save_raw).expect("save json");
    assert_eq!(save_json["api_key_configured"].as_bool(), Some(true));
    assert_eq!(
        save_json
            .get("ls_catalog_refreshed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        ls_bodies.lock().await.as_slice(),
        &[r#"{"forceRefresh":true}"#.to_string()]
    );

    let _ = ready_tx.send(true);
    ready_srv.abort();

    // C. Gating negative cases: hybrid_active=false, unreachable proxy, non-macOS (Linux, Windows).
    for (label, p_port, hybrid, platform) in [
        (
            "macos hybrid_active=false",
            proxy_port,
            false,
            HostPlatform::Macos,
        ),
        (
            "macos proxy unreachable",
            closed_port,
            true,
            HostPlatform::Macos,
        ),
        ("linux", proxy_port, true, HostPlatform::Linux),
        ("windows", proxy_port, true, HostPlatform::Windows),
    ] {
        let (addr, _tmp, tx, srv) =
            spawn_ocgo_ui(token, p_port, hybrid, platform, Some(ls_port)).await;
        let resp = client
            .post(format!("http://{addr}/_api/save_opencode_go"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"enabled_models":["glm-5.4"]}"#)
            .send()
            .await
            .expect("gated save");
        assert_eq!(resp.status(), StatusCode::OK, "{label}");
        let json: serde_json::Value = resp.json().await.expect("gated json");
        assert!(
            json.get("ls_catalog_refreshed").is_none(),
            "{label} must omit ls_catalog_refreshed: {json}"
        );
        let _ = tx.send(true);
        srv.abort();
    }
    assert_eq!(
        ls_hits.load(Ordering::SeqCst),
        1,
        "gated cases must not call LS GetAvailableModels"
    );

    ls_srv.abort();
    proxy_srv.abort();
}
