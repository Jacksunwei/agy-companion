use std::time::Duration;

use companion_core::StatsSnapshot;
use companion_ui::types::HostSurface;
use http::{HeaderValue, StatusCode, header};
use tokio::net::TcpListener;

use super::auth::BrowserAuthState;
use super::*;

async fn spawn_standalone_test_server(
    tmp: &TempDir,
    ttl: Duration,
) -> (
    SocketAddr,
    String,
    Arc<ActivityTracker>,
    tokio::task::JoinHandle<()>,
) {
    let ui = isolated_ui_server(tmp);
    let browser_auth = BrowserAuthState::with_ttl(ttl).expect("browser auth");
    let code = browser_auth
        .current_bootstrap_code()
        .expect("bootstrap code");
    let activity = Arc::new(ActivityTracker::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    browser_auth.set_bound_port(addr.port());
    let router = build_standalone_ui_router_for_test(ui, browser_auth, None, Arc::clone(&activity));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;
    (addr, code, activity, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_index_injects_browser_meta_and_frame_ancestors_while_sidecar_omits_them() {
    let tmp = TempDir::new().expect("tmp");
    let (addr, _code, _activity, standalone_srv) =
        spawn_standalone_test_server(&tmp, Duration::from_secs(60)).await;

    let client = reqwest::Client::builder().no_proxy().build().expect("http");
    let standalone_resp = client
        .get(format!("http://{addr}/"))
        .send()
        .await
        .expect("get standalone /");
    assert_eq!(standalone_resp.status(), StatusCode::OK);
    let csp = standalone_resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .expect("csp");
    assert!(
        csp.contains("frame-ancestors 'none'"),
        "standalone CSP must include frame-ancestors 'none': {csp}"
    );
    assert_eq!(
        standalone_resp
            .headers()
            .get(header::X_FRAME_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let html = standalone_resp.text().await.expect("html");
    assert!(
        html.contains(r#"<meta name="agyc-auth-mode" content="browser">"#),
        "standalone HTML must include browser auth meta tag"
    );
    standalone_srv.abort();

    // DesktopSidecar and HubSidecar must NOT include frame-ancestors 'none', X-Frame-Options: DENY,
    // or the browser auth meta tag so iframe embedding keeps working.
    for surface in [HostSurface::DesktopSidecar, HostSurface::HubSidecar] {
        let ui = isolated_ui_server(&tmp);
        let router = build_sidecar_ui_router_with_surface(
            ui,
            Some("tok-iframe".to_string()),
            None,
            None,
            None,
            surface,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let sidecar_addr = listener.local_addr().expect("addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        let resp = client
            .get(format!("http://{sidecar_addr}/"))
            .send()
            .await
            .expect("get sidecar /");
        assert_eq!(resp.status(), StatusCode::OK);
        let sidecar_csp = resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .expect("sidecar csp");
        assert!(
            !sidecar_csp.contains("frame-ancestors"),
            "sidecar CSP must omit frame-ancestors for {surface:?}"
        );
        assert!(resp.headers().get(header::X_FRAME_OPTIONS).is_none());
        let sidecar_html = resp.text().await.expect("sidecar html");
        assert!(
            !sidecar_html.contains(r#"<meta name="agyc-auth-mode" content="browser">"#),
            "sidecar HTML must omit browser auth meta tag for {surface:?}"
        );

        // Non-standalone surfaces refuse /_api/exchange and /_api/refresh_token.
        let exchange_404 = client
            .post(format!("http://{sidecar_addr}/_api/exchange"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#"{"code":"abc"}"#)
            .send()
            .await
            .expect("sidecar exchange");
        assert_eq!(exchange_404.status(), StatusCode::NOT_FOUND);
        srv.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_auth_exchange_single_use_cookie_refresh_and_csrf_guards() {
    let tmp = TempDir::new().expect("tmp");
    let (addr, code, activity, srv) =
        spawn_standalone_test_server(&tmp, Duration::from_secs(60)).await;
    let port = addr.port();
    let host_header = format!("127.0.0.1:{port}");
    let origin_header = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::builder().no_proxy().build().expect("http");

    // 1. CSRF / Header enforcement on both /_api/exchange and /_api/refresh_token -> 403.
    for path in ["/_api/exchange", "/_api/refresh_token"] {
        let body = if path == "/_api/exchange" {
            serde_json::json!({ "code": code }).to_string()
        } else {
            "{}".to_string()
        };

        // Missing Sec-Fetch-Site -> 403
        let missing_sfs = client
            .post(format!("http://{addr}{path}"))
            .header(header::HOST, &host_header)
            .header(header::ORIGIN, &origin_header)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone())
            .send()
            .await
            .expect("missing sfs");
        assert_eq!(
            missing_sfs.status(),
            StatusCode::FORBIDDEN,
            "{path} missing sfs"
        );

        // Sec-Fetch-Site: same-site (cross-port localhost!) -> 403
        let same_site = client
            .post(format!("http://{addr}{path}"))
            .header(header::HOST, &host_header)
            .header(header::ORIGIN, &origin_header)
            .header("Sec-Fetch-Site", "same-site")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone())
            .send()
            .await
            .expect("same-site");
        assert_eq!(
            same_site.status(),
            StatusCode::FORBIDDEN,
            "{path} same-site"
        );

        // Cross-port Origin -> 403
        let cross_port_origin = client
            .post(format!("http://{addr}{path}"))
            .header(header::HOST, &host_header)
            .header(
                header::ORIGIN,
                format!("http://127.0.0.1:{}", port.wrapping_add(1)),
            )
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone())
            .send()
            .await
            .expect("cross-port origin");
        assert_eq!(
            cross_port_origin.status(),
            StatusCode::FORBIDDEN,
            "{path} cross-port origin"
        );

        // Wrong Host (`localhost:<port>`) -> 403
        let wrong_host = client
            .post(format!("http://{addr}{path}"))
            .header(header::HOST, format!("localhost:{port}"))
            .header(header::ORIGIN, &origin_header)
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone())
            .send()
            .await
            .expect("wrong host");
        assert_eq!(
            wrong_host.status(),
            StatusCode::FORBIDDEN,
            "{path} wrong host"
        );

        // Valid CSRF headers but wrong Content-Type -> 415
        let wrong_ct = client
            .post(format!("http://{addr}{path}"))
            .header(header::HOST, &host_header)
            .header(header::ORIGIN, &origin_header)
            .header("Sec-Fetch-Site", "same-origin")
            .header(header::CONTENT_TYPE, "text/plain")
            .body(body.clone())
            .send()
            .await
            .expect("wrong ct");
        assert_eq!(
            wrong_ct.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{path} wrong ct"
        );

        // GET -> 405
        let get_resp = client
            .get(format!("http://{addr}{path}"))
            .send()
            .await
            .expect("get");
        assert_eq!(
            get_resp.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{path} GET"
        );
    }

    // 2. Wrong code -> 401 and does NOT burn the real bootstrap code.
    let bad_code = client
        .post(format!("http://{addr}/_api/exchange"))
        .header(header::HOST, &host_header)
        .header(header::ORIGIN, &origin_header)
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"code":"wrong-code"}"#)
        .send()
        .await
        .expect("bad code");
    assert_eq!(bad_code.status(), StatusCode::UNAUTHORIZED);

    // Unknown field -> 400
    let unknown_field = client
        .post(format!("http://{addr}/_api/exchange"))
        .header(header::HOST, &host_header)
        .header(header::ORIGIN, &origin_header)
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "code": code, "extra": 1 }).to_string())
        .send()
        .await
        .expect("unknown field");
    assert_eq!(unknown_field.status(), StatusCode::BAD_REQUEST);

    // Sleep slightly to verify activity tracker advances on valid exchange.
    tokio::time::sleep(Duration::from_millis(25)).await;
    let before_exchange_ms = activity.last_activity_ms();

    // 3. Valid /_api/exchange -> 200 { ok: true, token } + HttpOnly; SameSite=Strict; Path=/_api/refresh_token cookie.
    let ok_exchange = client
        .post(format!("http://{addr}/_api/exchange"))
        .header(header::HOST, &host_header)
        .header(header::ORIGIN, &origin_header)
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "code": code }).to_string())
        .send()
        .await
        .expect("ok exchange");
    assert_eq!(ok_exchange.status(), StatusCode::OK);
    let after_exchange_ms = activity.last_activity_ms();
    assert!(
        after_exchange_ms > before_exchange_ms,
        "valid /_api/exchange must advance last_activity_ms ({after_exchange_ms} <= {before_exchange_ms})"
    );
    assert_eq!(
        ok_exchange
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        ok_exchange
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let set_cookie = ok_exchange
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header")
        .to_string();
    assert!(set_cookie.starts_with("agyc_ui="), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Strict"), "{set_cookie}");
    assert!(
        set_cookie.contains("Path=/_api/refresh_token"),
        "{set_cookie}"
    );
    let cookie_pair = set_cookie
        .split(';')
        .next()
        .expect("cookie kv")
        .trim()
        .to_string();

    let exchange_json: serde_json::Value = ok_exchange.json().await.expect("exchange json");
    assert_eq!(exchange_json["ok"], true);
    let token = exchange_json["token"].as_str().expect("token").to_string();
    assert_eq!(token.len(), 64);

    // 4. Replay of single-use code -> 401.
    let replay = client
        .post(format!("http://{addr}/_api/exchange"))
        .header(header::HOST, &host_header)
        .header(header::ORIGIN, &origin_header)
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "code": code }).to_string())
        .send()
        .await
        .expect("replay");
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    // 5. /_api/refresh_token: missing / wrong / duplicate cookie -> 401; valid cookie -> 200 { ok: true, token }.
    let refresh_no_cookie = client
        .post(format!("http://{addr}/_api/refresh_token"))
        .header(header::HOST, &host_header)
        .header(header::ORIGIN, &origin_header)
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("no cookie");
    assert_eq!(refresh_no_cookie.status(), StatusCode::UNAUTHORIZED);

    let refresh_dup_cookie = client
        .post(format!("http://{addr}/_api/refresh_token"))
        .header(header::HOST, &host_header)
        .header(header::ORIGIN, &origin_header)
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("{cookie_pair}; agyc_ui=other"))
        .body("{}")
        .send()
        .await
        .expect("dup cookie");
    assert_eq!(refresh_dup_cookie.status(), StatusCode::UNAUTHORIZED);

    tokio::time::sleep(Duration::from_millis(25)).await;
    let before_refresh_ms = activity.last_activity_ms();
    tokio::time::sleep(Duration::from_millis(25)).await;
    let refresh_ok = client
        .post(format!("http://{addr}/_api/refresh_token"))
        .header(header::HOST, &host_header)
        .header(header::ORIGIN, &origin_header)
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::COOKIE,
            HeaderValue::from_str(&format!("other=1; {cookie_pair}")).expect("hv"),
        )
        .body("{}")
        .send()
        .await
        .expect("refresh ok");
    assert_eq!(refresh_ok.status(), StatusCode::OK);
    let after_refresh_ms = activity.last_activity_ms();
    assert!(
        after_refresh_ms > before_refresh_ms,
        "valid /_api/refresh_token must advance last_activity_ms ({after_refresh_ms} <= {before_refresh_ms})"
    );
    let refresh_json: serde_json::Value = refresh_ok.json().await.expect("refresh json");
    assert_eq!(refresh_json["ok"], true);
    assert_eq!(refresh_json["token"].as_str(), Some(token.as_str()));

    // 6. Exchanged token authenticates /_api/get_settings, reports host_surface: "standalone_browser",
    //    and updates last_activity_ms while 401 does NOT update last_activity_ms.
    let before_settings_ms = activity.last_activity_ms();
    tokio::time::sleep(Duration::from_millis(25)).await;
    let unauth_settings = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("unauth settings");
    assert_eq!(unauth_settings.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        activity.last_activity_ms(),
        before_settings_ms,
        "rejected 401 must not advance last_activity_ms"
    );

    let settings_ok = client
        .post(format!("http://{addr}/_api/get_settings"))
        .header(SIDECAR_TOKEN_HEADER, &token)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("settings ok");
    assert_eq!(settings_ok.status(), StatusCode::OK);
    let after_settings_ms = activity.last_activity_ms();
    assert!(
        after_settings_ms > before_settings_ms,
        "authenticated /_api/get_settings must advance last_activity_ms ({after_settings_ms} <= {before_settings_ms})"
    );
    let settings_json: serde_json::Value = settings_ok.json().await.expect("settings json");
    assert_eq!(settings_json["host_surface"], "standalone_browser");

    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_auth_rejects_expired_bootstrap_code_with_401() {
    let tmp = TempDir::new().expect("tmp");
    let (addr, code, _activity, srv) =
        spawn_standalone_test_server(&tmp, Duration::from_millis(10)).await;
    let port = addr.port();
    let client = reqwest::Client::builder().no_proxy().build().expect("http");

    tokio::time::sleep(Duration::from_millis(25)).await;
    let resp = client
        .post(format!("http://{addr}/_api/exchange"))
        .header(header::HOST, format!("127.0.0.1:{port}"))
        .header(header::ORIGIN, format!("http://127.0.0.1:{port}"))
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "code": code }).to_string())
        .send()
        .await
        .expect("expired exchange");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_sidecar_overlays_resolves_session_usage_from_active_conversation_id_when_unscoped() {
    let tmp = TempDir::new().expect("tmp");
    let usage_dir = tmp.path().join("usage");
    seed_usage_rows(&usage_dir, SESSION_USAGE_TEST_CONV, 4);
    write_usage_config(&tmp, &usage_dir);
    let ui = isolated_ui_server(&tmp);

    let state = SidecarUiState {
        ui: Arc::clone(&ui),
        token: None,
        bridge_token: None,
        started_at_ms: 0,
        auth_store: None,
        ls_collector: None,
        antigravity_subscription: None,
        session_usage: Arc::new(SessionUsageCache::new(Arc::clone(&ui))),
        update_manager: None,
        reopen_manager: None,
        host_surface: HostSurface::StandaloneBrowser,
        browser_auth: None,
        activity: Arc::new(ActivityTracker::new()),
        ls_refresh_platform_override: None,
    };

    let mut snap = fixture_settings_snapshot();
    snap.stats = Some(StatsSnapshot {
        active_conversation_id: Some(SESSION_USAGE_TEST_CONV.to_string()),
        ..Default::default()
    });
    let overlaid = apply_sidecar_overlays(&state, snap, None).await;
    assert_eq!(overlaid.host_surface, HostSurface::StandaloneBrowser);
    let usage = overlaid
        .session_usage
        .expect("active_conversation_id must populate session_usage on unscoped request");
    assert_eq!(usage.totals.requests, 4);
    assert_eq!(
        usage.scope.as_ref().map(|s| s.conversation_id.as_str()),
        Some(SESSION_USAGE_TEST_CONV)
    );

    // When active_conversation_id is None, unscoped leaves session_usage None.
    let mut snap_none = fixture_settings_snapshot();
    snap_none.stats = Some(StatsSnapshot::default());
    let overlaid_none = apply_sidecar_overlays(&state, snap_none, None).await;
    assert!(overlaid_none.session_usage.is_none());
}
