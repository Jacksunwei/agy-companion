use std::sync::Arc;
use std::time::{Duration, Instant};

use companion_cli::daemon::{ProxyPidInfo, read_proxy_pid};
use companion_core::{ApiKey, AuthStore, FileAuthStore, GeminiCredentials, HealthResponse};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::common::ChildGuard;
#[cfg(unix)]
use crate::common::{DetachedPidFileGuard, copy_cli_binary, isolated_cli_command_for_exe};
use crate::common::{
    config_with_port, free_loopback_port, isolated_cli_command, loopback_http_client,
    run_with_captured_files, spawn_mock_health, spawn_serve_and_wait_healthy,
    spawn_with_captured_files,
};

async fn spawn_notify_gated_sse_upstream()
-> (u16, Arc<Notify>, Arc<Notify>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock sse upstream");
    let port = listener.local_addr().expect("upstream addr").port();
    let chunk1_sent = Arc::new(Notify::new());
    let release_chunk2 = Arc::new(Notify::new());
    let chunk1_sent_bg = Arc::clone(&chunk1_sent);
    let release_chunk2_bg = Arc::clone(&release_chunk2);

    let handle = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await;
            let chunk1 =
                b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"part1\"}]}}]}\n\n";
            let _ = stream
                .write_all(format!("{:x}\r\n", chunk1.len()).as_bytes())
                .await;
            let _ = stream.write_all(chunk1).await;
            let _ = stream.write_all(b"\r\n").await;
            let _ = stream.flush().await;

            chunk1_sent_bg.notify_one();
            release_chunk2_bg.notified().await;

            let chunk2 = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"part2\"}]}}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5}}\n\n";
            let _ = stream
                .write_all(format!("{:x}\r\n", chunk2.len()).as_bytes())
                .await;
            let _ = stream.write_all(chunk2).await;
            let _ = stream.write_all(b"\r\n0\r\n\r\n").await;
            let _ = stream.flush().await;
        }
    });
    tokio::task::yield_now().await;
    (port, chunk1_sent, release_chunk2, handle)
}

fn write_test_config_with_upstream(
    temp: &TempDir,
    upstream_port: Option<u16>,
) -> std::path::PathBuf {
    let cfg_path = temp.path().join("config.json");
    let usage_dir = temp.path().join("usage");

    let mut cfg = config_with_port(free_loopback_port());
    if let Some(port) = upstream_port {
        cfg.providers.gemini.base_url = format!("http://127.0.0.1:{port}");
    }
    cfg.usage_dir = Some(usage_dir);
    cfg.save_secure(&cfg_path).expect("save_secure");
    FileAuthStore::for_config_path(&cfg_path)
        .expect("auth store")
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyLifecycleTestKey1").unwrap(),
        ))
        .expect("save gemini auth");
    cfg_path
}

async fn poll_health(client: &reqwest::Client, port: u16) -> Option<HealthResponse> {
    let resp = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .timeout(Duration::from_millis(1000))
        .send()
        .await
        .ok()?;
    if resp.status() != reqwest::StatusCode::OK {
        return None;
    }
    resp.json::<HealthResponse>().await.ok()
}

