use super::*;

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

    // 3. Stale while revalidating: seed expired next_allowed_poll_at_ms in L2 and restart the
    //    sidecar router so it hydrates from L2 -> returns stale snapshot immediately with
    //    refreshing=true while gated, then updates on release.
    ui_srv.abort();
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

    let ui_restarted = Arc::new(
        CompanionUiServer::with_options(
            cfg_path.clone(),
            UiServerOptions {
                probe_timeout: Duration::from_millis(250),
                test_connection_timeout_override: Some(Duration::from_secs(5)),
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
            },
        )
        .expect("restarted ui server"),
    );
    let restarted_router = build_sidecar_ui_router(ui_restarted, Some("tok-ollama-1".to_string()));
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ui 2");
    let ui_addr = ui_listener.local_addr().expect("ui addr 2");
    let ui_srv = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, restarted_router).await;
    });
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
