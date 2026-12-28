use std::io::Read;

use tempfile::TempDir;

use super::*;

#[test]
fn redacted_control_token_generates_64_lowercase_hex_chars_and_redacts_debug() {
    let first = generate_control_token().expect("generate first control token");
    let second = generate_control_token().expect("generate second control token");

    assert_eq!(first.expose().len(), 64);
    assert_eq!(second.expose().len(), 64);
    assert_ne!(first.expose(), second.expose());
    assert!(
        first
            .expose()
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "control token must be 64 lowercase hex chars"
    );

    let debug_str = format!("{first:?}");
    assert_eq!(debug_str, "[REDACTED]");
    assert!(!debug_str.contains(first.expose()));
}

#[test]
fn proxy_pid_info_control_token_roundtrips_and_omits_none_while_redacting_debug() {
    let temp = TempDir::new().expect("tempdir");
    let pid_path = temp.path().join(PROXY_PID_FILENAME);

    let without_token = ProxyPidInfo::for_current_process(4141);
    let json_without = serde_json::to_string(&without_token).expect("serialize without token");
    assert!(!json_without.contains("control_token"));

    let token = generate_control_token().expect("generate control token");
    let raw_token = token.expose().to_string();
    let with_token = ProxyPidInfo::for_current_process(4141).with_control_token(token);
    let dbg = format!("{with_token:?}");
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains(&raw_token));

    let guard = write_proxy_pid(&pid_path, &with_token).expect("write proxy.pid with token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&pid_path)
            .expect("pid meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let loaded = read_proxy_pid(&pid_path)
        .expect("read proxy.pid")
        .expect("pid present");
    assert_eq!(loaded, with_token);
    assert_eq!(
        loaded
            .control_token
            .as_ref()
            .map(RedactedControlToken::expose),
        Some(raw_token.as_str())
    );
    drop(guard);
}

#[test]
fn resolve_runtime_data_dir_isolates_explicit_usage_dir_and_falls_back_to_default() {
    let temp = TempDir::new().expect("tempdir");

    // <tmp>/usage -> <tmp>
    let mut cfg = Config {
        usage_dir: Some(temp.path().join("usage")),
        ..Default::default()
    };
    assert_eq!(
        resolve_runtime_data_dir(&cfg).expect("usage parent"),
        temp.path()
    );

    // <tmp>/explicit_usage -> <tmp>/explicit_usage
    let explicit = temp.path().join("explicit_usage");
    cfg.usage_dir = Some(explicit.clone());
    assert_eq!(
        resolve_runtime_data_dir(&cfg).expect("explicit usage"),
        explicit
    );

    // Single-component relative "usage" has empty parent -> stays "usage"
    cfg.usage_dir = Some(PathBuf::from("usage"));
    assert_eq!(
        resolve_runtime_data_dir(&cfg).expect("relative usage"),
        PathBuf::from("usage")
    );

    // Root-level "/usage" has parent "/" (file_name() == None) -> stays "/usage"
    #[cfg(unix)]
    {
        cfg.usage_dir = Some(PathBuf::from("/usage"));
        assert_eq!(
            resolve_runtime_data_dir(&cfg).expect("root usage"),
            PathBuf::from("/usage")
        );
    }

    // Traversal rejected fail-closed
    cfg.usage_dir = Some(PathBuf::from("../escape/usage"));
    assert!(matches!(
        resolve_runtime_data_dir(&cfg),
        Err(CoreError::Fs(companion_core::FsError::ParentDirTraversal))
    ));

    // None -> delegates to default_dir provider without touching ambient XDG/HOME
    cfg.usage_dir = None;
    let fake_default = temp.path().join("fake-default-data");
    assert_eq!(
        resolve_runtime_data_dir_with_default(&cfg, || Ok(fake_default.clone()))
            .expect("default data dir"),
        fake_default
    );
    assert!(matches!(
        resolve_runtime_data_dir_with_default(&cfg, || Err(CoreError::HomeDirUnavailable)),
        Err(CoreError::HomeDirUnavailable)
    ));
}

#[test]
fn proxy_pid_writes_atomic_0600_json_and_guard_deletes_only_matching_pid() {
    let temp = TempDir::new().expect("tempdir");
    let runtime_dir = temp.path().join("runtime");
    let pid_path = runtime_dir.join(PROXY_PID_FILENAME);

    let info = ProxyPidInfo::for_current_process(4141);
    assert_eq!(info.pid, std::process::id());
    assert_eq!(info.port, 4141);
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert!(info.started_at_ms > 0);
    assert!(!info.binary_path.is_empty());

    let guard = write_proxy_pid(&pid_path, &info).expect("write proxy.pid");
    assert!(pid_path.is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&runtime_dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&pid_path)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    let loaded = read_proxy_pid(&pid_path)
        .expect("read pid")
        .expect("pid present");
    assert_eq!(loaded, info);

    // Dropping guard with matching PID removes the file.
    drop(guard);
    assert!(!pid_path.exists());

    // Guard MUST NOT delete proxy.pid if another daemon overwrote it with a different PID.
    let guard_old = write_proxy_pid(&pid_path, &info).expect("write old pid");
    let replacement = ProxyPidInfo {
        pid: info.pid.saturating_add(1),
        port: 4141,
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at_ms: info.started_at_ms + 10,
        binary_path: info.binary_path.clone(),
        control_token: None,
    };
    let guard_new = write_proxy_pid(&pid_path, &replacement).expect("write new pid");
    drop(guard_old);
    assert!(
        pid_path.is_file(),
        "old guard must not unlink proxy.pid owned by replacement PID"
    );
    assert_eq!(
        read_proxy_pid(&pid_path).expect("read").expect("some").pid,
        replacement.pid
    );
    drop(guard_new);
    assert!(!pid_path.exists());
}

#[test]
fn proxy_pid_guard_drop_preserves_version_skew_replacement_when_dropped_out_of_order() {
    let temp = TempDir::new().expect("tempdir");
    let pid_path = temp.path().join("proxy.pid");

    let stale = ProxyPidInfo {
        pid: 40_001,
        port: 31_415,
        version: "0.0.1-stale".to_string(),
        started_at_ms: 1_000,
        binary_path: "/old/agy-companion".to_string(),
        control_token: None,
    };
    let replacement = ProxyPidInfo {
        pid: 40_002,
        port: 31_415,
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at_ms: 2_000,
        binary_path: "/new/agy-companion".to_string(),
        control_token: None,
    };

    let stale_guard = write_proxy_pid(&pid_path, &stale).expect("write stale pid");
    let replacement_guard =
        write_proxy_pid(&pid_path, &replacement).expect("overwrite with replacement pid");

    // Old daemon finishes draining SSE and drops its guard AFTER new daemon wrote proxy.pid.
    drop(stale_guard);
    let after_stale_drop = read_proxy_pid(&pid_path)
        .expect("read proxy.pid")
        .expect("replacement proxy.pid must remain intact");
    assert_eq!(after_stale_drop, replacement);

    // New daemon's guard still cleans up its own proxy.pid on exit.
    drop(replacement_guard);
    assert!(!pid_path.exists());
}

#[test]
fn proxy_pid_guard_drop_waits_for_port_startup_lock_and_preserves_replacement() {
    let temp = TempDir::new().expect("tempdir");
    let pid_path = temp.path().join(PROXY_PID_FILENAME);
    let port = 31_415;

    let lock_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
        .expect("acquire startup lock")
        .expect("lock must be available");

    let stale = ProxyPidInfo {
        pid: 40_001,
        port,
        version: "0.0.1-stale".to_string(),
        started_at_ms: 1_000,
        binary_path: "/old/agy-companion".to_string(),
        control_token: None,
    };
    let replacement = ProxyPidInfo {
        pid: 40_002,
        port,
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at_ms: 2_000,
        binary_path: "/new/agy-companion".to_string(),
        control_token: None,
    };

    let stale_guard = write_proxy_pid(&pid_path, &stale).expect("write stale pid");

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let dropper = std::thread::spawn(move || {
        ready_tx.send(()).expect("signal ready");
        drop(stale_guard);
    });
    ready_rx.recv().expect("wait dropper start");
    std::thread::sleep(Duration::from_millis(40));

    assert_eq!(
        read_proxy_pid(&pid_path).expect("read while lock held"),
        Some(stale),
        "ProxyPidGuard::drop must block on proxy.<port>.lock instead of unlinking unlocked"
    );

    let replacement_guard =
        write_proxy_pid(&pid_path, &replacement).expect("write replacement pid");
    drop(lock_guard);
    dropper.join().expect("join dropper thread");

    assert_eq!(
        read_proxy_pid(&pid_path).expect("read after dropper completes"),
        Some(replacement),
        "replacement proxy.pid written under startup lock must be preserved"
    );
    drop(replacement_guard);
    assert!(!pid_path.exists());
}

#[test]
fn detached_daemon_command_builds_flags_and_scrubs_sidecar_and_ls_env() {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let cfg_path = tmp.path().join("cfg.json");
    let cmd = build_detached_proxy_daemon_command(
        Path::new("/usr/local/bin/agy-companion"),
        &cfg_path,
        DetachedDaemonOptions {
            port: 31_415,
            idle_shutdown_secs: 1800,
            watch_pid: Some(4242),
            replace_stale: true,
        },
    );
    assert_eq!(
        cmd.get_current_dir(),
        Some(tmp.path()),
        "detached daemon must pin a live current_dir instead of inheriting sidecar plugin cwd"
    );
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cfg_str = cfg_path.to_string_lossy().into_owned();
    assert_eq!(
        args,
        vec![
            "serve",
            "--idle-shutdown-secs",
            "1800",
            "--port",
            "31415",
            "--config",
            &cfg_str,
            "--watch-pid",
            "4242",
            "--replace-stale",
        ]
    );

    assert!(
        cmd.get_envs().any(|(k, v)| {
            k == crate::launch::AGY_COMPANION_FORCE_SUBCOMMAND_ENV
                && v == Some(std::ffi::OsStr::new("1"))
        }),
        "detached daemon command must set AGY_COMPANION_FORCE_SUBCOMMAND=1"
    );

    let removed_envs: Vec<String> = cmd
        .get_envs()
        .filter(|&(_, v)| v.is_none())
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    for key in [
        crate::sidecar_ui::SIDECAR_WEB_PORT_ENV,
        crate::sidecar_ui::SIDECAR_UI_TOKEN_ENV,
        companion_providers::ANTIGRAVITY_LS_ADDRESS_ENV_VAR,
        companion_providers::ANTIGRAVITY_CSRF_TOKEN_ENV_VAR,
        crate::plugin_upgrade::PLUGIN_DIR_ENV,
        "CLOUD_CODE_URL",
        "GOOGLE_GEMINI_BASE_URL",
        "AGY_COMPANION_HOOK_ACTIVE",
        companion_core::integration::PARENT_HYBRID_ACTIVE_ENV,
    ] {
        assert!(
            removed_envs.iter().any(|k| k == key),
            "expected detached daemon command to scrub {key}, got {removed_envs:?}"
        );
    }
    #[cfg(debug_assertions)]
    for key in [
        crate::serve::TEST_HEALTH_VERSION_ENV,
        crate::plugin_upgrade::TEST_PLUGIN_POLL_MS_ENV,
        crate::update_manager::TEST_NPM_REGISTRY_URL_ENV,
        crate::update_manager::TEST_PYPI_REGISTRY_URL_ENV,
        crate::update_manager::TEST_GITHUB_API_URL_ENV,
        crate::update_manager::TEST_GITHUB_WEB_URL_ENV,
    ] {
        assert!(
            removed_envs.iter().any(|k| k == key),
            "expected detached daemon command to scrub {key}, got {removed_envs:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn proxy_pid_rejects_symlink_and_fifo_fail_closed() {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    let temp = TempDir::new().expect("tempdir");
    let real_target = temp.path().join("victim.txt");
    fs::write(&real_target, "do-not-overwrite").expect("write victim");

    let link_pid = temp.path().join("symlink.pid");
    symlink(&real_target, &link_pid).expect("symlink pid");

    let info = ProxyPidInfo::for_current_process(4141);
    assert!(write_proxy_pid(&link_pid, &info).is_err());
    assert!(read_proxy_pid(&link_pid).is_err());
    assert_eq!(
        fs::read_to_string(&real_target).expect("read victim"),
        "do-not-overwrite"
    );

    let fifo_pid = temp.path().join("fifo.pid");
    let status = Command::new("mkfifo")
        .arg(&fifo_pid)
        .status()
        .expect("mkfifo");
    assert!(status.success());
    assert!(write_proxy_pid(&fifo_pid, &info).is_err());
    assert!(read_proxy_pid(&fifo_pid).is_err());
}

#[test]
fn rotating_file_writer_rotates_at_threshold_enforces_0600_and_rejects_symlink_or_fifo() {
    let temp = TempDir::new().expect("tempdir");
    let log_dir = temp.path().join("logs");
    let log_path = log_dir.join(PROXY_LOG_FILENAME);
    let rotated_path = log_dir.join(PROXY_LOG_ROTATED_FILENAME);

    let writer = RotatingFileWriter::open(log_path.clone(), 100).expect("open rotating log");
    writer.write_bytes(&[b'a'; 60]).expect("write 1");
    writer
        .write_bytes(&[b'b'; 60])
        .expect("write 2 triggers rotation");
    writer.flush().expect("flush");

    assert!(log_path.is_file());
    assert!(rotated_path.is_file());
    assert_eq!(fs::read(&rotated_path).expect("read .1"), vec![b'a'; 60]);
    assert_eq!(fs::read(&log_path).expect("read log"), vec![b'b'; 60]);

    // Single oversized line (> max_bytes) rotates previous contents once and writes cleanly.
    writer
        .write_bytes(&[b'c'; 250])
        .expect("write oversized single line");
    writer.flush().expect("flush oversized");
    assert_eq!(fs::read(&rotated_path).expect("read .1"), vec![b'b'; 60]);
    assert_eq!(fs::read(&log_path).expect("read log"), vec![b'c'; 250]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::process::Command;

        assert_eq!(
            fs::metadata(&log_dir).expect("dir").permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&log_path).expect("log").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&rotated_path)
                .expect("rot")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // Symlink at proxy.log rejected
        let sym_log = temp.path().join("sym.log");
        let victim = temp.path().join("victim.log");
        fs::write(&victim, "keep").expect("write victim");
        symlink(&victim, &sym_log).expect("symlink log");
        assert!(RotatingFileWriter::open(sym_log, 100).is_err());
        assert_eq!(fs::read_to_string(&victim).expect("read victim"), "keep");

        // Symlink at proxy.log.1 rejected
        let rot_dir = temp.path().join("rot_sym");
        fs::create_dir(&rot_dir).expect("mkdir");
        symlink(&victim, rot_dir.join(PROXY_LOG_ROTATED_FILENAME)).expect("symlink .1");
        assert!(RotatingFileWriter::open(rot_dir.join(PROXY_LOG_FILENAME), 100).is_err());

        // FIFO at proxy.log rejected without hanging
        let fifo_log = temp.path().join("fifo.log");
        let status = Command::new("mkfifo")
            .arg(&fifo_log)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        assert!(RotatingFileWriter::open(fifo_log, 100).is_err());
    }
}

#[test]
fn read_proxy_pid_accepts_minimal_json_with_defaults() {
    let temp = TempDir::new().expect("tempdir");
    let pid_path = temp.path().join(PROXY_PID_FILENAME);
    fs::write(
        &pid_path,
        r#"{"pid": 12345, "port": 4141, "version": "0.1.0"}"#,
    )
    .expect("write minimal pid");

    let info = read_proxy_pid(&pid_path)
        .expect("read pid")
        .expect("pid info present");
    assert_eq!(info.pid, 12345);
    assert_eq!(info.port, 4141);
    assert_eq!(info.version, "0.1.0");
    assert_eq!(info.started_at_ms, 0);
    assert!(info.binary_path.is_empty());
    assert!(info.control_token.is_none());
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_fast_exiting_child() -> std::process::Child {
    std::process::Command::new(std::env::current_exe().expect("current_exe"))
        .arg("--exact")
        .arg("__nonexistent_daemon_test_case__")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn fast-exiting child")
}

fn spawn_long_lived_child() -> KillOnDrop {
    #[cfg(unix)]
    let child = std::process::Command::new("sleep")
        .arg("10")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn sleep child");
    #[cfg(windows)]
    let child = std::process::Command::new("cmd")
        .args(["/C", "ping -n 11 127.0.0.1 >nul"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn ping child");
    KillOnDrop(child)
}

#[tokio::test]
async fn wait_for_daemon_healthy_returns_exited_early_immediately_on_child_crash() {
    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let closed_port = closed.local_addr().expect("addr").port();
    drop(closed);

    let mut child = spawn_fast_exiting_child();
    let started = Instant::now();
    let outcome = wait_for_daemon_healthy(
        &probe,
        &mut child,
        WaitHealthyOptions {
            port: closed_port,
            total_timeout: Duration::from_secs(5),
            poll_interval: Duration::from_millis(50),
            probe_timeout: Duration::from_millis(250),
            expected_version: None,
        },
    )
    .await;

    assert!(
        matches!(
            outcome,
            WaitHealthyOutcome::ExitedEarly {
                last_observed_version: None,
                ..
            }
        ),
        "expected ExitedEarly, got {outcome:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "early child exit must return promptly instead of waiting 5s: {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_for_daemon_healthy_succeeds_via_final_probe_when_child_exits_after_winner_binds() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;

    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let router = axum::Router::new().route(
        "/health",
        get(move || {
            let hits = Arc::clone(&hits_clone);
            async move {
                let count = hits.fetch_add(1, Ordering::SeqCst);
                if count == 0 {
                    // Poll #1 fails so wait_for_daemon_healthy enters the child.try_wait()
                    // early-exit branch and MUST issue the post-exit final bind-race probe.
                    (StatusCode::SERVICE_UNAVAILABLE, "starting").into_response()
                } else {
                    (StatusCode::OK, axum::Json(HealthResponse::ok("0.1.0"))).into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let mut child = std::process::Command::new(std::env::current_exe().expect("current_exe"))
        .arg("--exact")
        .arg("__nonexistent_daemon_test_case__")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn fast-exiting child");
    // Drain piped stdout to EOF so the child has definitely exited before poll #1 runs,
    // without calling wait()/try_wait() prematurely.
    if let Some(mut stdout) = child.stdout.take() {
        let mut sink = Vec::new();
        let _ = stdout.read_to_end(&mut sink);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let started = Instant::now();
    let outcome = wait_for_daemon_healthy(
        &probe,
        &mut child,
        WaitHealthyOptions {
            port,
            total_timeout: Duration::from_secs(2),
            // Deliberately longer than total_timeout so a second probe can ONLY happen via
            // the post-exit final bind-race probe inside the child.try_wait() branch.
            poll_interval: Duration::from_secs(5),
            probe_timeout: Duration::from_millis(1000),
            expected_version: None,
        },
    )
    .await;
    handle.abort();

    assert_eq!(
        outcome,
        WaitHealthyOutcome::Ready(HealthResponse::ok("0.1.0"))
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "expected poll #1 (503) followed by post-exit final bind-race probe #2 (200)"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "post-exit final probe must complete immediately without sleeping poll_interval: {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_for_daemon_healthy_requires_exact_version_match_and_tracks_stale_version() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::routing::get;

    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");

    // 1. Stale version stays bound while child runs -> TimedOut with last_observed_version
    let stale_router = axum::Router::new().route(
        "/health",
        get(|| async { axum::Json(HealthResponse::ok("0.0.9")) }),
    );
    let stale_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stale");
    let stale_port = stale_listener.local_addr().expect("addr").port();
    let stale_handle = tokio::spawn(async move {
        let _ = axum::serve(stale_listener, stale_router).await;
    });
    tokio::task::yield_now().await;

    let mut running_child = spawn_long_lived_child();
    let stale_outcome = wait_for_daemon_healthy(
        &probe,
        &mut running_child.0,
        WaitHealthyOptions {
            port: stale_port,
            total_timeout: Duration::from_millis(300),
            poll_interval: Duration::from_millis(25),
            probe_timeout: Duration::from_millis(1000),
            expected_version: Some("0.1.0"),
        },
    )
    .await;
    assert_eq!(
        stale_outcome,
        WaitHealthyOutcome::TimedOut {
            last_observed_version: Some("0.0.9".to_string()),
        }
    );
    stale_handle.abort();

    // 2. Transitions from stale "0.0.9" on poll 1 to expected "0.1.0" on poll 2 -> Ready!
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let upgrade_router = axum::Router::new().route(
        "/health",
        get(move || {
            let hits = Arc::clone(&hits_clone);
            async move {
                let count = hits.fetch_add(1, Ordering::SeqCst);
                let ver = if count == 0 { "0.0.9" } else { "0.1.0" };
                axum::Json(HealthResponse::ok(ver))
            }
        }),
    );
    let upgrade_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upgrade");
    let upgrade_port = upgrade_listener.local_addr().expect("addr").port();
    let upgrade_handle = tokio::spawn(async move {
        let _ = axum::serve(upgrade_listener, upgrade_router).await;
    });
    tokio::task::yield_now().await;

    let upgrade_outcome = wait_for_daemon_healthy(
        &probe,
        &mut running_child.0,
        WaitHealthyOptions {
            port: upgrade_port,
            total_timeout: Duration::from_secs(2),
            poll_interval: Duration::from_millis(20),
            probe_timeout: Duration::from_millis(1000),
            expected_version: Some("0.1.0"),
        },
    )
    .await;
    assert_eq!(
        upgrade_outcome,
        WaitHealthyOutcome::Ready(HealthResponse::ok("0.1.0"))
    );
    assert!(
        hits.load(Ordering::SeqCst) >= 2,
        "must poll past initial stale response until version matches"
    );
    upgrade_handle.abort();
}

#[tokio::test]
async fn wait_for_daemon_healthy_times_out_cleanly_while_child_running() {
    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let closed_port = closed.local_addr().expect("addr").port();
    drop(closed);

    let mut running_child = spawn_long_lived_child();
    let outcome = wait_for_daemon_healthy(
        &probe,
        &mut running_child.0,
        WaitHealthyOptions {
            port: closed_port,
            total_timeout: Duration::from_millis(150),
            poll_interval: Duration::from_millis(25),
            probe_timeout: Duration::from_millis(100),
            expected_version: None,
        },
    )
    .await;
    assert_eq!(
        outcome,
        WaitHealthyOutcome::TimedOut {
            last_observed_version: None,
        }
    );
}

#[test]
fn port_startup_lock_enforces_mutual_exclusion_persists_zero_bytes_and_never_unlinks_on_drop() {
    let temp = TempDir::new().expect("tempdir");
    let runtime_dir = temp.path().join("runtime");
    let expected_path = port_startup_lock_path(&runtime_dir, 4141);
    assert_eq!(expected_path, runtime_dir.join("proxy.4141.lock"));

    let guard1 = PortStartupLockGuard::try_acquire(&runtime_dir, 4141)
        .expect("first try_acquire")
        .expect("lock must be acquired when free");
    assert_eq!(guard1.path(), expected_path);
    assert!(expected_path.is_file());
    assert_eq!(fs::metadata(&expected_path).expect("meta").len(), 0);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&runtime_dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&expected_path)
            .expect("lock meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // Contention while guard1 is held returns None / WouldBlock.
    assert!(
        PortStartupLockGuard::try_acquire(&runtime_dir, 4141)
            .expect("contended try_acquire")
            .is_none()
    );
    let pending = PendingPortStartupLock::open(&runtime_dir, 4141).expect("open pending");
    assert_eq!(pending.path(), expected_path);
    let pending = match pending.try_lock().expect("pending try_lock") {
        PortStartupLockAttempt::WouldBlock(p) => p,
        PortStartupLockAttempt::Acquired(_) => {
            panic!("lock must not be acquired while guard1 is held")
        }
    };

    // Dropping guard1 unlocks without unlinking or mutating the 0-byte lockfile.
    drop(guard1);
    assert!(
        expected_path.is_file(),
        "proxy.<port>.lock must never be unlinked on drop"
    );
    assert_eq!(
        fs::metadata(&expected_path).expect("meta after drop").len(),
        0
    );

    // Existing pending handle can now acquire the lock cleanly.
    let guard2 = match pending.try_lock().expect("retry pending try_lock") {
        PortStartupLockAttempt::Acquired(g) => g,
        PortStartupLockAttempt::WouldBlock(_) => {
            panic!("pending lock must acquire after guard1 drops")
        }
    };
    drop(guard2);
    assert!(expected_path.is_file());
}

#[test]
fn port_startup_lock_is_independent_per_port() {
    let temp = TempDir::new().expect("tempdir");
    let runtime_dir = temp.path().join("runtime");

    let guard_a = PortStartupLockGuard::try_acquire(&runtime_dir, 4141)
        .expect("acquire 4141")
        .expect("4141 acquired");
    let guard_b = PortStartupLockGuard::try_acquire(&runtime_dir, 4142)
        .expect("acquire 4142")
        .expect("4142 must be independent of 4141");

    assert_ne!(guard_a.path(), guard_b.path());
    drop(guard_b);
    drop(guard_a);
}

#[test]
fn port_startup_lock_rejects_symlinks_fifo_dir_and_traversal_fail_closed() {
    let temp = TempDir::new().expect("tempdir");

    // Path traversal / NUL rejected fail-closed.
    assert!(matches!(
        PendingPortStartupLock::open(Path::new("../escape"), 4141),
        Err(CliError::Core(CoreError::Fs(
            companion_core::FsError::ParentDirTraversal
        )))
    ));
    assert!(matches!(
        PendingPortStartupLock::open(Path::new("bad\0dir"), 4141),
        Err(CliError::Core(CoreError::Fs(
            companion_core::FsError::ContainsNul
        )))
    ));

    // Directory at proxy.<port>.lock rejected fail-closed.
    let dir_conflict_root = temp.path().join("dir_conflict");
    fs::create_dir_all(port_startup_lock_path(&dir_conflict_root, 4141)).expect("mkdir lock");
    assert!(matches!(
        PendingPortStartupLock::open(&dir_conflict_root, 4141),
        Err(CliError::InvalidDataDir { .. })
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::process::Command;

        // Symlinked runtime_data_dir rejected fail-closed.
        let real_dir = temp.path().join("real_dir");
        fs::create_dir(&real_dir).expect("mkdir real");
        let sym_dir = temp.path().join("sym_dir");
        symlink(&real_dir, &sym_dir).expect("symlink dir");
        assert!(matches!(
            PendingPortStartupLock::open(&sym_dir, 4141),
            Err(CliError::InvalidDataDir { .. })
        ));

        // Symlinked lockfile pointing to victim file rejected without touching victim.
        let lock_dir = temp.path().join("lock_sym");
        fs::create_dir(&lock_dir).expect("mkdir lock_sym");
        let victim = temp.path().join("victim.txt");
        fs::write(&victim, "keep-intact").expect("write victim");
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).expect("chmod victim");
        symlink(&victim, port_startup_lock_path(&lock_dir, 4141)).expect("symlink lock");
        assert!(matches!(
            PendingPortStartupLock::open(&lock_dir, 4141),
            Err(CliError::InvalidDataDir { .. })
        ));
        assert_eq!(fs::read_to_string(&victim).expect("victim"), "keep-intact");
        assert_eq!(
            fs::metadata(&victim)
                .expect("victim meta")
                .permissions()
                .mode()
                & 0o777,
            0o644
        );

        // FIFO at lockfile path rejected immediately without hanging on open.
        let fifo_dir = temp.path().join("lock_fifo");
        fs::create_dir(&fifo_dir).expect("mkdir fifo_dir");
        let fifo_path = port_startup_lock_path(&fifo_dir, 4141);
        let status = Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        assert!(matches!(
            PendingPortStartupLock::open(&fifo_dir, 4141),
            Err(CliError::InvalidDataDir { .. })
        ));
    }
}

#[test]
fn port_startup_lock_retries_only_concurrent_modification_up_to_limit() {
    let temp = TempDir::new().expect("tempdir");
    let lock_path = temp.path().join("proxy.4141.lock");
    let open_dummy = || {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open dummy");
        let meta = file.metadata().expect("meta");
        (file, meta)
    };

    // 3 ConcurrentModification errors followed by Ok succeeds on attempt 4.
    let mut attempts = 0usize;
    let ok = open_verified_port_startup_lock_with(&lock_path, |p| {
        attempts += 1;
        if attempts <= PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES {
            Err(FsError::ConcurrentModification {
                path: p.to_path_buf(),
            })
        } else {
            Ok(open_dummy())
        }
    });
    assert!(ok.is_ok(), "expected retry recovery on 4th attempt");
    assert_eq!(attempts, PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES + 1);

    // 4 consecutive ConcurrentModification errors fail closed.
    let mut attempts = 0usize;
    let exhausted = open_verified_port_startup_lock_with(&lock_path, |p| {
        attempts += 1;
        Err(FsError::ConcurrentModification {
            path: p.to_path_buf(),
        })
    });
    assert!(matches!(exhausted, Err(CliError::InvalidDataDir { .. })));
    assert_eq!(attempts, PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES + 1);

    // SymlinkRejected, NotRegularFile, and Io fail closed immediately on attempt 1 (zero retries).
    for (make_err, expected_is_invalid_dir) in [
        (
            Box::new(|p: &Path| FsError::SymlinkRejected {
                path: p.to_path_buf(),
            }) as Box<dyn Fn(&Path) -> FsError>,
            true,
        ),
        (
            Box::new(|p: &Path| FsError::NotRegularFile {
                path: p.to_path_buf(),
            }),
            true,
        ),
        (
            Box::new(|p: &Path| FsError::Io {
                path: p.to_path_buf(),
                source: io::Error::new(ErrorKind::PermissionDenied, "denied"),
            }),
            false,
        ),
    ] {
        let mut attempts = 0usize;
        let err = open_verified_port_startup_lock_with(&lock_path, |p| {
            attempts += 1;
            Err(make_err(p))
        })
        .expect_err("must fail closed");
        assert_eq!(attempts, 1, "non-race error must not retry");
        if expected_is_invalid_dir {
            assert!(matches!(err, CliError::InvalidDataDir { .. }));
        } else {
            assert!(matches!(err, CliError::Io(_)));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn register_watch_pid_with_retry_handles_success_permanent_reject_transient_retry_and_fail_closed()
 {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::post;
    use companion_providers::probe_client::{PROXY_CONTROL_TOKEN_HEADER, WatchPidResponse};
    use tokio::net::TcpListener;

    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
    let self_pid = std::process::id();
    let expected_identity =
        crate::process::snapshot_watched_process(self_pid).expect("snapshot self");

    // 1. Dead/invalid PID short-circuits before reading proxy.pid or hitting server.
    let tmp = TempDir::new().expect("tempdir");
    let missing_pid_path = tmp.path().join(PROXY_PID_FILENAME);
    assert!(
        !register_watch_pid_with_retry_window(
            &probe,
            &missing_pid_path,
            4141,
            0,
            WatchClientKind::Desktop,
            Duration::from_millis(200),
        )
        .await
    );

    // 2. Permanent HTTP rejections (400, 409, 410, 415, 429) must fail immediately on 1st attempt.
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::CONFLICT,
        StatusCode::GONE,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let router = Router::new().route(
            "/_internal/watch-pid",
            post(move || {
                let h = Arc::clone(&hits_clone);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    status
                }
            }),
        );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        let tok = generate_control_token().expect("tok");
        let pid_path = tmp.path().join(format!("perm_{}.pid", status.as_u16()));
        let _guard = write_proxy_pid(
            &pid_path,
            &ProxyPidInfo::for_current_process(port).with_control_token(tok),
        )
        .expect("write pid");

        assert!(
            !register_watch_pid_with_retry_window(
                &probe,
                &pid_path,
                port,
                self_pid,
                WatchClientKind::Cli,
                Duration::from_millis(300),
            )
            .await
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "permanent status {status} must not retry"
        );
        handle.abort();
    }

    // 3. Transient failures (missing control_token -> 503 -> 401 -> 200 OK) retry and succeed.
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let expected_tok = generate_control_token().expect("tok");
    let expected_tok_str = expected_tok.expose().to_string();
    let tok_for_handler = expected_tok_str.clone();
    let expected_start_tok = expected_identity.start_token.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let router = Router::new().route(
        "/_internal/watch-pid",
        post(move |headers: HeaderMap, body: String| {
            let h = Arc::clone(&hits_clone);
            let tok = tok_for_handler.clone();
            let start_tok = expected_start_tok.clone();
            async move {
                let n = h.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    return (StatusCode::SERVICE_UNAVAILABLE, "").into_response();
                }
                if n == 2 {
                    return (StatusCode::UNAUTHORIZED, "").into_response();
                }
                let got_tok = headers
                    .get(PROXY_CONTROL_TOKEN_HEADER)
                    .and_then(|v| v.to_str().ok());
                assert_eq!(got_tok, Some(tok.as_str()));
                let parsed: WatchPidRequest = serde_json::from_str(&body).expect("json body");
                assert_eq!(parsed.pid, self_pid);
                assert_eq!(parsed.kind, Some(WatchClientKind::Desktop));
                assert_eq!(parsed.start_token, start_tok);
                axum::Json(WatchPidResponse {
                    ok: true,
                    pid: self_pid,
                    watched_count: 1,
                    proxy_version: "0.0.0".to_string(),
                    port,
                })
                .into_response()
            }
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let transient_pid_path = tmp.path().join("transient.pid");
    // Initially omit control_token (mid-rotation), then write with token on background task.
    let _no_tok_guard = write_proxy_pid(
        &transient_pid_path,
        &ProxyPidInfo::for_current_process(port),
    )
    .expect("write pid without token");
    let path_for_writer = transient_pid_path.clone();
    let tok_for_writer = expected_tok.clone();
    let rotated_guard: Arc<std::sync::Mutex<Option<ProxyPidGuard>>> =
        Arc::new(std::sync::Mutex::new(None));
    let rotated_guard_clone = Arc::clone(&rotated_guard);
    let writer_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let guard = write_proxy_pid(
            &path_for_writer,
            &ProxyPidInfo::for_current_process(port).with_control_token(tok_for_writer),
        )
        .expect("write rotated pid");
        *rotated_guard_clone.lock().unwrap() = Some(guard);
    });

    assert!(
        register_watch_pid_with_retry_window(
            &probe,
            &transient_pid_path,
            port,
            self_pid,
            WatchClientKind::Desktop,
            Duration::from_millis(1000),
        )
        .await
    );
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    let _ = writer_task.await;
    handle.abort();

    // 4. Symlinked proxy.pid fails closed immediately without hitting server.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let sym_hits = Arc::new(AtomicUsize::new(0));
        let sym_hits_clone = Arc::clone(&sym_hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let sym_port = listener.local_addr().expect("addr").port();
        let router = Router::new().route(
            "/_internal/watch-pid",
            post(move || {
                let h = Arc::clone(&sym_hits_clone);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        let real_pid = tmp.path().join("real_sym_target.pid");
        let _guard = write_proxy_pid(
            &real_pid,
            &ProxyPidInfo::for_current_process(sym_port).with_control_token(expected_tok),
        )
        .expect("write real pid");
        let sym_pid = tmp.path().join("symlink.pid");
        symlink(&real_pid, &sym_pid).expect("symlink pid");

        assert!(
            !register_watch_pid_with_retry_window(
                &probe,
                &sym_pid,
                sym_port,
                self_pid,
                WatchClientKind::Desktop,
                Duration::from_millis(300),
            )
            .await
        );
        assert_eq!(sym_hits.load(Ordering::SeqCst), 0);
        handle.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn register_watch_pid_identity_with_retry_preserves_start_token_and_skips_recycled_pid() {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::routing::post;
    use companion_providers::probe_client::{WatchPidRequest, WatchPidResponse};
    use tokio::net::TcpListener;

    let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
    let self_pid = std::process::id();
    let real_id = crate::process::snapshot_watched_process(self_pid).expect("snapshot self");
    let tmp = TempDir::new().expect("tempdir");

    let recorded: Arc<Mutex<Vec<WatchPidRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = Arc::clone(&recorded);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let router = Router::new().route(
        "/_internal/watch-pid",
        post(move |body: String| {
            let rec = Arc::clone(&recorded_clone);
            async move {
                let parsed: WatchPidRequest = serde_json::from_str(&body).expect("json");
                let pid = parsed.pid;
                rec.lock().unwrap().push(parsed);
                axum::Json(WatchPidResponse {
                    ok: true,
                    pid,
                    watched_count: 1,
                    proxy_version: "0.0.0".to_string(),
                    port,
                })
            }
        }),
    );
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let tok = generate_control_token().expect("tok");
    let pid_path = tmp.path().join(PROXY_PID_FILENAME);
    let _guard = write_proxy_pid(
        &pid_path,
        &ProxyPidInfo::for_current_process(port).with_control_token(tok),
    )
    .expect("write pid");

    // 1. Mismatched start_token (recycled PID) must be skipped without contacting server.
    assert!(
        !register_watch_pid_identity_with_retry_window(
            &probe,
            &pid_path,
            port,
            &WatchedProcessIdentity {
                pid: self_pid,
                start_token: Some("recycled-old-start-token".to_string()),
            },
            WatchClientKind::Cli,
            Duration::from_millis(200),
        )
        .await
    );
    assert!(recorded.lock().unwrap().is_empty());

    // 2. Preserves start_token: None instead of re-snapshotting a new token.
    assert!(
        register_watch_pid_identity_with_retry_window(
            &probe,
            &pid_path,
            port,
            &WatchedProcessIdentity {
                pid: self_pid,
                start_token: None,
            },
            WatchClientKind::CliHub,
            Duration::from_millis(200),
        )
        .await
    );

    // 3. Preserves exact matching start_token.
    assert!(
        register_watch_pid_identity_with_retry_window(
            &probe,
            &pid_path,
            port,
            &WatchedProcessIdentity {
                pid: self_pid,
                start_token: real_id.start_token.clone(),
            },
            WatchClientKind::CliServer,
            Duration::from_millis(200),
        )
        .await
    );

    let items = recorded.lock().unwrap().clone();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].start_token, None);
    assert_eq!(items[0].kind, Some(WatchClientKind::CliHub));
    assert_eq!(items[1].start_token, real_id.start_token);
    assert_eq!(items[1].kind, Some(WatchClientKind::CliServer));

    handle.abort();
}