async fn expect_healthy(client: &reqwest::Client, port: u16, context: &str) -> HealthResponse {
    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        if let Some(health) = poll_health(client, port).await {
            return health;
        }
        assert!(Instant::now() < deadline, "{context} (port={port})");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_watch_pid_waits_for_in_flight_stream_then_exits_promptly() {
    let (upstream_port, chunk1_sent, release_chunk2, upstream_handle) =
        spawn_notify_gated_sse_upstream().await;

    // Sacrificial watched process (cross-platform: another isolated serve instance on its own port).
    let watched_temp = TempDir::new().expect("watched tempdir");
    let watched_cfg = write_test_config_with_upstream(&watched_temp, None);
    let client = loopback_http_client();
    let (watched_guard, _watched_port, _) =
        spawn_serve_and_wait_healthy(client, &watched_cfg, |port| {
            let mut cmd = isolated_cli_command(watched_temp.path());
            cmd.args(["serve", "--port", &port.to_string(), "--config"])
                .arg(&watched_cfg);
            cmd
        })
        .await;
    let watched_pid = watched_guard.id();

    let temp = TempDir::new().expect("target tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, Some(upstream_port));

    let (mut target_guard, port, initial_resp) =
        spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(temp.path());
            cmd.args(["serve", "--port", &port.to_string(), "--config"])
                .arg(&cfg_path)
                .args([
                    "--watch-pid",
                    &watched_pid.to_string(),
                    "--idle-shutdown-secs",
                    "1800",
                ]);
            cmd
        })
        .await;
    let initial_health: HealthResponse = initial_resp.json().await.expect("parse initial health");
    assert_eq!(initial_health.role.as_deref(), Some("bootstrap"));

    let pid_path = temp.path().join("proxy.pid");
    assert!(pid_path.is_file());

    // Start an in-flight SSE stream and wait until chunk 1 has been sent by upstream.
    let stream_client = client.clone();
    let stream_task = tokio::spawn(async move {
        let resp = stream_client
            .post(format!(
                "http://127.0.0.1:{port}/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse"
            ))
            .header("content-type", "application/json")
            .body(r#"{"contents":[{"parts":[{"text":"hi"}]}]}"#)
            .send()
            .await
            .expect("stream request");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        resp.text().await.expect("read full stream")
    });

    tokio::time::timeout(Duration::from_secs(3), chunk1_sent.notified())
        .await
        .expect("upstream should send chunk 1");

    // Terminate the watched parent PID while the SSE stream is still in flight.
    watched_guard.kill_and_wait().expect("kill watched process");

    // Wait longer than WATCH_PID_POLL_INTERVAL (500ms); proxy MUST remain alive while streaming.
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(
        target_guard.try_wait().expect("try_wait").is_none(),
        "proxy must wait for in-flight SSE stream before exiting after watched PID dies"
    );

    // Release chunk 2 + EOF so the SSE stream completes cleanly.
    release_chunk2.notify_one();
    let stream_body = tokio::time::timeout(Duration::from_secs(3), stream_task)
        .await
        .expect("stream task should finish")
        .expect("join stream task");
    assert!(stream_body.contains("part1"));
    assert!(stream_body.contains("part2"));

    // Now that in_flight_requests == 0, proxy must exit 0 promptly (far below 1800s idle fallback).
    let output = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::task::spawn_blocking(move || target_guard.wait_with_output()),
    )
    .await
    .expect("serve did not exit promptly after watched PID died and stream drained")
    .expect("join wait")
    .expect("wait_with_output");
    assert_eq!(
        output.status.code(),
        Some(0),
        "--watch-pid shutdown must exit 0; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !pid_path.exists(),
        "proxy.pid must be removed on clean --watch-pid shutdown"
    );

    upstream_handle.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_replace_stale_hands_off_port_without_dropping_active_sse_or_clobbering_pid() {
    let (upstream_port, chunk1_sent, release_chunk2, upstream_handle) =
        spawn_notify_gated_sse_upstream().await;

    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, Some(upstream_port));
    let pid_path = temp.path().join("proxy.pid");
    let client = loopback_http_client();

    // 1. Spawn stale-version daemon using debug test health version override.
    let (old_guard, port, old_resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.1-stale")
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;
    let old_pid = old_guard.id();
    let old_health: HealthResponse = old_resp.json().await.expect("parse old health");
    assert_eq!(old_health.version, "0.0.1-stale");
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read old pid")
            .expect("some")
            .pid,
        old_pid
    );

    // 2. Open an active SSE stream on the stale daemon and wait until chunk 1 is sent.
    let stream_client = client.clone();
    let stream_task = tokio::spawn(async move {
        let resp = stream_client
            .post(format!(
                "http://127.0.0.1:{port}/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse"
            ))
            .header("content-type", "application/json")
            .body(r#"{"contents":[{"parts":[{"text":"hi"}]}]}"#)
            .send()
            .await
            .expect("stream request");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        resp.text().await.expect("read full stream")
    });
    tokio::time::timeout(Duration::from_secs(3), chunk1_sent.notified())
        .await
        .expect("upstream should send chunk 1");

    // 3. Spawn replacement daemon with `--replace-stale` while the SSE stream is still open.
    let mut new_cmd = isolated_cli_command(temp.path());
    new_cmd
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--replace-stale");
    let new_guard = ChildGuard::new(new_cmd.spawn().expect("spawn --replace-stale"));
    let new_pid = new_guard.id();

    // 4. New daemon must reclaim `:port` and report current version WHILE old SSE stream is open.
    let handoff_deadline = Instant::now() + Duration::from_secs(3);
    let mut upgraded_health = None;
    while Instant::now() < handoff_deadline {
        if let Some(health) = poll_health(client, port).await
            && health.version == env!("CARGO_PKG_VERSION")
        {
            upgraded_health = Some(health);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let upgraded_health = upgraded_health.expect("new daemon must take over port before SSE ends");
    assert_eq!(upgraded_health.role.as_deref(), Some("bootstrap"));

    let mid_pid_info = read_proxy_pid(&pid_path)
        .expect("read new pid")
        .expect("proxy.pid should exist");
    assert_eq!(mid_pid_info.pid, new_pid);
    assert_ne!(new_pid, old_pid);

    // 5. Release chunk 2 so the old daemon finishes draining the active SSE stream cleanly.
    release_chunk2.notify_one();
    let stream_body = tokio::time::timeout(Duration::from_secs(3), stream_task)
        .await
        .expect("active SSE stream should complete without drop")
        .expect("join stream task");
    assert!(stream_body.contains("part1"));
    assert!(stream_body.contains("part2"));

    // 6. Old daemon must exit 0 and MUST NOT delete the new daemon's proxy.pid.
    let old_output = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::task::spawn_blocking(move || old_guard.wait_with_output()),
    )
    .await
    .expect("old daemon should exit after draining SSE")
    .expect("join old wait")
    .expect("old wait_with_output");
    assert_eq!(
        old_output.status.code(),
        Some(0),
        "old daemon must exit 0 after graceful drain; stderr={}",
        String::from_utf8_lossy(&old_output.stderr)
    );

    let final_pid_info = read_proxy_pid(&pid_path)
        .expect("read final pid")
        .expect("old daemon exit must not delete new daemon proxy.pid");
    assert_eq!(final_pid_info.pid, new_pid);

    let final_health = expect_healthy(
        client,
        port,
        "new daemon must stay healthy after old daemon exits",
    )
    .await;
    assert_eq!(final_health.version, env!("CARGO_PKG_VERSION"));

    drop(new_guard);
    upstream_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_replace_stale_against_matching_version_exits_cleanly_without_killing_owner() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let client = loopback_http_client();

    let (mut owner_guard, port, owner_resp) =
        spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(temp.path());
            cmd.args(["serve", "--port", &port.to_string(), "--config"])
                .arg(&cfg_path);
            cmd
        })
        .await;
    let owner_pid = owner_guard.id();
    let owner_health: HealthResponse = owner_resp.json().await.expect("parse owner health");
    assert_eq!(owner_health.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read owner pid")
            .expect("owner pid")
            .pid,
        owner_pid
    );

    // Launch two concurrent `--replace-stale` invocations against the matching-version owner.
    let mut cmd1 = isolated_cli_command(temp.path());
    cmd1.args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--replace-stale");
    let mut cmd2 = isolated_cli_command(temp.path());
    cmd2.args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--replace-stale");

    let child1 =
        spawn_with_captured_files(&mut cmd1, temp.path(), "replace1").expect("spawn replace1");
    let child2 =
        spawn_with_captured_files(&mut cmd2, temp.path(), "replace2").expect("spawn replace2");

    let (out1, out2) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || (child1.wait_with_output(), child2.wait_with_output())),
    )
    .await
    .expect("concurrent --replace-stale processes should exit promptly")
    .expect("join concurrent replace");

    let out1 = out1.expect("out1");
    let out2 = out2.expect("out2");
    assert_eq!(
        out1.status.code(),
        Some(0),
        "replace1 must exit 0; stderr={}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert_eq!(
        out2.status.code(),
        Some(0),
        "replace2 must exit 0; stderr={}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // Owner must remain untouched and healthy.
    assert!(
        owner_guard.try_wait().expect("try_wait owner").is_none(),
        "matching-version owner must not be killed by --replace-stale"
    );
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read owner pid after")
            .expect("owner pid after")
            .pid,
        owner_pid
    );
    let health_after = expect_healthy(client, port, "owner must remain healthy").await;
    assert_eq!(health_after.version, env!("CARGO_PKG_VERSION"));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_adopt_running_spawns_detached_replacement_on_version_skew_with_scrubbed_sidecar_env()
 {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let client = loopback_http_client();

    // RAII guard ensures any detached replacement daemon written to proxy.pid is cleaned up.
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // 1. Spawn stale-version daemon.
    let (old_guard, port, old_resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.1-stale")
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;
    let old_pid = old_guard.id();
    let old_health: HealthResponse = old_resp.json().await.expect("parse old health");
    assert_eq!(old_health.version, "0.0.1-stale");

    // 2. Spawn sidecar with `--adopt-running` and sidecar Web UI env vars.
    let sidecar_web_port = free_loopback_port();
    let mut sidecar_cmd = isolated_cli_command(temp.path());
    sidecar_cmd
        .env("ANTIGRAVITY_SIDECAR_WEB_PORT", sidecar_web_port.to_string())
        .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", "test-sidecar-token")
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--adopt-running");
    let sidecar_guard = ChildGuard::new(sidecar_cmd.spawn().expect("spawn sidecar"));
    let sidecar_pid = sidecar_guard.id();

    // 3. Wait for sidecar to detect version skew and spawn detached replacement bootstrap daemon.
    let upgrade_deadline = Instant::now() + Duration::from_secs(6);
    let mut upgraded_health = None;
    while Instant::now() < upgrade_deadline {
        if let Some(health) = poll_health(client, port).await
            && health.version == env!("CARGO_PKG_VERSION")
        {
            upgraded_health = Some(health);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let upgraded_health =
        upgraded_health.expect("sidecar --adopt-running should trigger version-skew upgrade");
    assert_eq!(upgraded_health.role.as_deref(), Some("bootstrap"));

    let replacement_pid = read_proxy_pid(&pid_path)
        .expect("read replacement pid")
        .expect("replacement pid present")
        .pid;
    assert_ne!(replacement_pid, old_pid);
    assert_ne!(
        replacement_pid, sidecar_pid,
        "replacement must be a detached bootstrap daemon, not the sidecar itself"
    );

    // Confirm sidecar Web UI is serving on sidecar_web_port.
    let sidecar_ui_resp = client
        .get(format!("http://127.0.0.1:{sidecar_web_port}/"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .expect("sidecar UI should respond");
    assert_eq!(sidecar_ui_resp.status(), reqwest::StatusCode::OK);

    // 4. Terminate the sidecar; sidecar web port must close while detached replacement survives.
    sidecar_guard.kill_and_wait().expect("terminate sidecar");

    let web_close_deadline = Instant::now() + Duration::from_secs(3);
    let mut web_port_closed = false;
    while Instant::now() < web_close_deadline {
        if client
            .get(format!("http://127.0.0.1:{sidecar_web_port}/"))
            .timeout(Duration::from_millis(200))
            .send()
            .await
            .is_err()
        {
            web_port_closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        web_port_closed,
        "sidecar web port must close after sidecar termination (detached replacement must scrub ANTIGRAVITY_SIDECAR_WEB_PORT)"
    );

    let surviving_health = expect_healthy(
        client,
        port,
        "detached replacement daemon must survive sidecar termination",
    )
    .await;
    assert_eq!(surviving_health.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read surviving pid")
            .expect("surviving pid")
            .pid,
        replacement_pid
    );

    drop(old_guard);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_plugin_manifest_version_change_triggers_binary_poll_handoff_and_stays_alive() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let plugin_dir = temp.path().join("plugin");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    let manifest_path = plugin_dir.join("plugin.json");
    std::fs::write(
        &manifest_path,
        r#"{"name":"agy-companion","version":"0.0.2-old"}"#,
    )
    .expect("write initial manifest");

    let client = loopback_http_client();
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // 1. Start vOld bootstrap daemon on :port.
    let (old_guard, port, old_resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.2-old")
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;
    let old_pid = old_guard.id();
    let old_health: HealthResponse = old_resp.json().await.expect("parse old health");
    assert_eq!(old_health.version, "0.0.2-old");

    // 2. Start vOld sidecar (--adopt-running) watching plugin_dir.
    let mut sidecar_cmd = isolated_cli_command(temp.path());
    sidecar_cmd
        .env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.2-old")
        .env("AGY_COMPANION_PLUGIN_DIR", &plugin_dir)
        .env("AGY_COMPANION_TEST_PLUGIN_POLL_MS", "100")
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--adopt-running");
    let mut sidecar_guard = ChildGuard::new(sidecar_cmd.spawn().expect("spawn sidecar"));
    let sidecar_pid = sidecar_guard.id();

    // Phase 1 (Converged): plugin.json == running bootstrap (0.0.2-old) -> no spawn.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read pid phase1")
            .expect("pid phase1")
            .pid,
        old_pid
    );

    // Phase 2 (Mismatch without matching binary, e.g. branch switch without rebuild):
    // plugin.json -> 0.0.99-unbuilt; no local binary matches -> must NOT spawn or kill bootstrap.
    std::fs::write(
        &manifest_path,
        r#"{"name":"agy-companion","version":"0.0.99-unbuilt"}"#,
    )
    .expect("write unbuilt manifest");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read pid phase2")
            .expect("pid phase2")
            .pid,
        old_pid,
        "mismatch without matching binary must not replace running bootstrap"
    );
    assert_eq!(
        expect_healthy(client, port, "health phase2").await.version,
        "0.0.2-old"
    );

    // Phase 3 (Plugin version matches compiled binary): advance plugin.json to CARGO_PKG_VERSION.
    std::fs::write(
        &manifest_path,
        format!(
            r#"{{"name":"agy-companion","version":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("write target manifest");

    let upgrade_deadline = Instant::now() + Duration::from_secs(6);
    let mut upgraded_health = None;
    while Instant::now() < upgrade_deadline {
        if let Some(health) = poll_health(client, port).await
            && health.version == env!("CARGO_PKG_VERSION")
        {
            upgraded_health = Some(health);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let upgraded_health = upgraded_health
        .expect("vOld sidecar should poll matching binary and upgrade bootstrap daemon");
    assert_eq!(upgraded_health.role.as_deref(), Some("bootstrap"));

    let new_pid = read_proxy_pid(&pid_path)
        .expect("read new pid")
        .expect("new pid present")
        .pid;
    assert_ne!(new_pid, old_pid);
    assert_ne!(new_pid, sidecar_pid);

    // Phase 4 (Q2=B stay-alive + no downgrade loop): wait past ADOPT_RUNNING_POLL_INTERVAL;
    // vOld sidecar must remain alive and MUST NOT downgrade vNext bootstrap back to 0.0.2-old.
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(
        sidecar_guard
            .try_wait()
            .expect("try_wait sidecar")
            .is_none(),
        "vOld sidecar must stay alive after bootstrap upgrade (Q2=B)"
    );
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read steady pid")
            .expect("steady pid")
            .pid,
        new_pid,
        "vOld sidecar must not respawn or downgrade converged bootstrap"
    );
    assert_eq!(
        expect_healthy(client, port, "steady health").await.version,
        env!("CARGO_PKG_VERSION")
    );

    drop(sidecar_guard);
    drop(old_guard);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_starts_without_bootstrap_spawns_detached_bootstrap_and_survives_sidecar_exit() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let port = free_loopback_port();
    let sidecar_web_port = free_loopback_port();
    let client = loopback_http_client();
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // Start sidecar (--adopt-running) on Day-0 with no existing bootstrap on :port.
    // Sidecar must NEVER bind :port itself; it must spawn a detached bootstrap daemon
    // with scrubbed sidecar Web UI env.
    let mut sidecar_cmd = isolated_cli_command(temp.path());
    sidecar_cmd
        .env("ANTIGRAVITY_SIDECAR_WEB_PORT", sidecar_web_port.to_string())
        .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", "day0-sidecar-token")
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--adopt-running");
    let sidecar_guard = ChildGuard::new(sidecar_cmd.spawn().expect("spawn sidecar"));
    let sidecar_pid = sidecar_guard.id();

    let recovery_deadline = Instant::now() + Duration::from_secs(5);
    let mut recovered_health = None;
    while Instant::now() < recovery_deadline {
        if let Some(health) = poll_health(client, port).await {
            recovered_health = Some(health);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let recovered_health =
        recovered_health.expect("sidecar --adopt-running must recover unreachable port within 5s");
    assert_eq!(recovered_health.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        recovered_health.role.as_deref(),
        Some("bootstrap"),
        "recovered proxy must report role=bootstrap, never role=sidecar"
    );

    let bootstrap_pid = read_proxy_pid(&pid_path)
        .expect("read bootstrap pid")
        .expect("bootstrap pid present")
        .pid;
    assert_ne!(
        bootstrap_pid, sidecar_pid,
        "proxy.pid must belong to detached bootstrap daemon, never the sidecar"
    );

    // Sidecar Web UI should be serving on sidecar_web_port.
    let ui_resp = client
        .get(format!("http://127.0.0.1:{sidecar_web_port}/"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .expect("sidecar Web UI must respond");
    assert_eq!(ui_resp.status(), reqwest::StatusCode::OK);

    // Killing the sidecar must close the Web UI port while leaving the detached bootstrap alive.
    sidecar_guard.kill_and_wait().expect("kill sidecar");

    let web_close_deadline = Instant::now() + Duration::from_secs(3);
    let mut web_port_closed = false;
    while Instant::now() < web_close_deadline {
        if client
            .get(format!("http://127.0.0.1:{sidecar_web_port}/"))
            .timeout(Duration::from_millis(200))
            .send()
            .await
            .is_err()
        {
            web_port_closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        web_port_closed,
        "sidecar Web UI port must close when sidecar exits"
    );

    let surviving_health = expect_healthy(
        client,
        port,
        "detached bootstrap proxy must remain alive after sidecar exits",
    )
    .await;
    assert_eq!(surviving_health.role.as_deref(), Some("bootstrap"));
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read surviving pid")
            .expect("surviving pid present")
            .pid,
        bootstrap_pid
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_fails_closed_on_invalid_or_attacked_plugin_manifest_without_downgrading_bootstrap()
{
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let plugin_dir = temp.path().join("plugin");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    let manifest_path = plugin_dir.join("plugin.json");
    std::fs::write(
        &manifest_path,
        r#"{"name":"agy-companion","version":"0.0.4"}"#,
    )
    .expect("write valid vNext manifest");

    let client = loopback_http_client();
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // 1. Start vNext bootstrap daemon (0.0.4).
    let (mut bootstrap_guard, port, bootstrap_resp) =
        spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(temp.path());
            cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.4")
                .args(["serve", "--port", &port.to_string(), "--config"])
                .arg(&cfg_path);
            cmd
        })
        .await;
    let bootstrap_pid = bootstrap_guard.id();
    let bootstrap_health: HealthResponse =
        bootstrap_resp.json().await.expect("parse bootstrap health");
    assert_eq!(bootstrap_health.version, "0.0.4");

    // 2. Start vOld sidecar (0.0.3 / CARGO_PKG_VERSION) kept alive per Q2=B.
    let mut sidecar_cmd = isolated_cli_command(temp.path());
    sidecar_cmd
        .env("AGY_COMPANION_PLUGIN_DIR", &plugin_dir)
        .env("AGY_COMPANION_TEST_PLUGIN_POLL_MS", "75")
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--adopt-running");
    let mut sidecar_guard = ChildGuard::new(sidecar_cmd.spawn().expect("spawn sidecar"));

    // Allow sidecar to observe the initial valid manifest (`has_seen_valid_manifest = true`).
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read pid baseline")
            .expect("pid baseline")
            .pid,
        bootstrap_pid
    );

    // 3. Apply S6 / schema / transient-absence attacks to plugin.json.
    //    Sidecar MUST fail closed and NEVER spawn a replacement or downgrade vNext bootstrap.
    let target_json = temp.path().join("symlink_target.json");
    std::fs::write(
        &target_json,
        r#"{"name":"agy-companion","version":"0.0.4"}"#,
    )
    .expect("write symlink target");
    let oversized_json = format!(
        r#"{{"name":"agy-companion","version":"0.0.4","pad":"{}"}}"#,
        "x".repeat(65 * 1024)
    );

    let attacks: [(&str, Option<&str>); 5] = [
        ("symlink", None),
        ("oversized", Some(oversized_json.as_str())),
        (
            "wrong_name",
            Some(r#"{"name":"other-plugin","version":"0.0.4"}"#),
        ),
        (
            "path_traversal_ver",
            Some(r#"{"name":"agy-companion","version":"../0.0.4"}"#),
        ),
        ("transient_absent", None),
    ];

    for (label, content) in attacks {
        let _ = std::fs::remove_file(&manifest_path);
        match (label, content) {
            ("symlink", _) => symlink(&target_json, &manifest_path).expect("create symlink"),
            ("transient_absent", _) => {}
            (_, Some(body)) => std::fs::write(&manifest_path, body).expect("write attack manifest"),
            _ => unreachable!(),
        }

        // Wait across multiple plugin poll intervals.
        tokio::time::sleep(Duration::from_millis(260)).await;

        assert!(
            bootstrap_guard
                .try_wait()
                .expect("try_wait bootstrap")
                .is_none(),
            "attack '{label}' must not terminate vNext bootstrap"
        );
        assert_eq!(
            read_proxy_pid(&pid_path)
                .expect("read pid after attack")
                .expect("pid present after attack")
                .pid,
            bootstrap_pid,
            "attack '{label}' must not change bootstrap PID"
        );
        let health =
            expect_healthy(client, port, "bootstrap must remain healthy after attack").await;
        assert_eq!(
            health.version, "0.0.4",
            "attack '{label}' must not downgrade vNext bootstrap"
        );
        assert!(
            sidecar_guard
                .try_wait()
                .expect("try_wait sidecar")
                .is_none(),
            "sidecar must stay alive during attack '{label}'"
        );
    }

    drop(sidecar_guard);
    drop(bootstrap_guard);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_replace_stale_racers_converge_to_one_winner_and_zero_nonzero_exits() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let client = loopback_http_client();
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // 1. Spawn stale-version daemon.
    let (stale_guard, port, stale_resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.1-stale")
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;
    let stale_pid = stale_guard.id();
    let stale_health: HealthResponse = stale_resp.json().await.expect("parse stale health");
    assert_eq!(stale_health.version, "0.0.1-stale");

    // 2. Spawn 6 concurrent `--replace-stale` instances racing to replace the stale daemon.
    const RACER_COUNT: usize = 6;
    let mut racers = Vec::with_capacity(RACER_COUNT);
    for _ in 0..RACER_COUNT {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path)
            .arg("--replace-stale")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        let child = ChildGuard::new(cmd.spawn().expect("spawn racer"));
        racers.push(child);
    }

    // 3. Wait for the port to converge to CARGO_PKG_VERSION.
    let converge_deadline = Instant::now() + Duration::from_secs(6);
    let mut converged = false;
    while Instant::now() < converge_deadline {
        if let Some(health) = poll_health(client, port).await
            && health.version == env!("CARGO_PKG_VERSION")
        {
            converged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        converged,
        "concurrent --replace-stale racers must converge to current version"
    );

    // 4. Wait until all 5 losers exit and exactly 1 winner remains alive.
    let settle_deadline = Instant::now() + Duration::from_secs(5);
    let mut exited_codes: Vec<(u32, Option<i32>, String)> = Vec::new();
    let mut alive_racers = racers;
    while Instant::now() < settle_deadline {
        let mut still_alive = Vec::new();
        for mut racer in alive_racers {
            if let Some(status) = racer.try_wait().expect("try_wait racer") {
                let pid = racer.id();
                let out = racer.wait_with_output().expect("read racer output");
                exited_codes.push((
                    pid,
                    status.code(),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                ));
            } else {
                still_alive.push(racer);
            }
        }
        alive_racers = still_alive;
        if alive_racers.len() == 1 && exited_codes.len() == RACER_COUNT - 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        alive_racers.len(),
        1,
        "expected exactly 1 surviving winner, got {}; exited={exited_codes:?}",
        alive_racers.len()
    );
    assert_eq!(
        exited_codes.len(),
        RACER_COUNT - 1,
        "expected {} losers to exit cleanly; exited={exited_codes:?}",
        RACER_COUNT - 1
    );
    for (pid, code, stderr) in &exited_codes {
        assert_eq!(
            *code,
            Some(0),
            "concurrent --replace-stale loser pid={pid} must exit 0; stderr={stderr}"
        );
    }

    let winner_pid = alive_racers[0].id();
    assert_ne!(winner_pid, stale_pid);
    let pid_info = read_proxy_pid(&pid_path)
        .expect("read winner proxy.pid")
        .expect("winner proxy.pid present");
    assert_eq!(
        pid_info.pid, winner_pid,
        "proxy.pid must match the surviving winner"
    );
    assert_eq!(pid_info.version, env!("CARGO_PKG_VERSION"));

    // Clean up winner and stale daemon.
    for racer in alive_racers {
        let _ = racer.kill_and_wait();
    }
    drop(stale_guard);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_stale_carries_over_catalog_refresh_metadata() {
    let cc_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock cloudcode");
    let cc_port = cc_listener.local_addr().expect("cc addr").port();
    let cc_handle = tokio::spawn(async move {
        if let Ok((mut stream, _)) = cc_listener.accept().await {
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf).await;
            let body = r#"{"models":{}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.flush().await;
        }
    });

    let temp = TempDir::new().expect("tempdir");
    let cfg_path = temp.path().join("config.json");
    let usage_dir = temp.path().join("usage");
    let mut cfg = config_with_port(free_loopback_port());
    cfg.cloudcode.upstream =
        companion_core::CloudCodeUpstream::parse(&format!("http://127.0.0.1:{cc_port}"))
            .expect("parse mock cloudcode upstream");
    cfg.usage_dir = Some(usage_dir);
    cfg.save_secure(&cfg_path).expect("save_secure");
    FileAuthStore::for_config_path(&cfg_path)
        .expect("auth store")
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyLifecycleTestKey1").unwrap(),
        ))
        .expect("save gemini auth");

    let pid_path = temp.path().join("proxy.pid");
    let client = loopback_http_client();
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // 1. Start stale-version daemon and trigger one fetchAvailableModels so its stats record
    //    `last_catalog_refresh_at_ms` and `last_catalog_included_proxy_models`.
    let (old_guard, port, _) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.1-old")
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;

    let catalog_resp = client
        .post(format!(
            "http://127.0.0.1:{port}/v1internal:fetchAvailableModels"
        ))
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("call fetchAvailableModels");
    assert_eq!(catalog_resp.status(), reqwest::StatusCode::OK);

    let old_stats: companion_core::StatsSnapshot = client
        .get(format!("http://127.0.0.1:{port}/api/stats"))
        .send()
        .await
        .expect("fetch old stats")
        .json()
        .await
        .expect("parse old stats");
    let expected_ts = old_stats
        .cloudcode
        .last_catalog_refresh_at_ms
        .expect("old daemon must have recorded last_catalog_refresh_at_ms");
    assert_eq!(
        old_stats.cloudcode.last_catalog_included_proxy_models,
        Some(true)
    );

    // 2. Replace with current-version daemon via `--replace-stale` without any new catalog call.
    let mut new_cmd = isolated_cli_command(temp.path());
    new_cmd
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--replace-stale");
    let new_guard = ChildGuard::new(new_cmd.spawn().expect("spawn replacement"));

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut replaced = false;
    while Instant::now() < deadline {
        if let Some(health) = poll_health(client, port).await
            && health.version == env!("CARGO_PKG_VERSION")
        {
            replaced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(replaced, "replacement daemon must take over port");

    // 3. Verify the newly bound daemon carried over the catalog refresh metadata.
    let new_stats: companion_core::StatsSnapshot = client
        .get(format!("http://127.0.0.1:{port}/api/stats"))
        .send()
        .await
        .expect("fetch new stats")
        .json()
        .await
        .expect("parse new stats");
    assert_eq!(
        new_stats.cloudcode.last_catalog_refresh_at_ms,
        Some(expected_ts),
        "replacement daemon must preserve last_catalog_refresh_at_ms across --replace-stale handoff"
    );
    assert_eq!(
        new_stats.cloudcode.last_catalog_included_proxy_models,
        Some(true),
        "replacement daemon must preserve last_catalog_included_proxy_models across --replace-stale handoff"
    );

    drop(new_guard);
    drop(old_guard);
    cc_handle.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_self_execs_in_place_after_bootstrap_upgrade_preserving_pid_and_web_ui() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let plugin_dir = temp.path().join("plugin");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    let manifest_path = plugin_dir.join("plugin.json");
    std::fs::write(
        &manifest_path,
        r#"{"name":"agy-companion","version":"0.0.2-old"}"#,
    )
    .expect("write initial manifest");

    let client = loopback_http_client();
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // 1. Start vOld bootstrap daemon on :port.
    let (old_guard, port, _) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.2-old")
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;

    // 2. Start vOld sidecar with Sidecar Web UI enabled.
    let ui_port = free_loopback_port();
    let ui_token = "sidecar-self-exec-test-token";
    let mut sidecar_cmd = isolated_cli_command(temp.path());
    sidecar_cmd
        .env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.2-old")
        .env("AGY_COMPANION_PLUGIN_DIR", &plugin_dir)
        .env("AGY_COMPANION_TEST_PLUGIN_POLL_MS", "75")
        .env("ANTIGRAVITY_SIDECAR_WEB_PORT", ui_port.to_string())
        .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", ui_token)
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--adopt-running");
    let stderr_path = temp.path().join("self_exec_sidecar.stderr");
    let stderr_file = std::fs::File::create(&stderr_path).expect("create stderr file");
    sidecar_cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr_file));
    let mut sidecar_guard = ChildGuard::new(sidecar_cmd.spawn().expect("spawn sidecar"));
    let sidecar_pid = sidecar_guard.id();

    // Wait for initial Sidecar Web UI to be ready.
    let ui_ready_deadline = Instant::now() + Duration::from_secs(5);
    let mut ui_ready = false;
    while Instant::now() < ui_ready_deadline {
        if let Ok(resp) = client
            .get(format!("http://127.0.0.1:{ui_port}/"))
            .timeout(Duration::from_millis(250))
            .send()
            .await
            && resp.status() == reqwest::StatusCode::OK
        {
            ui_ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ui_ready, "initial sidecar Web UI must be listening");

    // 3. Advance plugin.json to CARGO_PKG_VERSION -> sidecar upgrades bootstrap and self-execs.
    std::fs::write(
        &manifest_path,
        format!(
            r#"{{"name":"agy-companion","version":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("write upgraded manifest");

    let exec_deadline = Instant::now() + Duration::from_secs(8);
    let mut saw_self_exec = false;
    while Instant::now() < exec_deadline {
        let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
        if stderr.contains("self-execing upgraded sidecar binary") {
            saw_self_exec = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_self_exec,
        "sidecar must self-exec in-place once bootstrap converges; stderr={}",
        std::fs::read_to_string(&stderr_path).unwrap_or_default()
    );

    // 4. Verify the sidecar kept the EXACT same PID and re-bound the Sidecar Web UI with zero version skew.
    assert!(
        sidecar_guard
            .try_wait()
            .expect("try_wait sidecar")
            .is_none(),
        "self-exec must keep the exact same sidecar PID ({sidecar_pid}) alive"
    );

    let rebind_deadline = Instant::now() + Duration::from_secs(5);
    let mut converged_settings: Option<serde_json::Value> = None;
    while Instant::now() < rebind_deadline {
        if let Ok(resp) = client
            .post(format!("http://127.0.0.1:{ui_port}/_api/get_settings"))
            .header("content-type", "application/json")
            .header("x-sidecar-token", ui_token)
            .body("{}")
            .timeout(Duration::from_millis(500))
            .send()
            .await
            && resp.status() == reqwest::StatusCode::OK
            && let Ok(val) = resp.json::<serde_json::Value>().await
            && val.get("version_skew") == Some(&serde_json::Value::Bool(false))
        {
            converged_settings = Some(val);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let settings = converged_settings.expect(
        "re-exec'd sidecar Web UI must re-bind ANTIGRAVITY_SIDECAR_WEB_PORT with version_skew=false",
    );
    assert_eq!(
        settings.pointer("/proxy/version").and_then(|v| v.as_str()),
        Some(env!("CARGO_PKG_VERSION"))
    );
    let converged_health = expect_healthy(
        client,
        port,
        "upgraded bootstrap must be healthy after sidecar self-exec",
    )
    .await;
    assert_eq!(converged_health.role.as_deref(), Some("bootstrap"));
    assert_ne!(
        read_proxy_pid(&pid_path)
            .expect("read converged pid")
            .expect("converged pid present")
            .pid,
        sidecar_pid
    );

    drop(sidecar_guard);
    drop(old_guard);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_self_execs_in_place_on_same_version_binary_rebuild_preserving_pid_and_web_ui() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let plugin_dir = temp.path().join("plugin");
    std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
    let manifest_path = plugin_dir.join("plugin.json");
    std::fs::write(
        &manifest_path,
        format!(
            r#"{{"name":"agy-companion","version":"{}"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("write matching manifest");

    let bin_dir = temp.path().join("bin");
    let sidecar_exe = bin_dir.join("agy-companion");
    copy_cli_binary(&sidecar_exe);

    let client = loopback_http_client();
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());

    // 1. Start healthy bootstrap daemon on an ephemeral port at CARGO_PKG_VERSION.
    let (bootstrap_guard, port, _) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;
    let bootstrap_pid = bootstrap_guard.id();

    // 2. Start Sidecar from the copied binary with Sidecar Web UI enabled.
    let ui_port = free_loopback_port();
    let ui_token = "same-version-self-exec-test-token";
    let mut sidecar_cmd = isolated_cli_command_for_exe(&sidecar_exe, temp.path());
    sidecar_cmd
        .env("AGY_COMPANION_PLUGIN_DIR", &plugin_dir)
        .env("AGY_COMPANION_TEST_PLUGIN_POLL_MS", "75")
        .env("ANTIGRAVITY_SIDECAR_WEB_PORT", ui_port.to_string())
        .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", ui_token)
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--adopt-running");
    let stderr_path = temp.path().join("same_version_self_exec.stderr");
    let stderr_file = std::fs::File::create(&stderr_path).expect("create stderr file");
    sidecar_cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr_file));
    let mut sidecar_guard = ChildGuard::new(sidecar_cmd.spawn().expect("spawn sidecar"));
    let sidecar_pid = sidecar_guard.id();

    // Wait for initial Sidecar Web UI to be ready.
    let ui_ready_deadline = Instant::now() + Duration::from_secs(5);
    let mut ui_ready = false;
    while Instant::now() < ui_ready_deadline {
        if let Ok(resp) = client
            .get(format!("http://127.0.0.1:{ui_port}/"))
            .timeout(Duration::from_millis(250))
            .send()
            .await
            && resp.status() == reqwest::StatusCode::OK
        {
            ui_ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ui_ready, "initial sidecar Web UI must be listening");

    // 3. Atomically replace the copied binary (new inode, identical CARGO_PKG_VERSION).
    let staged_exe = bin_dir.join("agy-companion.rebuilt");
    copy_cli_binary(&staged_exe);
    std::fs::rename(&staged_exe, &sidecar_exe).expect("atomically replace sidecar binary");

    let exec_deadline = Instant::now() + Duration::from_secs(8);
    let mut saw_self_exec = false;
    while Instant::now() < exec_deadline {
        let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
        if stderr.contains("self-execing updated sidecar binary") {
            saw_self_exec = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_self_exec,
        "sidecar must self-exec in-place on same-version binary rebuild; stderr={}",
        std::fs::read_to_string(&stderr_path).unwrap_or_default()
    );

    // 4. Verify the sidecar kept the exact same PID and re-bound the Sidecar Web UI.
    assert!(
        sidecar_guard
            .try_wait()
            .expect("try_wait sidecar")
            .is_none(),
        "self-exec must keep the exact same sidecar PID ({sidecar_pid}) alive"
    );

    let rebind_deadline = Instant::now() + Duration::from_secs(5);
    let mut converged_settings: Option<serde_json::Value> = None;
    while Instant::now() < rebind_deadline {
        if let Ok(resp) = client
            .post(format!("http://127.0.0.1:{ui_port}/_api/get_settings"))
            .header("content-type", "application/json")
            .header("x-sidecar-token", ui_token)
            .body("{}")
            .timeout(Duration::from_millis(500))
            .send()
            .await
            && resp.status() == reqwest::StatusCode::OK
            && let Ok(val) = resp.json::<serde_json::Value>().await
            && val.get("version_skew") == Some(&serde_json::Value::Bool(false))
        {
            converged_settings = Some(val);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let settings = converged_settings.expect(
        "re-exec'd sidecar Web UI must re-bind ANTIGRAVITY_SIDECAR_WEB_PORT with version_skew=false",
    );
    assert_eq!(
        settings.pointer("/proxy/version").and_then(|v| v.as_str()),
        Some(env!("CARGO_PKG_VERSION"))
    );

    // 5. Wait > ADOPT_RUNNING_POLL_INTERVAL (500ms) after re-bound 200 OK to prove zero exec loop.
    tokio::time::sleep(Duration::from_millis(650)).await;
    assert!(
        sidecar_guard
            .try_wait()
            .expect("try_wait sidecar after steady period")
            .is_none(),
        "sidecar PID ({sidecar_pid}) must remain alive after steady period"
    );
    let steady_stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    assert_eq!(
        steady_stderr
            .matches("self-execing updated sidecar binary")
            .count(),
        1,
        "same-version rebuild must trigger exactly one self-exec (no exec loop); stderr={steady_stderr}"
    );

    let steady_health = expect_healthy(
        client,
        port,
        "proxy daemon must remain healthy after sidecar same-version self-exec",
    )
    .await;
    assert_eq!(steady_health.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(steady_health.role.as_deref(), Some("standalone"));
    assert_eq!(
        read_proxy_pid(&pid_path)
            .expect("read steady pid")
            .expect("steady pid present")
            .pid,
        bootstrap_pid
    );

    drop(sidecar_guard);
    drop(bootstrap_guard);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_replace_stale_against_unrelated_listener_fails_closed_without_sigterm() {
    let unrelated_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind unrelated listener");
    let port = unrelated_listener.local_addr().expect("addr").port();
    let listener_handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = unrelated_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                let _ = stream.flush().await;
            });
        }
    });
    tokio::task::yield_now().await;

    // Spawn an unrelated sacrificial child and plant its PID in proxy.pid to prove
    // `--replace-stale` fails closed immediately without reading proxy.pid or sending SIGTERM
    // when `/health` does not identify a companion proxy.
    #[cfg(unix)]
    let unrelated_child_cmd = {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("10");
        cmd
    };
    #[cfg(windows)]
    let unrelated_child_cmd = {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "ping -n 11 127.0.0.1 >nul"]);
        cmd
    };
    let mut unrelated_child = ChildGuard::new({
        let mut cmd = unrelated_child_cmd;
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn unrelated process")
    });

    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let decoy_pid = ProxyPidInfo {
        pid: unrelated_child.id(),
        port,
        version: "0.0.1-stale".to_string(),
        started_at_ms: 1,
        binary_path: "/nonexistent/unrelated".to_string(),
        control_token: None,
    };
    std::fs::write(
        &pid_path,
        serde_json::to_string(&decoy_pid).expect("serialize decoy pid"),
    )
    .expect("write decoy proxy.pid");

    let mut cmd = isolated_cli_command(temp.path());
    cmd.args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--replace-stale");

    let temp_dir = temp.path().to_path_buf();
    let started = Instant::now();
    let output = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(move || {
            run_with_captured_files(&mut cmd, &temp_dir, "unrelated")
        }),
    )
    .await
    .expect("serve --replace-stale against unrelated listener must fail closed promptly")
    .expect("join unrelated run")
    .expect("run_with_captured_files");

    assert!(
        !output.status.success(),
        "serve --replace-stale against unrelated listener must exit non-zero"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "must fail closed immediately without sleeping or polling: {:?}",
        started.elapsed()
    );
    assert!(
        unrelated_child
            .try_wait()
            .expect("try_wait unrelated child")
            .is_none(),
        "unrelated process must NEVER receive SIGTERM when /health is not a companion"
    );

    let client = loopback_http_client();
    let resp = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .expect("unrelated listener must remain alive");
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    listener_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_adopt_running_never_touches_or_prechecks_startup_lock() {
    let (port, health_handle) = spawn_mock_health(
        "ok",
        env!("CARGO_PKG_VERSION"),
        companion_proxy::PROTOCOL_VERSION,
    )
    .await;

    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let lock_path = companion_cli::daemon::port_startup_lock_path(temp.path(), port);

    #[cfg(unix)]
    std::os::unix::fs::symlink(temp.path().join("dangling-lock-target"), &lock_path)
        .expect("plant symlink at proxy.<port>.lock");

    let mut cmd = isolated_cli_command(temp.path());
    cmd.args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--adopt-running")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut sidecar = ChildGuard::new(cmd.spawn().expect("spawn --adopt-running"));

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        sidecar.try_wait().expect("try_wait").is_none(),
        "--adopt-running must not precheck or open proxy.<port>.lock"
    );
    #[cfg(not(unix))]
    assert!(
        !lock_path.exists(),
        "--adopt-running must not create proxy.<port>.lock"
    );

    drop(sidecar);
    health_handle.abort();
}

#[cfg(unix)]
fn isolated_unix_sh_command(
    home: &std::path::Path,
) -> (tokio::process::Command, std::ffi::OsString) {
    let base = crate::common::isolated_tokio_cli_command(home);
    let bin = base.as_std().get_program().to_os_string();
    let mut sh = tokio::process::Command::new("/bin/sh");
    sh.env_clear();
    for (key, val) in base.as_std().get_envs() {
        if let Some(val) = val {
            sh.env(key, val);
        }
    }
    sh.kill_on_drop(true);
    (sh, bin)
}

#[cfg(unix)]
fn is_unix_pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    let pid_str = pid.to_string();
    let alive = std::process::Command::new("kill")
        .args(["-0", &pid_str])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !alive {
        return false;
    }
    if let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "state=", "-p", &pid_str])
        .output()
        && out.status.success()
    {
        let state = String::from_utf8_lossy(&out.stdout);
        let trimmed = state.trim();
        if trimmed.is_empty() || trimmed.starts_with('Z') {
            return false;
        }
    }
    true
}

#[cfg(unix)]
struct UnixPidCleanupGuard(Option<u32>);

#[cfg(unix)]
impl UnixPidCleanupGuard {
    fn new() -> Self {
        Self(None)
    }

    fn track(&mut self, pid: u32) {
        self.0 = Some(pid);
    }
}

#[cfg(unix)]
impl Drop for UnixPidCleanupGuard {
    fn drop(&mut self) {
        let Some(pid) = self.0.take() else {
            return;
        };
        if pid <= 1 || pid == std::process::id() || !is_unix_pid_alive(pid) {
            return;
        }
        let pid_str = pid.to_string();
        let is_companion = std::process::Command::new("ps")
            .args(["-p", &pid_str, "-o", "command="])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .is_some_and(|cmdline| cmdline.contains("agy-companion"));
        if !is_companion {
            return;
        }
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid_str])
            .status();
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if !is_unix_pid_alive(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid_str])
            .status();
    }
}

#[cfg(unix)]
async fn spawn_close_on_demand_health_mock() -> (u16, Arc<Notify>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind close-on-demand mock health");
    let port = listener.local_addr().expect("local_addr").port();
    let stop = Arc::new(Notify::new());
    let stop_bg = Arc::clone(&stop);
    let body = serde_json::to_string(&HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: companion_proxy::PROTOCOL_VERSION,
        role: Some("bootstrap".to_string()),
    })
    .expect("serialize health");
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_bg.notified() => {
                    drop(listener);
                    break;
                }
                accept_res = listener.accept() => {
                    let Ok((mut stream, _)) = accept_res else {
                        break;
                    };
                    let resp_bytes = response.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf).await;
                        let _ = stream.write_all(resp_bytes.as_bytes()).await;
                        let _ = stream.flush().await;
                    });
                }
            }
        }
    });
    tokio::task::yield_now().await;
    (port, stop, handle)
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_adopt_running_exits_cleanly_and_closes_ui_without_spawning_bootstrap_when_parent_exits()
 {
    let (listen_port, stop_health_mock, health_handle) = spawn_close_on_demand_health_mock().await;

    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let pid_path = temp.path().join("proxy.pid");
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());
    let mut sidecar_cleanup = UnixPidCleanupGuard::new();

    let sidecar_web_port = free_loopback_port();
    let sidecar_pid_file = temp.path().join("sidecar.pid");
    let sidecar_stdout = temp.path().join("sidecar.stdout");
    let sidecar_stderr = temp.path().join("sidecar.stderr");

    let (mut sh_cmd, bin_path) = isolated_unix_sh_command(temp.path());
    sh_cmd
        .env("ANTIGRAVITY_SIDECAR_WEB_PORT", sidecar_web_port.to_string())
        .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", "orphan-exit-ui-token")
        .arg("-c")
        .arg(
            r#"
"$1" serve --port "$2" --config "$3" --adopt-running </dev/null >"$4" 2>"$5" &
child_pid=$!
printf "%s\n" "$child_pid" >"${6}.tmp" && mv "${6}.tmp" "$6"
read _ || true
exit 0
"#,
        )
        .arg("_")
        .arg(&bin_path)
        .arg(listen_port.to_string())
        .arg(&cfg_path)
        .arg(&sidecar_stdout)
        .arg(&sidecar_stderr)
        .arg(&sidecar_pid_file)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());

    let mut sh_child = sh_cmd.spawn().expect("spawn sh parent");
    let sh_stdin = sh_child.stdin.take().expect("take sh stdin");

    // Wait for child PID file and Sidecar Web UI 200 OK.
    let client = loopback_http_client();
    let ready_deadline = Instant::now() + Duration::from_secs(3);
    let mut sidecar_pid: Option<u32> = None;
    let mut ui_ready = false;
    while Instant::now() < ready_deadline {
        if sidecar_pid.is_none()
            && let Ok(raw) = std::fs::read_to_string(&sidecar_pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            sidecar_cleanup.track(pid);
            sidecar_pid = Some(pid);
        }
        if let Ok(resp) = client
            .get(format!("http://127.0.0.1:{sidecar_web_port}/"))
            .timeout(Duration::from_millis(250))
            .send()
            .await
            && resp.status() == reqwest::StatusCode::OK
        {
            ui_ready = true;
            if sidecar_pid.is_some() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let sidecar_pid = sidecar_pid.expect("sh parent must record sidecar child PID");
    assert!(
        ui_ready,
        "Sidecar Web UI must respond 200 before parent exits"
    );
    assert!(
        is_unix_pid_alive(sidecar_pid),
        "sidecar child PID {sidecar_pid} must be alive while sh parent is running"
    );
    assert!(
        !pid_path.exists(),
        "proxy.pid must not exist while /health mock is healthy"
    );

    // Cleanly terminate `sh` via stdin EOF (without signaling the child), then stop `/health` mock.
    drop(sh_stdin);
    let sh_status = tokio::time::timeout(Duration::from_secs(2), sh_child.wait())
        .await
        .expect("sh parent must exit on stdin EOF")
        .expect("wait sh parent");
    assert!(
        sh_status.success(),
        "sh parent must exit 0 cleanly: {sh_status}"
    );

    stop_health_mock.notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(2), health_handle).await;

    // Assert within < 3s: UI closes, sidecar PID exits cleanly, and zero bootstrap daemon spawns.
    let exit_deadline = Instant::now() + Duration::from_secs(3);
    let mut ui_closed = false;
    let mut sidecar_exited = false;
    while Instant::now() < exit_deadline {
        if !ui_closed
            && client
                .get(format!("http://127.0.0.1:{sidecar_web_port}/"))
                .timeout(Duration::from_millis(150))
                .send()
                .await
                .is_err()
        {
            ui_closed = true;
        }
        if !sidecar_exited && !is_unix_pid_alive(sidecar_pid) {
            sidecar_exited = true;
        }
        if ui_closed && sidecar_exited {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let stderr_text = std::fs::read_to_string(&sidecar_stderr).unwrap_or_default();
    assert!(
        ui_closed,
        "Sidecar Web UI port {sidecar_web_port} must close after parent exits; stderr={stderr_text}"
    );
    assert!(
        sidecar_exited,
        "orphaned sidecar PID {sidecar_pid} must exit cleanly within 3s; stderr={stderr_text}"
    );
    assert!(
        stderr_text.contains("shutting down adopt sidecar"),
        "expected clean parent-exit shutdown log in stderr; got stderr={stderr_text}"
    );
    assert!(
        !stderr_text.contains("received SIGHUP")
            && !stderr_text.contains("received SIGTERM")
            && !stderr_text.contains("\nerror: ")
            && !stderr_text.starts_with("error: "),
        "sidecar must exit 0 via parent-watch (no signal or error); stderr={stderr_text}"
    );
    assert!(
        !pid_path.exists(),
        "has_parent_exited_fast() must prevent recover_unreachable() from spawning bootstrap (proxy.pid found)"
    );
    let listen_addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, listen_port));
    assert!(
        std::net::TcpStream::connect_timeout(&listen_addr, Duration::from_millis(100)).is_err(),
        "nothing should be listening on listen_port {listen_port} after mock stopped"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sidecar_adopt_running_exits_immediately_when_started_already_orphaned() {
    let temp = TempDir::new().expect("tempdir");

    // Probe whether double-forking on this host yields PPID == 1 (an outer PR_SET_SUBREAPER
    // container may intercept reparenting to a non-1 subreaper PID; ppid <= 1 is also covered
    // deterministically in serve::parent_watch unit tests).
    let probe_out = temp.path().join("double_fork_ppid.txt");
    let mid_probe_script = r#"
mid_pid=$$
grand_script="$1"
shift
/bin/sh -c "$grand_script" _ "$mid_pid" "$@" </dev/null >/dev/null 2>&1 &
"#;
    let grand_probe_script = r#"
mid_pid="$1"
probe_out="$2"
while kill -0 "$mid_pid" 2>/dev/null; do
  :
done
ppid=$(ps -o ppid= -p "$$" | tr -d '[:space:]')
printf "%s\n" "$ppid" >"${probe_out}.tmp" && mv "${probe_out}.tmp" "$probe_out"
"#;
    let outer_probe_script = r#"
mid_script="$1"
grand_script="$2"
probe_out="$3"
/bin/sh -c "$mid_script" _ "$grand_script" "$probe_out" &
wait "$!"
"#;
    let (mut probe_cmd, _) = isolated_unix_sh_command(temp.path());
    probe_cmd
        .arg("-c")
        .arg(outer_probe_script)
        .arg("_")
        .arg(mid_probe_script)
        .arg(grand_probe_script)
        .arg(&probe_out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let probe_output = tokio::time::timeout(Duration::from_secs(3), probe_cmd.output())
        .await
        .expect("double-fork PPID probe timed out")
        .expect("run double-fork PPID probe");
    assert!(
        probe_output.status.success(),
        "double-fork PPID probe failed: {}",
        String::from_utf8_lossy(&probe_output.stderr)
    );

    let probe_deadline = Instant::now() + Duration::from_secs(2);
    let mut probed_ppid: Option<u32> = None;
    while Instant::now() < probe_deadline {
        if let Ok(raw) = std::fs::read_to_string(&probe_out)
            && let Ok(ppid) = raw.trim().parse::<u32>()
        {
            probed_ppid = Some(ppid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let probed_ppid = probed_ppid.expect("double-fork probe must report grandchild PPID");
    if probed_ppid != 1 {
        eprintln!(
            "skipping PPID == 1 already-orphaned integration assertion: double-fork reparented to subreaper PPID {probed_ppid} (unit tests in serve::parent_watch cover ppid <= 1)"
        );
        return;
    }

    // Set up isolated config, sentinel shell RC files, unreachable proxy port, and ephemeral UI port.
    let cfg_path = write_test_config_with_upstream(&temp, None);
    let initial_cfg_bytes = std::fs::read(&cfg_path).expect("read initial config.json");
    let pid_path = temp.path().join("proxy.pid");
    let usage_db_path = temp
        .path()
        .join("usage")
        .join(companion_core::USAGE_DB_FILENAME);
    let _detached_cleanup = DetachedPidFileGuard::new(pid_path.clone());
    let mut child_cleanup = UnixPidCleanupGuard::new();

    let rc_files = [".zshrc", ".bashrc", ".bash_profile", ".profile"];
    let sentinel_rc = "# sentinel rc\n";
    for rc in rc_files {
        std::fs::write(temp.path().join(rc), sentinel_rc).expect("write sentinel rc");
    }

    let unreachable_port = free_loopback_port();
    let sidecar_web_port = free_loopback_port();
    let sidecar_pid_file = temp.path().join("orphaned_sidecar.pid");
    let sidecar_stdout = temp.path().join("orphaned_sidecar.stdout");
    let sidecar_stderr = temp.path().join("orphaned_sidecar.stderr");

    let grand_launch_script = r#"
mid_pid="$1"
pid_out="$2"
stdout_file="$3"
stderr_file="$4"
bin="$5"
shift 5
while kill -0 "$mid_pid" 2>/dev/null; do
  :
done
printf "%s\n" "$$" >"${pid_out}.tmp" && mv "${pid_out}.tmp" "$pid_out"
exec "$bin" "$@" </dev/null >"$stdout_file" 2>"$stderr_file"
"#;
    let outer_launch_script = r#"
mid_script="$1"
grand_script="$2"
shift 2
/bin/sh -c "$mid_script" _ "$grand_script" "$@" &
wait "$!"
"#;

    let (mut launch_cmd, bin_path) = isolated_unix_sh_command(temp.path());
    launch_cmd
        .env("SHELL", "/bin/zsh")
        .env("ANTIGRAVITY_SIDECAR_WEB_PORT", sidecar_web_port.to_string())
        .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", "orphaned-startup-token")
        .arg("-c")
        .arg(outer_launch_script)
        .arg("_")
        .arg(mid_probe_script)
        .arg(grand_launch_script)
        .arg(&sidecar_pid_file)
        .arg(&sidecar_stdout)
        .arg(&sidecar_stderr)
        .arg(&bin_path)
        .args(["serve", "--port", &unreachable_port.to_string(), "--config"])
        .arg(&cfg_path)
        .args(["--adopt-running", "--auto-enable-launcher"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());

    let launch_output = tokio::time::timeout(Duration::from_secs(3), launch_cmd.output())
        .await
        .expect("double-fork launcher timed out")
        .expect("run double-fork launcher");
    assert!(
        launch_output.status.success(),
        "double-fork launcher failed: {}",
        String::from_utf8_lossy(&launch_output.stderr)
    );

    // Wait for orphaned child PID file and prompt exit (< 3s).
    let exit_deadline = Instant::now() + Duration::from_secs(3);
    let mut orphaned_pid: Option<u32> = None;
    let mut exited = false;
    while Instant::now() < exit_deadline {
        if orphaned_pid.is_none()
            && let Ok(raw) = std::fs::read_to_string(&sidecar_pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            child_cleanup.track(pid);
            orphaned_pid = Some(pid);
        }
        if let Some(pid) = orphaned_pid
            && !is_unix_pid_alive(pid)
            && let Ok(stderr) = std::fs::read_to_string(&sidecar_stderr)
            && !stderr.is_empty()
        {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let orphaned_pid = orphaned_pid.expect("orphaned grandchild PID file must be written");
    let stderr_text = std::fs::read_to_string(&sidecar_stderr).unwrap_or_default();
    assert!(
        exited,
        "already-orphaned sidecar PID {orphaned_pid} must exit promptly; stderr={stderr_text}"
    );
    assert!(
        stderr_text.contains("exiting cleanly"),
        "already-orphaned sidecar must log clean startup exit; stderr={stderr_text}"
    );
    assert!(
        !stderr_text.contains("\nerror: ") && !stderr_text.starts_with("error: "),
        "already-orphaned sidecar must exit 0 without error; stderr={stderr_text}"
    );

    let ui_addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, sidecar_web_port));
    assert!(
        std::net::TcpStream::connect_timeout(&ui_addr, Duration::from_millis(100)).is_err(),
        "already-orphaned sidecar must not bind sidecar_web_port {sidecar_web_port}"
    );
    assert_eq!(
        std::fs::read(&cfg_path).expect("read config.json after"),
        initial_cfg_bytes,
        "already-orphaned sidecar must not mutate config.json via --auto-enable-launcher"
    );
    for rc in rc_files {
        assert_eq!(
            std::fs::read_to_string(temp.path().join(rc)).expect("read sentinel rc"),
            sentinel_rc,
            "already-orphaned sidecar must not mutate {rc}"
        );
    }
    assert!(
        !usage_db_path.exists(),
        "already-orphaned sidecar must not open/create SQLite usage.db"
    );
    assert!(
        !pid_path.exists(),
        "already-orphaned sidecar must not spawn a bootstrap daemon (proxy.pid)"
    );
}
