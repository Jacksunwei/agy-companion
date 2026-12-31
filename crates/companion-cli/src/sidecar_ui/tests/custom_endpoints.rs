use std::num::NonZeroU16;
use std::sync::atomic::{AtomicUsize, Ordering};

use companion_core::{
    Config, CsrfToken, HealthResponse, LsEndpoint, SqliteUsageSink, StatsSnapshot,
};
use companion_providers::LsClient;

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_custom_endpoints_enforce_s2_s7_guards_conversation_scope_and_ls_refresh() {
    // 1. Mock proxy.
    let mock_proxy = Router::new()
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
        let _ = axum::serve(proxy_listener, mock_proxy).await;
    });

    // 2. Mock LS recording GetAvailableModels calls.
    let ls_hits = Arc::new(AtomicUsize::new(0));
    let ls_hits_clone = Arc::clone(&ls_hits);
    let mock_ls = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetAvailableModels",
            post(move || {
                let hits = Arc::clone(&ls_hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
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
        let _ = axum::serve(ls_listener, mock_ls).await;
    });

    // 3. Mock upstream OpenAI-compatible server.
    let mock_upstream = Router::new().route(
        "/v1/models",
        get(|headers: axum::http::HeaderMap| async move {
            let auth = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok());
            if auth != Some("Bearer sk-sidecar-custom-9999") {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"error":"RAW_UPSTREAM_BODY_DO_NOT_LEAK"}"#.to_string(),
                );
            }
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"data":[{"id":"deepseek-chat"},{"id":"deepseek-reasoner"}]}"#.to_string(),
            )
        }),
    );
    let upstream_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream");
    let upstream_addr = upstream_listener.local_addr().expect("upstream addr");
    let upstream_srv = tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, mock_upstream).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    seed_usage_rows(&usage_dir, SESSION_USAGE_TEST_CONV, 2);
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    cfg.proxy.port = NonZeroU16::new(proxy_port).expect("non-zero");
    cfg.usage_dir = Some(usage_dir.clone());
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
        hybrid_active_override: Some(true),
        ..UiServerOptions::default()
    };
    let ui = Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"));
    let sink = Arc::new(SqliteUsageSink::new(&usage_dir).expect("sink"));
    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
        CsrfToken::parse("csrf-custom-sidecar-test-123").expect("csrf"),
    )
    .expect("ls client");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let collector = crate::ls_collector::spawn_ls_collector(
        ls_client,
        sink,
        crate::ls_collector::LsCollectorConfig::default(),
        shutdown_rx,
    );

    let token = "tok-custom-endpoints";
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

    // 1. S2/S7 guards across all 4 endpoints: 401 (missing & invalid token), 405 GET, 415, 400 deny_unknown_fields, 413 > 64 KiB.
    let oversized_body = "x".repeat(MAX_SIDECAR_API_BODY_BYTES + 128);
    let unknown_bodies = [
        (
            "/_api/save_custom_endpoint",
            r#"{"id":"gw","name":"GW","base_url":"http://127.0.0.1:4000","unknown":1}"#,
        ),
        ("/_api/delete_custom_endpoint", r#"{"id":"gw","unknown":1}"#),
        (
            "/_api/discover_custom_models",
            r#"{"base_url":"http://127.0.0.1:4000","unknown":1}"#,
        ),
        (
            "/_api/test_custom_endpoint",
            r#"{"base_url":"http://127.0.0.1:4000","unknown":1}"#,
        ),
    ];
    for (endpoint, unknown_body) in unknown_bodies {
        let unauth = client
            .post(format!("http://{ui_addr}{endpoint}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("unauth");
        assert_eq!(
            unauth.status(),
            StatusCode::UNAUTHORIZED,
            "{endpoint} missing token 401"
        );

        let invalid_tok = client
            .post(format!("http://{ui_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, "wrong-sidecar-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("invalid_tok");
        assert_eq!(
            invalid_tok.status(),
            StatusCode::UNAUTHORIZED,
            "{endpoint} invalid token 401"
        );

        let get_method = client
            .get(format!("http://{ui_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .send()
            .await
            .expect("get_method");
        assert_eq!(
            get_method.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{endpoint} GET 405"
        );

        let wrong_ct = client
            .post(format!("http://{ui_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("wrong_ct");
        assert_eq!(
            wrong_ct.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{endpoint} 415"
        );

        let unknown = client
            .post(format!("http://{ui_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(unknown_body)
            .send()
            .await
            .expect("unknown");
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST, "{endpoint} 400");

        let too_big = client
            .post(format!("http://{ui_addr}{endpoint}"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(oversized_body.clone())
            .send()
            .await
            .expect("too_big");
        assert_eq!(
            too_big.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{endpoint} 413"
        );
    }

    // 2. Discover & test with transient key; verify 401 sanitized.
    let base_url = format!("http://{upstream_addr}");
    let disc_resp = client
        .post(format!("http://{ui_addr}/_api/discover_custom_models"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "base_url": base_url,
                "api_key": { "set": "sk-sidecar-custom-9999" }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("discover");
    assert_eq!(disc_resp.status(), StatusCode::OK);
    let disc_json: serde_json::Value = disc_resp.json().await.expect("disc json");
    assert_eq!(disc_json["supported"], true);
    assert_eq!(disc_json["models"].as_array().map(Vec::len), Some(2));

    let bad_test_resp = client
        .post(format!("http://{ui_addr}/_api/test_custom_endpoint"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "base_url": base_url,
                "api_key": { "set": "sk-wrong-key" }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("test bad");
    assert_eq!(bad_test_resp.status(), StatusCode::OK);
    let bad_test_raw = bad_test_resp.text().await.expect("bad test text");
    assert!(!bad_test_raw.contains("RAW_UPSTREAM_BODY_DO_NOT_LEAK"));
    let bad_test_json: serde_json::Value =
        serde_json::from_str(&bad_test_raw).expect("bad test json");
    assert_eq!(bad_test_json["ok"], false);

    // 3. save_custom_endpoint forwards conversation_id, redacts secret, refreshes LS catalog.
    let save_resp = client
        .post(format!("http://{ui_addr}/_api/save_custom_endpoint"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "id": "gw",
                "name": "Gateway",
                "base_url": base_url,
                "enabled": true,
                "enabled_models": ["deepseek-chat"],
                "api_key": { "set": "sk-sidecar-custom-9999" },
                "conversation_id": SESSION_USAGE_TEST_CONV
            })
            .to_string(),
        )
        .send()
        .await
        .expect("save_custom_endpoint");
    assert_eq!(save_resp.status(), StatusCode::OK);
    let save_raw = save_resp.text().await.expect("save text");
    assert!(!save_raw.contains("sk-sidecar-custom-9999"));
    let save_json: serde_json::Value = serde_json::from_str(&save_raw).expect("save json");
    assert_eq!(save_json["ls_catalog_refreshed"], true);
    assert_eq!(save_json["session_usage"]["totals"]["requests"], 2);
    assert_eq!(
        save_json["config"]["providers"]["custom_endpoints"][0]["api_key_configured"],
        true
    );
    assert_eq!(ls_hits.load(Ordering::SeqCst), 1);

    // 4. test_custom_endpoint with stored key (`id: "gw"`, `api_key` omitted) succeeds.
    let stored_test_resp = client
        .post(format!("http://{ui_addr}/_api/test_custom_endpoint"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "id": "gw",
                "base_url": base_url
            })
            .to_string(),
        )
        .send()
        .await
        .expect("test stored");
    assert_eq!(stored_test_resp.status(), StatusCode::OK);
    let stored_test_json: serde_json::Value = stored_test_resp.json().await.expect("stored json");
    assert_eq!(stored_test_json["ok"], true);
    assert_eq!(stored_test_json["models_found"], 2);

    // 5. save_settings with providers.custom_endpoints triggers LS refresh.
    let settings_save_resp = client
        .post(format!("http://{ui_addr}/_api/save_settings"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "providers": {
                    "custom_endpoints": [{
                        "id": "gw",
                        "name": "Gateway Updated",
                        "base_url": format!("{base_url}/v1"),
                        "enabled": true,
                        "enabled_models": ["deepseek-reasoner"]
                    }]
                }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("save_settings custom_endpoints");
    assert_eq!(settings_save_resp.status(), StatusCode::OK);
    let settings_save_json: serde_json::Value =
        settings_save_resp.json().await.expect("settings json");
    assert_eq!(settings_save_json["ls_catalog_refreshed"], true);
    assert_eq!(ls_hits.load(Ordering::SeqCst), 2);

    // 6. delete_custom_endpoint forwards conversation_id and refreshes LS catalog.
    let del_resp = client
        .post(format!("http://{ui_addr}/_api/delete_custom_endpoint"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "id": "gw",
                "conversation_id": SESSION_USAGE_TEST_CONV
            })
            .to_string(),
        )
        .send()
        .await
        .expect("delete_custom_endpoint");
    assert_eq!(del_resp.status(), StatusCode::OK);
    let del_json: serde_json::Value = del_resp.json().await.expect("del json");
    assert_eq!(del_json["ls_catalog_refreshed"], true);
    assert_eq!(del_json["session_usage"]["totals"]["requests"], 2);
    assert!(
        del_json["config"]["providers"]["custom_endpoints"].is_null()
            || del_json["config"]["providers"]["custom_endpoints"]
                .as_array()
                .is_some_and(Vec::is_empty)
    );
    assert_eq!(ls_hits.load(Ordering::SeqCst), 3);

    let _ = shutdown_tx.send(true);
    ui_srv.abort();
    upstream_srv.abort();
    ls_srv.abort();
    proxy_srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_http_save_rollback_and_delete_ordering_preserve_existing_key() {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreDirMode(std::path::PathBuf);
    impl Drop for RestoreDirMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    let tmp = TempDir::new().expect("tmp");
    let cfg_dir = tmp.path().join("ro_sidecar_cfg");
    std::fs::create_dir_all(&cfg_dir).expect("mkdir");
    let cfg_path = cfg_dir.join("config.json");
    Config::default().save_secure(&cfg_path).expect("save cfg");

    let ui = Arc::new(
        CompanionUiServer::with_options(
            cfg_path.clone(),
            UiServerOptions {
                ui_html_source: UiHtmlSource::Fixed(None),
                env_api_key_fallback: false,
                ..UiServerOptions::default()
            },
        )
        .expect("ui"),
    );
    let token = "tok-rollback";
    let router = build_sidecar_ui_router(ui, Some(token.to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let seed_resp = client
        .post(format!("http://{addr}/_api/save_custom_endpoint"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "id": "gw",
                "name": "Gateway",
                "base_url": "https://api.example.com/v1",
                "enabled": true,
                "api_key": { "set": "sk-http-k1-original" }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("seed");
    assert_eq!(seed_resp.status(), StatusCode::OK);

    let auth_store = companion_core::FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let _guard = RestoreDirMode(cfg_dir.clone());
    std::fs::set_permissions(&cfg_dir, std::fs::Permissions::from_mode(0o500)).expect("chmod 0500");

    // 1. Update key K1 -> K2 fails on read-only config dir -> K1 restored in auth/custom-endpoints.json.
    let update_resp = client
        .post(format!("http://{addr}/_api/save_custom_endpoint"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            serde_json::json!({
                "id": "gw",
                "name": "Gateway Updated",
                "base_url": "https://api.example.com/v1",
                "enabled": true,
                "api_key": { "set": "sk-http-k2-mutated" }
            })
            .to_string(),
        )
        .send()
        .await
        .expect("update fail");
    assert_eq!(update_resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        auth_store
            .load_custom_endpoints_credentials()
            .expect("reload")
            .expect("creds")
            .get("gw")
            .expect("gw key")
            .expose(),
        "sk-http-k1-original"
    );

    // 2. Delete fails on read-only config dir -> K1 NOT deleted prematurely.
    let del_resp = client
        .post(format!("http://{addr}/_api/delete_custom_endpoint"))
        .header(SIDECAR_TOKEN_HEADER, token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "id": "gw" }).to_string())
        .send()
        .await
        .expect("delete fail");
    assert_eq!(del_resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        auth_store
            .load_custom_endpoints_credentials()
            .expect("reload")
            .expect("creds")
            .get("gw")
            .expect("gw key")
            .expose(),
        "sk-http-k1-original"
    );

    srv.abort();
}
