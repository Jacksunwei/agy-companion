use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::response::IntoResponse;
use companion_core::{
    AuthStore, Config, CsrfToken, FileAuthStore, HealthResponse, LsEndpoint, OpenCodeGoCredentials,
    SqliteUsageSink, StatsSnapshot,
};
use companion_providers::LsClient;
use companion_proxy::bridge::SidecarLsSnapshot;

use super::*;
use crate::sidecar_ui::ls_snapshot::{
    SidecarSnapshotDiscoveryInfo, cleanup_stale_sidecar_snapshot_files, sidecar_snapshot_path,
    write_sidecar_snapshot_file,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ls_snapshot_enforces_token_separation_strips_email_and_shares_ocgo_cache() {
    let usage_hits = Arc::new(AtomicUsize::new(0));
    let usage_hits_srv = Arc::clone(&usage_hits);
    let ocgo_percent = Arc::new(AtomicUsize::new(42));
    let ocgo_percent_srv = Arc::clone(&ocgo_percent);

    // 1. Mock proxy + OpenCode Go /v1/usage server.
    let mock_proxy_and_ocgo = Router::new()
        .route(
            "/health",
            get(|| async { axum::Json(HealthResponse::ok(env!("CARGO_PKG_VERSION"))) }),
        )
        .route(
            "/api/stats",
            get(|| async { axum::Json(StatsSnapshot::default()) }),
        )
        .route(
            "/v1/usage",
            get(move || {
                let hits = Arc::clone(&usage_hits_srv);
                let pct = Arc::clone(&ocgo_percent_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let p = pct.load(Ordering::SeqCst);
                    axum::Json(serde_json::json!({
                        "usage": {
                            "rolling": { "status": "ok", "percent": p },
                            "weekly": { "status": "ok", "percent": 15 },
                            "monthly": { "status": "ok", "percent": 10 }
                        }
                    }))
                }
            }),
        );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_port = proxy_listener.local_addr().expect("proxy addr").port();
    let proxy_srv = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, mock_proxy_and_ocgo).await;
    });

    // 2. Mock LS serving GetCascadeModelConfigData, GetUserStatus (with email!), RetrieveUserQuotaSummary.
    let mock_ls = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetCascadeModelConfigData",
            post(|| async {
                axum::Json(serde_json::json!({
                    "clientModelConfigs": [
                        {
                            "label": "Claude Opus 5.5 (High)",
                            "modelOrAlias": { "model": "MODEL_PLACEHOLDER_M501" },
                            "provider": "MODEL_PROVIDER_ANTHROPIC",
                            "modelId": "claude-opus-5-5-high",
                            "quotaInfo": {
                                "remainingFraction": 0.65,
                                "resetTime": "2026-12-22T12:00:00Z"
                            },
                            "disabled": false
                        }
                    ]
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/GetUserStatus",
            post(|| async {
                axum::Json(serde_json::json!({
                    "userStatus": {
                        "email": "secret.user@example.invalid",
                        "userTier": { "id": "pro", "name": "Google AI Pro" }
                    }
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary",
            post(|| async {
                axum::Json(serde_json::json!({
                    "response": {
                        "groups": [{
                            "displayName": "Claude",
                            "buckets": [
                                { "window": "5h", "remainingFraction": 0.75, "resetTime": "2026-12-22T12:00:00Z" },
                                { "window": "weekly", "remainingFraction": 0.90, "resetTime": "2026-12-28T00:00:00Z" }
                            ]
                        }]
                    }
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
        let _ = axum::serve(ls_listener, mock_ls).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    cfg.proxy.port = std::num::NonZeroU16::new(proxy_port).expect("non-zero");
    cfg.providers.opencode_go.base_url = format!("http://127.0.0.1:{proxy_port}");
    cfg.providers.opencode_go.enabled_models = vec!["glm-5.4".to_string()];
    cfg.save_secure(&cfg_path).expect("save cfg");

    let auth_store: Arc<dyn AuthStore> =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("auth store"));
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse("sk-ocgo-secret-test-1234").unwrap())
        .expect("save ocgo creds");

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
        ..UiServerOptions::default()
    };
    let ui = Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"));
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let ls_csrf = "csrf-ls-snapshot-test-1234";
    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
        CsrfToken::parse(ls_csrf).expect("csrf"),
    )
    .expect("ls client");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let collector = crate::ls_collector::spawn_ls_collector(
        ls_client,
        sink,
        crate::ls_collector::LsCollectorConfig::default(),
        shutdown_rx,
    );

    let ui_token = "ui-token-secret-123";
    let bridge_token = "bridge-token-secret-456";
    let started_at_ms = 1_797_750_000_100;
    let router = build_sidecar_ui_router_with_token(
        ui,
        Some(ui_token.to_string()),
        Some(bridge_token.to_string()),
        started_at_ms,
        Some(Arc::clone(&auth_store)),
        Some(collector),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
    let ui_addr = ui_listener.local_addr().expect("ui addr");
    let ui_srv = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let snapshot_url = format!("http://{ui_addr}/_bridge/v1/ls-snapshot");

    // Token domain separation & method enforcement:
    assert_eq!(
        client.get(&snapshot_url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED,
        "missing Authorization header must return 401"
    );
    assert_eq!(
        client
            .get(&snapshot_url)
            .header(SIDECAR_TOKEN_HEADER, ui_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
        "X-Sidecar-Token must be rejected on /_bridge/v1/ls-snapshot"
    );
    assert_eq!(
        client
            .get(&snapshot_url)
            .header(header::AUTHORIZATION, format!("Bearer {ui_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
        "UI token as Bearer must be rejected on /_bridge/v1/ls-snapshot"
    );
    assert_eq!(
        client
            .get(&snapshot_url)
            .header(header::AUTHORIZATION, "Bearer wrong-bridge-token")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(&snapshot_url)
            .header(header::AUTHORIZATION, format!("Bearer {bridge_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        client
            .post(format!("http://{ui_addr}/_api/get_settings"))
            .header(header::AUTHORIZATION, format!("Bearer {bridge_token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
        "token must never unlock /_api/*"
    );

    // Authorized GET /_bridge/v1/ls-snapshot:
    let resp = client
        .get(&snapshot_url)
        .header(header::AUTHORIZATION, format!("Bearer {bridge_token}"))
        .send()
        .await
        .expect("bridge snapshot");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let raw_body = resp.text().await.expect("snapshot text");
    assert!(!raw_body.contains("secret.user@example.invalid"));
    assert!(!raw_body.contains(ui_token));
    assert!(!raw_body.contains(bridge_token));
    assert!(!raw_body.contains(ls_csrf));
    assert!(!raw_body.contains("sk-ocgo-secret-test-1234"));

    let snap: SidecarLsSnapshot = serde_json::from_str(&raw_body).expect("parse SidecarLsSnapshot");
    assert_eq!(snap.schema_version, 1);
    assert_eq!(snap.pid, std::process::id());
    assert_eq!(snap.started_at_ms, started_at_ms);
    assert!(snap.ls_connected);

    let sub = snap
        .antigravity_subscription
        .expect("redacted subscription");
    assert_eq!(sub.tier_name, "Google AI Pro");
    assert_eq!(sub.groups.len(), 1);

    let ocgo_first = snap.opencode_go_usage.expect("ocgo usage populated");
    assert_eq!(
        ocgo_first
            .usage
            .as_ref()
            .and_then(|u| u.rolling.as_ref())
            .map(|w| w.percent),
        Some(42)
    );
    assert_eq!(usage_hits.load(Ordering::SeqCst), 1);

    // Shared OpenCodeGoUsageCache: test_opencode_go updates the same cache read by /_bridge/v1/ls-snapshot,
    // and save_opencode_go key rotation invalidates it so the next /_bridge/v1/ls-snapshot fetches fresh!
    ocgo_percent.store(77, Ordering::SeqCst);
    let test_resp = client
        .post(format!("http://{ui_addr}/_api/test_opencode_go"))
        .header(SIDECAR_TOKEN_HEADER, ui_token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("test_opencode_go");
    assert_eq!(test_resp.status(), StatusCode::OK);
    assert_eq!(usage_hits.load(Ordering::SeqCst), 2);

    let snap_after_test: SidecarLsSnapshot = client
        .get(&snapshot_url)
        .header(header::AUTHORIZATION, format!("Bearer {bridge_token}"))
        .send()
        .await
        .expect("snapshot after test")
        .json()
        .await
        .expect("snapshot json");
    assert_eq!(
        snap_after_test
            .opencode_go_usage
            .as_ref()
            .and_then(|s| s.usage.as_ref())
            .and_then(|u| u.rolling.as_ref())
            .map(|w| w.percent),
        Some(77)
    );
    // Cache hit (no extra /v1/usage request because test_opencode_go populated the shared cache).
    assert_eq!(usage_hits.load(Ordering::SeqCst), 2);

    // Rotate key via save_opencode_go -> invalidates shared cache -> next snapshot re-fetches!
    ocgo_percent.store(91, Ordering::SeqCst);
    let save_resp = client
        .post(format!("http://{ui_addr}/_api/save_opencode_go"))
        .header(SIDECAR_TOKEN_HEADER, ui_token)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"api_key":{"set":"sk-ocgo-rotated-test-5678"}}"#)
        .send()
        .await
        .expect("save_opencode_go");
    assert_eq!(save_resp.status(), StatusCode::OK);

    let snap_after_save: SidecarLsSnapshot = client
        .get(&snapshot_url)
        .header(header::AUTHORIZATION, format!("Bearer {bridge_token}"))
        .send()
        .await
        .expect("snapshot after save")
        .json()
        .await
        .expect("snapshot json");
    assert_eq!(
        snap_after_save
            .opencode_go_usage
            .as_ref()
            .and_then(|s| s.usage.as_ref())
            .and_then(|u| u.rolling.as_ref())
            .map(|w| w.percent),
        Some(91)
    );
    assert_eq!(usage_hits.load(Ordering::SeqCst), 3);

    let _ = shutdown_tx.send(true);
    ui_srv.abort();
    ls_srv.abort();
    proxy_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ls_snapshot_fails_closed_when_token_unconfigured() {
    let tmp = TempDir::new().expect("tmp");
    let ui = isolated_ui_server(&tmp);
    let router = build_sidecar_ui_router(ui, Some("ui-only-token".to_string()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let resp = client
        .get(format!("http://{addr}/_bridge/v1/ls-snapshot"))
        .header(SIDECAR_TOKEN_HEADER, "ui-only-token")
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    srv.abort();
}

#[test]
fn sidecar_snapshot_file_0600_symlink_rejection_stale_cleanup_and_guard_drop() {
    let tmp = TempDir::new().expect("tmp");
    let dir = tmp.path().join("runtime");
    let self_pid = std::process::id();

    let info1 = SidecarSnapshotDiscoveryInfo {
        schema_version: 1,
        pid: self_pid,
        port: 41_111,
        token: "a".repeat(64),
        ls_address: Some("127.0.0.1:50001".to_string()),
        started_at_ms: 1_000,
        version: "0.5.7-dev.0".to_string(),
    };
    let guard1 = write_sidecar_snapshot_file(&dir, &info1).expect("write sidecar-snapshot 1");
    let snapshot_path = guard1.path().to_path_buf();
    assert!(snapshot_path.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&snapshot_path)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Replacing with a newer started_at_ms preserves the newer file when guard1 drops.
    let info2 = SidecarSnapshotDiscoveryInfo {
        started_at_ms: 2_000,
        port: 41_112,
        ..info1.clone()
    };
    let guard2 = write_sidecar_snapshot_file(&dir, &info2).expect("write sidecar-snapshot 2");
    drop(guard1);
    assert!(
        snapshot_path.is_file(),
        "stale guard1 drop must not unlink newer (pid, started_at_ms)"
    );
    drop(guard2);
    assert!(
        !snapshot_path.exists(),
        "matching guard2 drop must unlink sidecar-snapshot file"
    );

    // Dead PID cleanup removes stale dead-PID regular files, preserves live self PID.
    let dead_path = sidecar_snapshot_path(&dir, 99_999_999);
    std::fs::write(&dead_path, r#"{"schema_version":1,"pid":99999999,"port":1234,"token":"tok","started_at_ms":1,"version":"0.5.6"}"#).expect("write dead");
    let live_guard = write_sidecar_snapshot_file(&dir, &info1).expect("write live");
    cleanup_stale_sidecar_snapshot_files(&dir);
    assert!(
        !dead_path.exists(),
        "dead-PID sidecar-snapshot file must be cleaned up"
    );
    assert!(
        live_guard.path().is_file(),
        "live self-PID sidecar-snapshot file must remain"
    );
    drop(live_guard);

    // Symlink rejection on write and stale cleanup.
    #[cfg(unix)]
    {
        let victim = tmp.path().join("victim.txt");
        std::fs::write(&victim, "keep-me").expect("victim");
        let sym_path = sidecar_snapshot_path(&dir, self_pid);
        std::os::unix::fs::symlink(&victim, &sym_path).expect("symlink");
        assert!(
            write_sidecar_snapshot_file(&dir, &info1).is_err(),
            "write_sidecar_snapshot_file must reject symlink"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me");

        let dead_sym = sidecar_snapshot_path(&dir, 99_999_998);
        std::os::unix::fs::symlink(&victim, &dead_sym).expect("dead symlink");
        cleanup_stale_sidecar_snapshot_files(&dir);
        assert!(
            std::fs::symlink_metadata(&dead_sym).is_ok(),
            "cleanup must never unlink symlinks"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_subscription_cache_uses_wall_clock_ttl_and_handles_backward_clock_jump() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let fail = Arc::new(AtomicBool::new(false));
    let fail_srv = Arc::clone(&fail);

    let mock_ls = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetUserStatus",
            post(move || {
                let hits = Arc::clone(&hits_srv);
                let fail = Arc::clone(&fail_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if fail.load(Ordering::SeqCst) {
                        (StatusCode::INTERNAL_SERVER_ERROR, "err").into_response()
                    } else {
                        axum::Json(serde_json::json!({
                            "userStatus": { "userTier": { "name": "Pro" } }
                        }))
                        .into_response()
                    }
                }
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary",
            post(|| async {
                axum::Json(serde_json::json!({
                    "response": {
                        "groups": [{
                            "displayName": "Gemini",
                            "buckets": [{ "window": "5h", "remainingFraction": 0.8 }]
                        }]
                    }
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_ls).await;
    });
    tokio::task::yield_now().await;

    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse("csrf-sub-cache-test-1234").expect("csrf"),
    )
    .expect("ls");
    let cache = Arc::new(AntigravitySubscriptionCache::with_ttls(
        ls_client,
        Duration::from_secs(60),
        Duration::from_secs(15),
    ));

    assert_eq!(cache.fetched_at_ms(), None);
    let (sub, state) = cache
        .get_or_refresh_bounded(Duration::from_millis(500))
        .await;
    assert_eq!(
        state,
        Some(companion_ui::AntigravitySubscriptionState::Ready)
    );
    assert_eq!(sub.unwrap().tier_name, "Pro");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(cache.fetched_at_ms().is_some());

    // Subsequent call within TTL does not hit LS.
    let (_, _) = cache
        .get_or_refresh_bounded(Duration::from_millis(500))
        .await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Backward clock jump (fetched_at_ms in future relative to now) forces stale refresh.
    let fetched = cache.fetched_at_ms().expect("fetched_at_ms");
    cache.set_fetched_at_ms_for_test(Some(fetched.saturating_add(120_000)));
    let (_, _) = cache
        .get_or_refresh_bounded(Duration::from_millis(500))
        .await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "backward clock jump must treat cache as stale"
    );

    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ls_snapshot_reports_ls_connected_false_on_401_or_missing_collector_and_redacts_debug_token()
 {
    use companion_proxy::bridge::AntigravitySubscriptionState as BridgeSubState;

    // 1. SidecarSnapshotDiscoveryInfo Debug implementation redacts token.
    let secret_tok = "super-secret-sidecar-discovery-token-9999";
    let info = SidecarSnapshotDiscoveryInfo {
        schema_version: 1,
        pid: 42,
        port: 41_111,
        token: secret_tok.to_string(),
        ls_address: Some("127.0.0.1:50001".to_string()),
        started_at_ms: 1_000,
        version: "0.5.8-dev.1".to_string(),
    };
    let debug_str = format!("{info:?}");
    assert!(debug_str.contains("<redacted>"));
    assert!(!debug_str.contains(secret_tok));

    // 2. When LS returns 401 Unauthenticated, AntigravitySubscriptionCache surfaces Unavailable
    //    and /_bridge/v1/ls-snapshot reports ls_connected == false.
    let mock_ls_401 = Router::new().fallback(|| async { StatusCode::UNAUTHORIZED });
    let ls_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ls");
    let ls_port = ls_listener.local_addr().expect("ls addr").port();
    let ls_srv = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, mock_ls_401).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let ui = isolated_ui_server(&tmp);
    let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
        CsrfToken::parse("csrf-unauth-test-1234").expect("csrf"),
    )
    .expect("ls client");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let collector = crate::ls_collector::spawn_ls_collector(
        ls_client,
        sink,
        crate::ls_collector::LsCollectorConfig::default(),
        shutdown_rx,
    );

    let bridge_token = "bridge-token-unauth-test";
    let router_with_401_ls = build_sidecar_ui_router_with_token(
        Arc::clone(&ui),
        Some("ui-token".to_string()),
        Some(bridge_token.to_string()),
        1_000,
        None,
        Some(collector),
    );
    let listener_401 = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr_401 = listener_401.local_addr().expect("addr");
    let srv_401 = tokio::spawn(async move {
        let _ = axum::serve(listener_401, router_with_401_ls).await;
    });
    tokio::task::yield_now().await;

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let snap_401: SidecarLsSnapshot = client
        .get(format!("http://{addr_401}/_bridge/v1/ls-snapshot"))
        .header(header::AUTHORIZATION, format!("Bearer {bridge_token}"))
        .send()
        .await
        .expect("send")
        .json()
        .await
        .expect("json");
    assert!(!snap_401.ls_connected);
    assert_eq!(
        snap_401.antigravity_subscription_state,
        Some(BridgeSubState::Unavailable)
    );

    // 3. When ls_collector is absent (None), /_bridge/v1/ls-snapshot reports ls_connected == false.
    let router_no_collector = build_sidecar_ui_router_with_token(
        ui,
        Some("ui-token".to_string()),
        Some(bridge_token.to_string()),
        1_000,
        None,
        None,
    );
    let listener_none = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr_none = listener_none.local_addr().expect("addr");
    let srv_none = tokio::spawn(async move {
        let _ = axum::serve(listener_none, router_no_collector).await;
    });
    tokio::task::yield_now().await;

    let snap_none: SidecarLsSnapshot = client
        .get(format!("http://{addr_none}/_bridge/v1/ls-snapshot"))
        .header(header::AUTHORIZATION, format!("Bearer {bridge_token}"))
        .send()
        .await
        .expect("send")
        .json()
        .await
        .expect("json");
    assert!(!snap_none.ls_connected);

    let _ = shutdown_tx.send(true);
    srv_none.abort();
    srv_401.abort();
    ls_srv.abort();
}
