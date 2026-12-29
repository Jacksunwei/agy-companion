use std::num::NonZeroU16;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use companion_core::{
    Config, CsrfToken, HealthResponse, HostPlatform, LsEndpoint, SqliteUsageSink, StatsSnapshot,
};
use companion_providers::LsClient;
use companion_ui::types::HostSurface;
use tokio::net::TcpListener;

use super::*;
use crate::process::HostKind;
use crate::reopen::{
    AntigravityMain, REOPEN_UNSUPPORTED_MESSAGE, ReopenManager, ReopenPlatform, SpawnedHelper,
};
use crate::sidecar_ui::surface::detect_sidecar_host_surface_from;

#[test]
fn detect_sidecar_host_surface_from_enforces_precedence() {
    // 1. Missing web port always yields StandaloneBrowser regardless of overrides.
    assert_eq!(
        detect_sidecar_host_surface_from(
            false,
            Some("hub"),
            Some("/Users/dev/.gemini/antigravity-cli"),
            Some(HostKind::Hub),
        ),
        HostSurface::StandaloneBrowser
    );

    // 2. Explicit AGY_HOST_SURFACE=hub / desktop (case-insensitive / trimmed) overrides dir & ancestor.
    for val in ["hub", "HUB", " Hub "] {
        assert_eq!(
            detect_sidecar_host_surface_from(
                true,
                Some(val),
                Some("/Users/dev/.gemini/antigravity"),
                Some(HostKind::Desktop),
            ),
            HostSurface::HubSidecar
        );
    }
    for val in ["desktop", "DESKTOP", " Desktop "] {
        assert_eq!(
            detect_sidecar_host_surface_from(
                true,
                Some(val),
                Some("/Users/dev/.gemini/antigravity-cli"),
                Some(HostKind::Hub),
            ),
            HostSurface::DesktopSidecar
        );
    }

    // 3. Normalized ANTIGRAVITY_APP_DATA_DIR wins over ancestor_kind:
    //    "antigravity-cli" -> HubSidecar, "antigravity" -> DesktopSidecar.
    for dir in [
        "/Users/dev/.gemini/antigravity-cli",
        "/Users/dev/.gemini/antigravity-cli/",
        "/Users/dev/.gemini/antigravity-cli/.",
        r"C:\Users\dev\.gemini\antigravity-cli\",
    ] {
        assert_eq!(
            detect_sidecar_host_surface_from(true, None, Some(dir), Some(HostKind::Desktop)),
            HostSurface::HubSidecar,
            "expected HubSidecar for app_data_dir={dir}"
        );
    }
    for dir in [
        "/Users/dev/.gemini/antigravity",
        "/Users/dev/.gemini/antigravity/",
        "/Users/dev/.gemini/antigravity/.",
        r"C:\Users\dev\.gemini\antigravity\",
    ] {
        assert_eq!(
            detect_sidecar_host_surface_from(true, None, Some(dir), Some(HostKind::Hub)),
            HostSurface::DesktopSidecar,
            "expected DesktopSidecar for Desktop app_data_dir={dir} even under Hub ancestor"
        );
    }

    // Unrecognized app_data_dir falls through to ancestor_kind.
    for dir in ["/Users/dev/.gemini/antigravity-cli/sub", "   "] {
        assert_eq!(
            detect_sidecar_host_surface_from(true, None, Some(dir), Some(HostKind::Hub)),
            HostSurface::HubSidecar,
            "expected HubSidecar fallback for unrecognized app_data_dir={dir}"
        );
        assert_eq!(
            detect_sidecar_host_surface_from(true, None, Some(dir), Some(HostKind::Desktop)),
            HostSurface::DesktopSidecar,
            "expected DesktopSidecar fallback for unrecognized app_data_dir={dir}"
        );
    }

    // 4. Hub ancestor falls back to HubSidecar when override/data-dir are absent.
    assert_eq!(
        detect_sidecar_host_surface_from(true, None, None, Some(HostKind::Hub)),
        HostSurface::HubSidecar
    );

    // 5. Default sidecar surface is DesktopSidecar.
    assert_eq!(
        detect_sidecar_host_surface_from(true, None, None, Some(HostKind::Desktop)),
        HostSurface::DesktopSidecar
    );
    assert_eq!(
        detect_sidecar_host_surface_from(true, None, None, None),
        HostSurface::DesktopSidecar
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_sidecar_enables_windows_ls_catalog_refresh_and_preserves_linux_desktop_sidecar() {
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

    let ls_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&ls_hits);
    let mock_ls_router = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetAvailableModels",
            post(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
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

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let token = "tok-surface-ls";

    async fn run_case(
        client: &reqwest::Client,
        token: &str,
        proxy_port: u16,
        ls_port: u16,
        platform: HostPlatform,
        host_surface: HostSurface,
    ) -> (serde_json::Value, serde_json::Value, serde_json::Value) {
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
            hybrid_active_override: Some(true),
            ..UiServerOptions::default()
        };
        let ui = Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"));
        let sink = Arc::new(SqliteUsageSink::new(tmp.path().join("usage")).expect("sink"));
        let ls_client = LsClient::new(
            LsEndpoint::parse(&format!("127.0.0.1:{ls_port}")).expect("ep"),
            CsrfToken::parse("csrf-surface-ls-test-1234").expect("csrf"),
        )
        .expect("ls client");
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let collector = crate::ls_collector::spawn_ls_collector(
            ls_client,
            sink,
            crate::ls_collector::LsCollectorConfig::default(),
            shutdown_rx,
        );

        let router = build_sidecar_ui_router_with_ls_platform_and_surface(
            ui,
            Some(token.to_string()),
            Some(collector),
            Some(platform),
            host_surface,
        );
        let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui");
        let ui_addr = ui_listener.local_addr().expect("ui addr");
        let ui_srv = tokio::spawn(async move {
            let _ = axum::serve(ui_listener, router).await;
        });
        tokio::task::yield_now().await;

        let settings_json: serde_json::Value = client
            .post(format!("http://{ui_addr}/_api/get_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await
            .expect("get_settings")
            .json()
            .await
            .expect("get_settings json");

        let save_json: serde_json::Value = client
            .post(format!("http://{ui_addr}/_api/save_settings"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"providers":{"gemini":{"default_model":"gemini-4-neon"}}}"#)
            .send()
            .await
            .expect("save_settings")
            .json()
            .await
            .expect("save json");

        let ocgo_json: serde_json::Value = client
            .post(format!("http://{ui_addr}/_api/save_opencode_go"))
            .header(SIDECAR_TOKEN_HEADER, token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"enabled_models":["glm-5.4"]}"#)
            .send()
            .await
            .expect("save_opencode_go")
            .json()
            .await
            .expect("ocgo json");

        let _ = shutdown_tx.send(true);
        ui_srv.abort();
        (settings_json, save_json, ocgo_json)
    }

    // 1. Windows + HubSidecar -> refreshes LS on both save_settings and save_opencode_go.
    let (hub_settings, hub_save, hub_ocgo) = run_case(
        &client,
        token,
        proxy_port,
        ls_port,
        HostPlatform::Windows,
        HostSurface::HubSidecar,
    )
    .await;
    assert_eq!(hub_settings["host_surface"], "hub_sidecar");
    assert_eq!(hub_save["host_surface"], "hub_sidecar");
    assert_eq!(hub_save["ls_catalog_refreshed"], true);
    assert_eq!(hub_ocgo["ls_catalog_refreshed"], true);
    assert_eq!(ls_hits.load(Ordering::SeqCst), 2);

    // 2. Linux + DesktopSidecar -> preserved (refreshes LS and omits default host_surface).
    let (linux_settings, linux_save, linux_ocgo) = run_case(
        &client,
        token,
        proxy_port,
        ls_port,
        HostPlatform::Linux,
        HostSurface::DesktopSidecar,
    )
    .await;
    assert!(linux_settings.get("host_surface").is_none());
    assert_eq!(linux_save["ls_catalog_refreshed"], true);
    assert_eq!(linux_ocgo["ls_catalog_refreshed"], true);
    assert_eq!(ls_hits.load(Ordering::SeqCst), 4);

    // 3. Windows + DesktopSidecar -> skips LS refresh.
    let (_win_settings, win_save, win_ocgo) = run_case(
        &client,
        token,
        proxy_port,
        ls_port,
        HostPlatform::Windows,
        HostSurface::DesktopSidecar,
    )
    .await;
    assert!(win_save.get("ls_catalog_refreshed").is_none());
    assert!(win_ocgo.get("ls_catalog_refreshed").is_none());
    assert_eq!(ls_hits.load(Ordering::SeqCst), 4);

    ls_srv.abort();
    proxy_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_subscription_cache_omits_card_when_rpc_is_unimplemented() {
    use companion_providers::{LsError, LsUserQuotaSummary, LsUserStatus};

    #[derive(Clone, Copy)]
    enum QuotaUnimplMode {
        Http404,
        Http501Unimplemented,
    }

    let mode = Arc::new(Mutex::new(QuotaUnimplMode::Http404));
    let mode_srv = Arc::clone(&mode);
    let mock_ls = Router::new()
        .route(
            "/exa.language_server_pb.LanguageServerService/GetUserStatus",
            post(|| async {
                axum::Json(serde_json::json!({
                    "userStatus": {
                        "email": "cli@example.com",
                        "userTier": { "id": "pro", "name": "Google AI Pro" }
                    }
                }))
            }),
        )
        .route(
            "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary",
            post(move || {
                let m = *mode_srv.lock().unwrap();
                async move {
                    match m {
                        QuotaUnimplMode::Http404 => {
                            (StatusCode::NOT_FOUND, "unimplemented").into_response()
                        }
                        QuotaUnimplMode::Http501Unimplemented => (
                            StatusCode::NOT_IMPLEMENTED,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"code":"unimplemented","message":"not implemented in cli hub"}"#,
                        )
                            .into_response(),
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ls");
    let port = listener.local_addr().expect("ls addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_ls).await;
    });
    tokio::task::yield_now().await;

    let ls_client = LsClient::new(
        LsEndpoint::parse(&format!("127.0.0.1:{port}")).expect("ep"),
        CsrfToken::parse("csrf-sub-unimpl-test-1234").expect("csrf"),
    )
    .expect("ls client");

    // 1. HTTP 404 -> LsError::Unimplemented -> Ok(None) -> (None, None), NOT Unavailable.
    let cache_404 = Arc::new(caches::AntigravitySubscriptionCache::new(ls_client.clone()));
    let (sub, state) = cache_404
        .get_or_refresh_bounded(Duration::from_secs(2))
        .await;
    assert!(sub.is_none());
    assert_eq!(state, None);

    // 2. HTTP 501 {"code":"unimplemented"} -> LsError::Unimplemented -> Ok(None) -> (None, None).
    *mode.lock().unwrap() = QuotaUnimplMode::Http501Unimplemented;
    let cache_501 = Arc::new(caches::AntigravitySubscriptionCache::new(ls_client));
    let (sub2, state2) = cache_501
        .get_or_refresh_bounded(Duration::from_secs(2))
        .await;
    assert!(sub2.is_none());
    assert_eq!(state2, None);

    // 3. Direct LsError::ConnectError { code: "Unimplemented" } (case-insensitive) -> Ok(None).
    let connect_unimpl = caches::AntigravitySubscriptionCache::map_fetch_result(
        Ok(LsUserStatus::default()),
        Err(LsError::ConnectError {
            rpc: "RetrieveUserQuotaSummary",
            code: "Unimplemented".to_string(),
        }),
    );
    assert_eq!(connect_unimpl, Ok(None));

    // Also verify non-unimplemented ConnectError still maps to Transient rather than Ok(None).
    let connect_other = caches::AntigravitySubscriptionCache::map_fetch_result(
        Ok(LsUserStatus::default()),
        Err(LsError::ConnectError {
            rpc: "RetrieveUserQuotaSummary",
            code: "internal".to_string(),
        }),
    );
    assert_eq!(
        connect_other,
        Err(caches::SubscriptionLookupError::Transient)
    );
    let _ = LsUserQuotaSummary::default();

    srv.abort();
}

struct LiveReopenFakePlatform;

impl ReopenPlatform for LiveReopenFakePlatform {
    fn find_antigravity_main(&self) -> Result<AntigravityMain, String> {
        Ok(AntigravityMain {
            pid: 4242,
            exe: std::env::temp_dir().join("Antigravity.exe"),
        })
    }

    fn spawn_helper(
        &self,
        _command_line: &str,
        _cwd: &std::path::Path,
    ) -> Result<SpawnedHelper, String> {
        Ok(SpawnedHelper {
            pid: 9001,
            start_token: Some("tok-9001".to_string()),
        })
    }

    fn process_start_token(&self, pid: u32) -> Option<String> {
        match pid {
            4242 => Some("tok-4242".to_string()),
            9001 => Some("tok-9001".to_string()),
            _ => None,
        }
    }

    fn kill_process(&self, _pid: u32, _start_token: &str) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopen_endpoints_refuse_hub_and_standalone_surfaces_with_400_and_allow_desktop() {
    let token = "tok-surface-reopen";
    let client = reqwest::Client::builder().no_proxy().build().expect("http");

    for (surface, expected_status) in [
        (HostSurface::HubSidecar, StatusCode::BAD_REQUEST),
        (HostSurface::StandaloneBrowser, StatusCode::BAD_REQUEST),
        (HostSurface::DesktopSidecar, StatusCode::OK),
    ] {
        let tmp = TempDir::new().expect("tmp");
        let ui = isolated_ui_server(&tmp);
        let reopen_mgr = Arc::new(ReopenManager::with_platform(
            tmp.path(),
            tmp.path().join("config.json"),
            std::env::temp_dir().join("agy-companion.exe"),
            Arc::new(LiveReopenFakePlatform),
        ));
        let router = build_sidecar_ui_router_with_surface(
            ui,
            Some(token.to_string()),
            None,
            None,
            Some(reopen_mgr),
            surface,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        for path in [
            "/_api/reopen_with_companion",
            "/_api/cancel_reopen_with_companion",
        ] {
            let resp = client
                .post(format!("http://{addr}{path}"))
                .header(SIDECAR_TOKEN_HEADER, token)
                .header(header::CONTENT_TYPE, "application/json")
                .body("{}")
                .send()
                .await
                .expect("reopen call");
            assert_eq!(
                resp.status(),
                expected_status,
                "surface={surface:?} path={path}"
            );
            let json: serde_json::Value = resp.json().await.expect("reopen json");
            if expected_status == StatusCode::BAD_REQUEST {
                assert_eq!(json["ok"], false);
                assert_eq!(json["error"].as_str(), Some(REOPEN_UNSUPPORTED_MESSAGE));
            }
        }
        srv.abort();
    }
}
