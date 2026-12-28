use super::*;

#[test]
fn resolve_proxy_role_never_returns_sidecar() {
    assert_eq!(resolve_proxy_role(&ServeOptions::default()), "standalone");
    assert_eq!(
        resolve_proxy_role(&ServeOptions {
            adopt_running: true,
            ..Default::default()
        }),
        "standalone"
    );
    assert_eq!(
        resolve_proxy_role(&ServeOptions {
            idle_shutdown_secs: Some(1800),
            ..Default::default()
        }),
        "bootstrap"
    );
    assert_eq!(
        resolve_proxy_role(&ServeOptions {
            watch_pid: Some(42),
            ..Default::default()
        }),
        "bootstrap"
    );
    assert_eq!(
        resolve_proxy_role(&ServeOptions {
            replace_stale: true,
            ..Default::default()
        }),
        "bootstrap"
    );
}

#[test]
fn adopt_recovery_backoff_is_immediate_then_bounded_exponential_and_resets_on_healthy() {
    let t0 = Instant::now();
    let mut backoff = AdoptRecoveryBackoff::default();

    assert!(backoff.is_ready(t0));
    assert_eq!(backoff.current_cooldown(), Duration::ZERO);

    backoff.record_attempt(t0);
    assert_eq!(backoff.current_cooldown(), Duration::from_secs(2));
    assert!(!backoff.is_ready(t0 + Duration::from_millis(1999)));
    assert!(backoff.is_ready(t0 + Duration::from_secs(2)));

    let t1 = t0 + Duration::from_secs(2);
    backoff.record_attempt(t1);
    assert_eq!(backoff.current_cooldown(), Duration::from_secs(4));
    assert!(!backoff.is_ready(t1 + Duration::from_secs(3)));
    assert!(backoff.is_ready(t1 + Duration::from_secs(4)));

    let t2 = t1 + Duration::from_secs(4);
    backoff.record_attempt(t2);
    assert_eq!(backoff.current_cooldown(), Duration::from_secs(8));

    let t3 = t2 + Duration::from_secs(8);
    backoff.record_attempt(t3);
    assert_eq!(backoff.current_cooldown(), Duration::from_secs(16));

    let t4 = t3 + Duration::from_secs(16);
    backoff.record_attempt(t4);
    assert_eq!(backoff.current_cooldown(), Duration::from_secs(30));

    // Further consecutive failures stay capped at ADOPT_RECOVERY_MAX_BACKOFF (30s).
    let t5 = t4 + Duration::from_secs(30);
    backoff.record_attempt(t5);
    assert_eq!(backoff.current_cooldown(), Duration::from_secs(30));

    // Healthy /health resets backoff so future crashes recover immediately.
    backoff.reset();
    assert_eq!(backoff.current_cooldown(), Duration::ZERO);
    assert!(backoff.is_ready(t5));
}

