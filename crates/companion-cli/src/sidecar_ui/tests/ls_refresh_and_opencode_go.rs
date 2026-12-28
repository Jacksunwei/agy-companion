use super::*;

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
        r#"{"providers":{"codex":{"compaction_window":500000}}}"#,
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
    assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), 4);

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
    assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), 5);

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
    assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), 6);

    let bodies = ls_refresh_bodies.lock().await;
    assert_eq!(bodies.len(), 6);
    assert!(bodies.iter().all(|b| b == r#"{"forceRefresh":true}"#));
    drop(bodies);

    // 5. Boundary & null-reset checks on /_api/save_settings for codex.compaction_window:
    //    64000 (min) and 783700 (max) and null (reset to None) succeed & trigger LS refresh;
    //    0, 783701, and "258k" reject with 400 Bad Request without triggering LS refresh.
    let mut expected_ls_hits = 6usize;
    for (payload, expected_window) in [
        (
            r#"{"providers":{"codex":{"compaction_window":64000}}}"#,
            Some(64_000u64),
        ),
        (
            r#"{"providers":{"codex":{"compaction_window":783700}}}"#,
            Some(783_700u64),
        ),
        (
            r#"{"providers":{"codex":{"compaction_window":null}}}"#,
            None,
        ),
    ] {
        let resp = client
            .post(format!("http://{ui_addr}/_api/save_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .expect("boundary compaction save");
        assert_eq!(resp.status(), StatusCode::OK, "expected 200 for {payload}");
        let json: serde_json::Value = resp.json().await.expect("boundary save json");
        assert_eq!(
            json["config"]["providers"]["codex"]
                .get("compaction_window")
                .and_then(|v| v.as_u64()),
            expected_window,
            "unexpected compaction_window for {payload}"
        );
        assert_eq!(
            json.get("ls_catalog_refreshed").and_then(|v| v.as_bool()),
            Some(true),
            "compaction save/reset {payload} must trigger LS refresh"
        );
        expected_ls_hits += 1;
        assert_eq!(ls_refresh_hits.load(Ordering::SeqCst), expected_ls_hits);
    }

    for invalid_payload in [
        r#"{"providers":{"codex":{"compaction_window":0}}}"#,
        r#"{"providers":{"codex":{"compaction_window":783701}}}"#,
        r#"{"providers":{"codex":{"compaction_window":"258k"}}}"#,
    ] {
        let resp = client
            .post(format!("http://{ui_addr}/_api/save_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(invalid_payload)
            .send()
            .await
            .expect("invalid compaction save");
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {invalid_payload}"
        );
        assert_eq!(
            ls_refresh_hits.load(Ordering::SeqCst),
            expected_ls_hits,
            "rejected save {invalid_payload} must not trigger LS refresh"
        );
    }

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

    // 1. Linux triggers LS RPC and sets ls_catalog_refreshed=true; Windows skips and omits it.
    let linux_json = run_save_case(
        &client,
        token,
        proxy_port,
        true,
        HostPlatform::Linux,
        Some(ls_port),
    )
    .await;
    assert_eq!(
        linux_json
            .get("ls_catalog_refreshed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);

    let windows_json = run_save_case(
        &client,
        token,
        proxy_port,
        true,
        HostPlatform::Windows,
        Some(ls_port),
    )
    .await;
    assert!(windows_json.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);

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
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);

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
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);

    // 4. macOS with missing ls_collector succeeds and omits ls_catalog_refreshed.
    let no_ls = run_save_case(&client, token, proxy_port, true, HostPlatform::Macos, None).await;
    assert!(no_ls.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);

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
    assert_eq!(ls_hits.load(Ordering::SeqCst), 2);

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

    // B2. Linux + hybrid_active=true + reachable proxy -> refreshes LS catalog & sets ls_catalog_refreshed=true.
    let (linux_addr, _linux_tmp, linux_tx, linux_srv) =
        spawn_ocgo_ui(token, proxy_port, true, HostPlatform::Linux, Some(ls_port)).await;
    let linux_resp = client
        .post(format!("http://{linux_addr}/_api/save_opencode_go"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"enabled_models":["glm-5.4"]}"#)
        .send()
        .await
        .expect("linux save");
    assert_eq!(linux_resp.status(), StatusCode::OK);
    let linux_json: serde_json::Value = linux_resp.json().await.expect("linux json");
    assert_eq!(
        linux_json
            .get("ls_catalog_refreshed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(ls_hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        ls_bodies.lock().await.as_slice(),
        &[
            r#"{"forceRefresh":true}"#.to_string(),
            r#"{"forceRefresh":true}"#.to_string(),
        ]
    );
    let _ = linux_tx.send(true);
    linux_srv.abort();

    // C. Gating negative cases: hybrid_active=false, unreachable proxy, Windows.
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
        2,
        "gated cases must not call LS GetAvailableModels"
    );

    ls_srv.abort();
    proxy_srv.abort();
}