#[tokio::test]
async fn acquire_port_startup_lock_cancels_cleanly_on_shutdown_signal() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let port = 4141;
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
    let _held_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
        .expect("acquire")
        .expect("lock held");

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let mut shutdown_fut = Box::pin(async move {
        let _ = rx.await;
    });

    let trigger = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = tx.send(());
    });

    let started = Instant::now();
    let outcome = acquire_port_startup_lock_with_timeout(
        temp.path(),
        port,
        addr,
        None,
        "0.1.0",
        &mut shutdown_fut,
        Duration::from_secs(2),
        Duration::from_millis(10),
        Duration::from_millis(100),
    )
    .await
    .expect("shutdown cancellation must exit cleanly");
    let _ = trigger.await;

    assert!(matches!(outcome, StartupLockOutcome::ExitClean));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "cancellation must wake promptly: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn acquire_port_startup_lock_times_out_with_bind_timed_out() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let port = 4141;
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
    let _held_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
        .expect("acquire")
        .expect("lock held");

    let mut shutdown_fut = Box::pin(std::future::pending::<()>());
    let err = acquire_port_startup_lock_with_timeout(
        temp.path(),
        port,
        addr,
        None,
        "0.1.0",
        &mut shutdown_fut,
        Duration::from_millis(80),
        Duration::from_millis(10),
        Duration::from_millis(100),
    )
    .await
    .err()
    .expect("held lock must time out");

    match err {
        CliError::Proxy(ProxyError::Bind {
            addr: err_addr,
            source,
        }) => {
            assert_eq!(err_addr, addr);
            assert_eq!(source.kind(), ErrorKind::TimedOut);
        }
        other => panic!("expected ProxyError::Bind TimedOut, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acquire_port_startup_lock_replace_stale_timeout_exits_cleanly_only_on_matching_version() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::routing::get;

    let match_version = Arc::new(AtomicBool::new(true));
    let match_flag = Arc::clone(&match_version);
    let router = axum::Router::new().route(
        "/health",
        get(move || {
            let is_match = match_flag.load(Ordering::SeqCst);
            async move {
                let ver = if is_match { "1.2.3" } else { "0.0.1-stale" };
                axum::Json(companion_core::HealthResponse::ok(ver))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let temp = tempfile::TempDir::new().expect("tempdir");
    let _held_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
        .expect("acquire")
        .expect("lock held");
    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe");
    let mut shutdown_fut = Box::pin(std::future::pending::<()>());

    // 1. Matching version on /health after timeout -> ExitClean.
    let outcome = acquire_port_startup_lock_with_timeout(
        temp.path(),
        port,
        addr,
        Some(&probe),
        "1.2.3",
        &mut shutdown_fut,
        Duration::from_millis(80),
        Duration::from_millis(10),
        Duration::from_millis(1000),
    )
    .await
    .expect("matching version must exit cleanly");
    assert!(matches!(outcome, StartupLockOutcome::ExitClean));

    // 2. Stale/mismatched version on /health after timeout -> fail closed TimedOut.
    match_version.store(false, Ordering::SeqCst);
    let err = acquire_port_startup_lock_with_timeout(
        temp.path(),
        port,
        addr,
        Some(&probe),
        "1.2.3",
        &mut shutdown_fut,
        Duration::from_millis(80),
        Duration::from_millis(10),
        Duration::from_millis(1000),
    )
    .await
    .err()
    .expect("mismatched version on timeout must fail closed");
    handle.abort();

    assert!(matches!(
        err,
        CliError::Proxy(ProxyError::Bind { addr: err_addr, source })
            if err_addr == addr && source.kind() == ErrorKind::TimedOut
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_stale_companion_health_retries_only_transient_timeout_or_connect() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;

    // 1. Slow first /health (Timeout) followed by healthy stale response -> retries and succeeds.
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let retry_router = axum::Router::new().route(
        "/health",
        get(move || {
            let n = hits_clone.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                if n == 1 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                axum::Json(companion_core::HealthResponse::ok("0.0.1-stale"))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind retry server");
    let port = listener.local_addr().expect("addr").port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, retry_router).await;
    });
    tokio::task::yield_now().await;

    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe");
    let mut shutdown_fut = Box::pin(std::future::pending::<()>());
    let outcome = probe_stale_companion_health(
        &probe,
        port,
        &mut shutdown_fut,
        Duration::from_millis(1_200),
        Duration::from_millis(80),
        Duration::from_millis(15),
    )
    .await;
    handle.abort();

    match outcome {
        ReplaceStaleHealthProbe::Companion(health) => {
            assert_eq!(health.version, "0.0.1-stale");
        }
        ReplaceStaleHealthProbe::NotCompanion => panic!("expected Companion after retry"),
        ReplaceStaleHealthProbe::Shutdown => panic!("unexpected Shutdown"),
    }
    assert!(
        hits.load(Ordering::SeqCst) >= 2,
        "expected at least 2 probes after transient timeout"
    );

    // 2. Non-transient responses fail closed immediately (single probe, no retry loop).
    for case in ["404", "302", "invalid_json", "degraded", "proto_zero"] {
        let case_hits = Arc::new(AtomicUsize::new(0));
        let case_hits_clone = Arc::clone(&case_hits);
        let router = axum::Router::new().route(
            "/health",
            get(move || {
                case_hits_clone.fetch_add(1, Ordering::SeqCst);
                async move {
                    match case {
                        "404" => StatusCode::NOT_FOUND.into_response(),
                        "302" => (
                            StatusCode::FOUND,
                            [(axum::http::header::LOCATION, "http://127.0.0.1/other")],
                        )
                            .into_response(),
                        "invalid_json" => (StatusCode::OK, "not-json").into_response(),
                        "degraded" => {
                            let mut h = companion_core::HealthResponse::ok("0.0.1-stale");
                            h.status = "degraded".to_string();
                            axum::Json(h).into_response()
                        }
                        "proto_zero" => {
                            let mut h = companion_core::HealthResponse::ok("0.0.1-stale");
                            h.protocol_version = 0;
                            axum::Json(h).into_response()
                        }
                        _ => unreachable!(),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fail-closed server");
        let port = listener.local_addr().expect("addr").port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        let started = Instant::now();
        let outcome = probe_stale_companion_health(
            &probe,
            port,
            &mut shutdown_fut,
            Duration::from_millis(1_500),
            Duration::from_millis(750),
            Duration::from_millis(25),
        )
        .await;
        handle.abort();

        assert!(
            matches!(outcome, ReplaceStaleHealthProbe::NotCompanion),
            "case {case} must fail closed as NotCompanion"
        );
        assert_eq!(
            case_hits.load(Ordering::SeqCst),
            1,
            "case {case} must not retry after non-transient response"
        );
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "case {case} took {:?}, expected immediate fail-closed",
            started.elapsed()
        );
    }

    // 3. Connect error retries and exits promptly on shutdown signal.
    let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind closed");
    let closed_port = closed_listener.local_addr().expect("addr").port();
    drop(closed_listener);

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let mut cancel_fut = Box::pin(async move {
        let _ = rx.await;
    });
    let trigger = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = tx.send(());
    });
    let outcome = probe_stale_companion_health(
        &probe,
        closed_port,
        &mut cancel_fut,
        Duration::from_millis(1_500),
        Duration::from_millis(750),
        Duration::from_millis(50),
    )
    .await;
    let _ = trigger.await;
    assert!(matches!(outcome, ReplaceStaleHealthProbe::Shutdown));
}

#[test]
fn mcp_bridge_file_0600_and_pid_started_at_ms_guard_semantics() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let runtime_dir = temp.path().join("runtime");
    let path = runtime_dir.join(mcp_bridge::MCP_BRIDGE_FILENAME);
    let port = 31_417;

    let info1 = mcp_bridge::McpBridgeInfo {
        schema_version: 1,
        pid: std::process::id(),
        port,
        token: "b".repeat(64),
        version: "0.5.7-dev.0".to_string(),
        started_at_ms: 1_000,
        role: "bootstrap".to_string(),
    };
    let guard1 = mcp_bridge::write_mcp_bridge(&path, &info1).expect("write mcp-bridge 1");
    assert_eq!(guard1.path(), path.as_path());
    assert!(path.is_file());

    // McpBridgeInfo Debug implementation redacts token.
    let debug_str = format!("{info1:?}");
    assert!(debug_str.contains("<redacted>"));
    assert!(!debug_str.contains(&info1.token));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Newer daemon writes matching port/pid with newer started_at_ms -> guard1 drop must NOT unlink!
    let info2 = mcp_bridge::McpBridgeInfo {
        started_at_ms: 2_000,
        token: "c".repeat(64),
        ..info1.clone()
    };
    let guard2 = mcp_bridge::write_mcp_bridge(&path, &info2).expect("write mcp-bridge 2");
    drop(guard1);
    assert!(
        path.is_file(),
        "stale mcp_bridge guard must not unlink replacement daemon mcp-bridge.json"
    );
    assert_eq!(
        mcp_bridge::read_mcp_bridge(&path).expect("read").as_ref(),
        Some(&info2)
    );

    drop(guard2);
    assert!(
        !path.exists(),
        "matching mcp_bridge guard drop must remove mcp-bridge.json"
    );

    // Symlink rejection.
    #[cfg(unix)]
    {
        let victim = temp.path().join("victim.json");
        std::fs::write(&victim, "keep").expect("victim");
        std::os::unix::fs::symlink(&victim, &path).expect("symlink");
        assert!(
            mcp_bridge::write_mcp_bridge(&path, &info1).is_err(),
            "write_mcp_bridge must reject symlinks"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }
}

#[test]
fn sidecar_snapshot_discovery_prefers_matching_ls_address_else_newest_and_rejects_symlinks() {
    use crate::sidecar_ui::ls_snapshot::{SidecarSnapshotDiscoveryInfo, sidecar_snapshot_path};

    let temp = tempfile::TempDir::new().expect("tempdir");
    let dir = temp.path().join("runtime");
    std::fs::create_dir_all(&dir).expect("mkdir");

    let mk_file = |pid: u32, port: u16, started_at_ms: u64, ls_address: Option<&str>| {
        let info = SidecarSnapshotDiscoveryInfo {
            schema_version: 1,
            pid,
            port,
            token: format!("{pid:0>64}"),
            ls_address: ls_address.map(str::to_string),
            started_at_ms,
            version: "0.5.7-dev.0".to_string(),
        };
        std::fs::write(
            sidecar_snapshot_path(&dir, pid),
            serde_json::to_vec(&info).unwrap(),
        )
        .unwrap();
    };

    mk_file(100, 40_100, 1_000, Some("127.0.0.1:50001"));
    mk_file(200, 40_200, 5_000, Some("127.0.0.1:50002"));
    mk_file(300, 40_300, 9_000, Some("127.0.0.1:50003")); // dead PID

    #[cfg(unix)]
    {
        let target = temp.path().join("sym-target.json");
        std::fs::write(
            &target,
            r#"{"schema_version":1,"pid":400,"port":40400,"token":"tok","started_at_ms":99999,"version":"0.5.7"}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&target, sidecar_snapshot_path(&dir, 400)).unwrap();
    }

    let is_alive = |pid: u32| matches!(pid, 100 | 200 | 400);

    // Without client_ls_address: newest live PID (200) comes first; dead (300) and symlink (400) excluded.
    let newest = mcp_bridge::discover_live_sidecar_candidates_with_liveness(&dir, None, is_alive);
    assert_eq!(
        newest.iter().map(|c| c.pid).collect::<Vec<_>>(),
        vec![200, 100]
    );

    // With matching client_ls_address (127.0.0.1:50001): older window 100 is preferred first!
    let target_ls = companion_core::LsEndpoint::parse("http://127.0.0.1:50001").unwrap();
    let matched = mcp_bridge::discover_live_sidecar_candidates_with_liveness(
        &dir,
        Some(&target_ls),
        is_alive,
    );
    assert_eq!(
        matched.iter().map(|c| c.pid).collect::<Vec<_>>(),
        vec![100, 200]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_snapshot_fetcher_fetches_live_sidecar_snapshot() {
    use crate::sidecar_ui::ls_snapshot::{
        SidecarSnapshotDiscoveryInfo, write_sidecar_snapshot_file,
    };
    use axum::{Router, http::HeaderMap, response::IntoResponse, routing::get};
    use companion_proxy::bridge::SidecarLsSnapshot;

    let temp = tempfile::TempDir::new().expect("tempdir");
    let dir = temp.path().join("runtime");
    let bridge_token = "f".repeat(64);
    let expected_token = bridge_token.clone();

    let app = Router::new().route(
        "/_bridge/v1/ls-snapshot",
        get(move |headers: HeaderMap| {
            let expected = format!("Bearer {expected_token}");
            async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok());
                if auth != Some(expected.as_str()) {
                    return axum::http::StatusCode::UNAUTHORIZED.into_response();
                }
                axum::Json(SidecarLsSnapshot {
                    schema_version: 1,
                    pid: std::process::id(),
                    started_at_ms: 42_000,
                    ls_connected: true,
                    antigravity_subscription: None,
                    antigravity_subscription_state: None,
                    opencode_go_usage: None,
                })
                .into_response()
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let _guard = write_sidecar_snapshot_file(
        &dir,
        &SidecarSnapshotDiscoveryInfo {
            schema_version: 1,
            pid: std::process::id(),
            port,
            token: bridge_token,
            ls_address: Some("127.0.0.1:50001".to_string()),
            started_at_ms: 42_000,
            version: "0.5.7-dev.0".to_string(),
        },
    )
    .expect("write sidecar-snapshot");

    let fetcher = mcp_bridge::build_sidecar_snapshot_fetcher(dir).expect("fetcher");
    let snap = fetcher(Some("127.0.0.1:50001"))
        .await
        .expect("fetched snapshot");
    assert_eq!(snap.started_at_ms, 42_000);
    assert!(snap.ls_connected);

    srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_snapshot_fetcher_skips_401_and_oversized_candidates_and_falls_back() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::sidecar_ui::ls_snapshot::{SidecarSnapshotDiscoveryInfo, sidecar_snapshot_path};
    use axum::{Router, response::IntoResponse, routing::get};
    use companion_proxy::bridge::SidecarLsSnapshot;

    let hits_401 = Arc::new(AtomicUsize::new(0));
    let hits_401_srv = Arc::clone(&hits_401);
    let app_401 = Router::new().route(
        "/_bridge/v1/ls-snapshot",
        get(move || {
            hits_401_srv.fetch_add(1, Ordering::SeqCst);
            async { axum::http::StatusCode::UNAUTHORIZED }
        }),
    );
    let l_401 = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 401");
    let port_401 = l_401.local_addr().expect("addr 401").port();
    let srv_401 = tokio::spawn(async move {
        let _ = axum::serve(l_401, app_401).await;
    });

    let hits_oversized = Arc::new(AtomicUsize::new(0));
    let hits_oversized_srv = Arc::clone(&hits_oversized);
    let app_oversized = Router::new().route(
        "/_bridge/v1/ls-snapshot",
        get(move || {
            hits_oversized_srv.fetch_add(1, Ordering::SeqCst);
            async {
                let big = "x".repeat(130 * 1024);
                (axum::http::StatusCode::OK, big).into_response()
            }
        }),
    );
    let l_oversized = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind oversized");
    let port_oversized = l_oversized.local_addr().expect("addr oversized").port();
    let srv_oversized = tokio::spawn(async move {
        let _ = axum::serve(l_oversized, app_oversized).await;
    });

    let hits_healthy = Arc::new(AtomicUsize::new(0));
    let hits_healthy_srv = Arc::clone(&hits_healthy);
    let app_healthy = Router::new().route(
        "/_bridge/v1/ls-snapshot",
        get(move || {
            hits_healthy_srv.fetch_add(1, Ordering::SeqCst);
            async {
                axum::Json(SidecarLsSnapshot {
                    schema_version: 1,
                    pid: std::process::id(),
                    started_at_ms: 40_000,
                    ls_connected: true,
                    antigravity_subscription: None,
                    antigravity_subscription_state: None,
                    opencode_go_usage: None,
                })
            }
        }),
    );
    let l_healthy = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind healthy");
    let port_healthy = l_healthy.local_addr().expect("addr healthy").port();
    let srv_healthy = tokio::spawn(async move {
        let _ = axum::serve(l_healthy, app_healthy).await;
    });
    tokio::task::yield_now().await;

    let temp = tempfile::TempDir::new().expect("tempdir");
    let dir = temp.path().join("runtime");
    std::fs::create_dir_all(&dir).expect("mkdir");

    let write_candidate = |slot: u32, port: u16, started_at_ms: u64| {
        let info = SidecarSnapshotDiscoveryInfo {
            schema_version: 1,
            pid: std::process::id(),
            port,
            token: "d".repeat(64),
            ls_address: Some("127.0.0.1:50001".to_string()),
            started_at_ms,
            version: "0.5.8-dev.1".to_string(),
        };
        std::fs::write(
            sidecar_snapshot_path(&dir, slot),
            serde_json::to_vec(&info).unwrap(),
        )
        .unwrap();
    };

    // Ordered newest -> oldest: 401 (60_000), oversized (50_000), healthy (40_000).
    write_candidate(1, port_401, 60_000);
    write_candidate(2, port_oversized, 50_000);
    write_candidate(3, port_healthy, 40_000);

    let fetcher = mcp_bridge::build_sidecar_snapshot_fetcher(dir).expect("fetcher");
    let snap = fetcher(Some("127.0.0.1:50001"))
        .await
        .expect("fallback healthy snapshot");
    assert_eq!(snap.started_at_ms, 40_000);
    assert!(snap.ls_connected);
    assert_eq!(hits_401.load(Ordering::SeqCst), 1);
    assert_eq!(hits_oversized.load(Ordering::SeqCst), 1);
    assert_eq!(hits_healthy.load(Ordering::SeqCst), 1);

    srv_401.abort();
    srv_oversized.abort();
    srv_healthy.abort();
}

#[test]
fn quota_loaders_are_dormant_db_safe_when_usage_dir_missing_and_read_when_present() {
    use companion_core::codex_quota::CodexQuotaStore;
    use companion_core::ollama_quota::OllamaQuotaStore;
    use companion_core::openrouter_quota::OpenRouterQuotaStore;
    use companion_core::{
        CodexRateLimitObservation, CodexRateLimitWindow, CodexRateLimitsSnapshot,
        CodexSignInBinding, OllamaBalanceSnapshot, OpenRouterKeyStatusRecord,
    };

    let temp = tempfile::TempDir::new().expect("tempdir");
    let usage_dir = temp.path().join("usage");

    let codex_loader = mcp_bridge::build_codex_quota_loader(usage_dir.clone());
    let ollama_loader = mcp_bridge::build_ollama_quota_loader(usage_dir.clone());
    let openrouter_loader = mcp_bridge::build_openrouter_key_status_loader(usage_dir.clone());

    let binding = CodexSignInBinding::new_random();
    assert!(codex_loader(&binding).is_none());
    assert!(ollama_loader().is_none());
    assert!(openrouter_loader().is_none());
    assert!(
        !usage_dir.exists(),
        "dormant quota loaders must never create usage_dir or *-quota.db files"
    );

    // Populate each store and verify loaders return the persisted records.
    let codex_store = CodexQuotaStore::new(&usage_dir).expect("codex store");
    let codex_writer = codex_store.start_writer().expect("codex writer");
    codex_writer
        .record(&CodexRateLimitObservation {
            binding,
            dispatch_seq: 1,
            limits: CodexRateLimitsSnapshot {
                five_hour: Some(CodexRateLimitWindow {
                    used_percent: 12.5,
                    resets_at: Some(1_800_000_100),
                    observed_at_ms: 1_800_000_000_000,
                }),
                weekly: None,
            },
        })
        .expect("record codex");
    assert_eq!(
        codex_loader(&binding)
            .and_then(|l| l.five_hour)
            .map(|w| w.used_percent),
        Some(12.5)
    );

    let ollama_store = OllamaQuotaStore::new(&usage_dir).expect("ollama store");
    ollama_store
        .record_success(
            &OllamaBalanceSnapshot {
                included: None,
                purchased_balance_usd: Some(25.0),
                session: None,
                weekly: None,
                plan_tier: Some("pro".to_string()),
            },
            1_800_000_000_000,
            1_800_000_060_000,
        )
        .expect("record ollama");
    assert_eq!(
        ollama_loader()
            .and_then(|r| r.snapshot)
            .and_then(|s| s.purchased_balance_usd),
        Some(25.0)
    );

    let or_store = OpenRouterQuotaStore::new(&usage_dir).expect("or store");
    or_store
        .upsert_key_status(&OpenRouterKeyStatusRecord {
            label: Some("sk-or-test".to_string()),
            limit_usd: Some(50.0),
            limit_remaining_usd: Some(40.0),
            limit_reset: None,
            include_byok_in_limit: false,
            usage_usd: 10.0,
            usage_daily_usd: 1.0,
            usage_weekly_usd: 3.0,
            usage_monthly_usd: 10.0,
            byok_usage_usd: 0.0,
            byok_usage_daily_usd: 0.0,
            byok_usage_weekly_usd: 0.0,
            byok_usage_monthly_usd: 0.0,
            is_free_tier: false,
            rate_limit_requests: Some(100),
            rate_limit_interval: Some("10s".to_string()),
            free_model_daily_requests: None,
            fetched_at_ms: 1_800_000_000_000,
            next_allowed_poll_at_ms: 1_800_000_060_000,
            last_error: None,
        })
        .expect("upsert or");
    assert_eq!(
        openrouter_loader().and_then(|r| r.limit_remaining_usd),
        Some(40.0)
    );
}

#[tokio::test]
async fn verify_stale_proxy_before_handoff_rejects_unrelated_pid_and_handles_dead_pid() {
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], 4141).into();
    let tok = crate::daemon::generate_control_token().expect("tok");

    // Self PID fails Layer 1/3 identity check as UnrelatedProcess -> Bind error before prepare_handoff.
    let self_info = ProxyPidInfo::for_current_process(4141).with_control_token(tok.clone());
    let err = verify_stale_proxy_before_handoff(
        &self_info,
        addr,
        std::io::Error::new(ErrorKind::AddrInUse, "in use"),
    )
    .await
    .expect_err("unrelated PID must be rejected before prepare_handoff");
    assert!(matches!(
        err,
        CliError::Proxy(ProxyError::Bind { addr: err_addr, source })
            if err_addr == addr && source.kind() == ErrorKind::AddrInUse
    ));

    // Dead PID returns Ok(false) so handoff/signal are skipped cleanly.
    let dead_info = ProxyPidInfo {
        pid: i32::MAX as u32,
        port: 4141,
        version: "0.1.0".to_string(),
        started_at_ms: 1,
        binary_path: "/usr/local/bin/agy-companion".to_string(),
        control_token: Some(tok),
    };
    let alive = verify_stale_proxy_before_handoff(
        &dead_info,
        addr,
        std::io::Error::new(ErrorKind::AddrInUse, "in use"),
    )
    .await
    .expect("dead PID returns Ok(false)");
    assert!(!alive);
}

#[tokio::test]
async fn adopt_controller_maps_host_kind_and_caches_host_ancestor() {
    use crate::process::{HostAncestor, HostKind};

    assert_eq!(
        AdoptUpgradeController::watch_client_kind(HostKind::Desktop),
        WatchClientKind::Desktop
    );
    assert_eq!(
        AdoptUpgradeController::watch_client_kind(HostKind::Hub),
        WatchClientKind::CliHub
    );

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut controller = AdoptUpgradeController::new(
        tmp.path().join("config.json"),
        24141,
        "1.0.0".to_string(),
        None,
    );
    let hub = HostAncestor {
        pid: 4242,
        kind: HostKind::Hub,
    };
    controller.set_cached_host_ancestor(Some(hub));
    assert_eq!(controller.resolve_watch_host().await, Some(hub));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_summaries_backfill_task_attributes_usage_rows_and_exits_on_shutdown() {
    use companion_core::usage::{GeminiUsageMetadata, SqliteUsageSink, UsageEvent};
    use rusqlite::Connection;

    let tmp = tempfile::tempdir().expect("tempdir");
    let usage_dir = tmp.path().join("usage");
    let sink = Arc::new(SqliteUsageSink::new(&usage_dir).expect("sink"));

    let mut ev = UsageEvent::from_gemini(
        "gemini-4-neon",
        &GeminiUsageMetadata {
            prompt_token_count: 100,
            candidates_token_count: 10,
            cached_content_token_count: 0,
            thoughts_token_count: 0,
        },
        50,
    );
    ev.conversation_id = Some("conv_proxy_bf_01".to_string());
    sink.record_checked(&ev).expect("seed event");

    let summaries_db = tmp.path().join("cli_summaries.db");
    {
        let conn = Connection::open(&summaries_db).expect("open summaries");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, project_id TEXT NOT NULL);
             INSERT INTO conversation_summaries VALUES ('conv_proxy_bf_01', 'proj-cli-backfill');",
        )
        .expect("seed summaries");
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let handle = spawn_proxy_summaries_backfill_task(
        Arc::clone(&sink),
        vec![summaries_db],
        Duration::from_secs(60),
        shutdown_rx,
    )
    .expect("spawned");

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let rows = sink.read_all_events().expect("read events");
        if rows[0].project.as_deref() == Some("agy:proj-cli-backfill") {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for backfill");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("backfill task shuts down promptly")
        .expect("task join");
}
