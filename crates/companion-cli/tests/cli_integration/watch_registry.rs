use std::path::{Path, PathBuf};
use std::time::Duration;

use companion_cli::daemon::{PROXY_PID_FILENAME, read_proxy_pid};
use companion_core::HealthResponse;
use companion_providers::probe_client::{
    PROXY_CONTROL_TOKEN_HEADER, WatchClientKind, WatchPidResponse, WatchPidsResponse,
};
use reqwest::StatusCode;
use tempfile::TempDir;

use crate::common::{
    ChildGuard, config_with_port, free_loopback_port, isolated_cli_command, loopback_http_client,
    spawn_serve_and_wait_healthy,
};

fn write_isolated_config(temp: &TempDir) -> PathBuf {
    let cfg_path = temp.path().join("config.json");
    let mut cfg = config_with_port(free_loopback_port());
    cfg.usage_dir = Some(temp.path().join("usage"));
    cfg.save_secure(&cfg_path).expect("save isolated config");
    cfg_path
}

async fn spawn_sacrificial_process(client: &reqwest::Client) -> (TempDir, ChildGuard, u32) {
    let temp = TempDir::new().expect("sacrificial tempdir");
    let cfg_path = write_isolated_config(&temp);
    let (guard, _port, _) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;
    let pid = guard.id();
    (temp, guard, pid)
}

fn read_control_token(pid_path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(pid_path)
            .expect("stat proxy.pid")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "proxy.pid must have 0600 permissions");
    }

    let info = read_proxy_pid(pid_path)
        .expect("read proxy.pid")
        .expect("proxy.pid must exist");
    let tok = info
        .control_token
        .expect("proxy.pid must include control_token");
    assert_eq!(format!("{tok:?}"), "[REDACTED]");
    assert!(!tok.is_empty());
    tok.expose().to_string()
}

#[cfg(unix)]
async fn poll_health(client: &reqwest::Client, port: u16) -> Option<HealthResponse> {
    let resp = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .timeout(Duration::from_millis(1000))
        .send()
        .await
        .ok()?;
    if resp.status() != StatusCode::OK {
        return None;
    }
    resp.json::<HealthResponse>().await.ok()
}

async fn register_watch_pid(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    pid: u32,
    kind: WatchClientKind,
) -> WatchPidResponse {
    let resp = client
        .post(format!("http://127.0.0.1:{port}/_internal/watch-pid"))
        .header(PROXY_CONTROL_TOKEN_HEADER, token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&serde_json::json!({
            "pid": pid,
            "kind": kind,
        }))
        .send()
        .await
        .expect("POST /_internal/watch-pid");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<WatchPidResponse>()
        .await
        .expect("parse WatchPidResponse")
}

async fn list_watch_pids(client: &reqwest::Client, port: u16, token: &str) -> WatchPidsResponse {
    let resp = client
        .get(format!("http://127.0.0.1:{port}/_internal/watch-pids"))
        .header(PROXY_CONTROL_TOKEN_HEADER, token)
        .send()
        .await
        .expect("GET /_internal/watch-pids");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<WatchPidsResponse>()
        .await
        .expect("parse WatchPidsResponse")
}

async fn assert_proxy_alive_and_healthy(
    guard: &mut ChildGuard,
    client: &reqwest::Client,
    port: u16,
    context: &str,
) {
    assert!(
        guard.try_wait().expect("try_wait proxy").is_none(),
        "{context}: proxy exited unexpectedly"
    );
    let resp = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .unwrap_or_else(|err| panic!("{context}: /health failed: {err}"));
    assert_eq!(resp.status(), StatusCode::OK, "{context}: /health status");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bootstrap_multi_pid_watch_registry_lifetime_and_clean_exit() {
    let client = loopback_http_client();
    let (_p1_temp, p1_guard, p1_pid) = spawn_sacrificial_process(client).await;
    let (_p2_temp, p2_guard, p2_pid) = spawn_sacrificial_process(client).await;

    let temp = TempDir::new().expect("target tempdir");
    let cfg_path = write_isolated_config(&temp);
    let pid_path = temp.path().join(PROXY_PID_FILENAME);

    let (mut proxy_guard, port, initial_resp) =
        spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(temp.path());
            cmd.args(["serve", "--port", &port.to_string(), "--config"])
                .arg(&cfg_path)
                .args([
                    "--watch-pid",
                    &p1_pid.to_string(),
                    "--idle-shutdown-secs",
                    "1800",
                ]);
            cmd
        })
        .await;
    let initial_health: HealthResponse = initial_resp.json().await.expect("parse initial health");
    assert_eq!(initial_health.role.as_deref(), Some("bootstrap"));

    let token = read_control_token(&pid_path);
    let reg_resp = register_watch_pid(client, port, &token, p2_pid, WatchClientKind::Cli).await;
    assert!(reg_resp.ok);
    assert_eq!(reg_resp.pid, p2_pid);
    assert_eq!(reg_resp.watched_count, 2);

    let listed = list_watch_pids(client, port, &token).await;
    assert!(listed.ok);
    assert!(listed.ever_watched);
    let listed_pids: Vec<u32> = listed.entries.iter().map(|e| e.pid).collect();
    assert!(listed_pids.contains(&p1_pid));
    assert!(listed_pids.contains(&p2_pid));

    // Kill P1: proxy must stay alive (> 1s, across multiple 500ms poll ticks) because P2 is live.
    p1_guard.kill_and_wait().expect("kill P1");
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_proxy_alive_and_healthy(
        &mut proxy_guard,
        client,
        port,
        "bootstrap proxy must stay alive while P2 remains live",
    )
    .await;

    // Kill P2: all watched PIDs are gone, so bootstrap proxy must exit cleanly (far below 1800s).
    p2_guard.kill_and_wait().expect("kill P2");
    let output = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::task::spawn_blocking(move || proxy_guard.wait_with_output()),
    )
    .await
    .expect("bootstrap proxy did not exit promptly after last watched PID died")
    .expect("join wait")
    .expect("wait_with_output");
    assert_eq!(
        output.status.code(),
        Some(0),
        "bootstrap proxy must exit 0; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !pid_path.exists(),
        "proxy.pid must be removed on clean watch shutdown"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_mode_stays_alive_after_watched_pid_exits() {
    let client = loopback_http_client();
    let (_p1_temp, p1_guard, p1_pid) = spawn_sacrificial_process(client).await;

    let temp = TempDir::new().expect("target tempdir");
    let cfg_path = write_isolated_config(&temp);
    let pid_path = temp.path().join(PROXY_PID_FILENAME);

    let (mut proxy_guard, port, initial_resp) =
        spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
            let mut cmd = isolated_cli_command(temp.path());
            cmd.args(["serve", "--port", &port.to_string(), "--config"])
                .arg(&cfg_path);
            cmd
        })
        .await;
    let initial_health: HealthResponse = initial_resp.json().await.expect("parse initial health");
    assert_eq!(initial_health.role.as_deref(), Some("standalone"));

    let token = read_control_token(&pid_path);
    let reg_resp = register_watch_pid(client, port, &token, p1_pid, WatchClientKind::Cli).await;
    assert_eq!(reg_resp.watched_count, 1);

    p1_guard.kill_and_wait().expect("kill P1");
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_proxy_alive_and_healthy(
        &mut proxy_guard,
        client,
        port,
        "standalone proxy must stay alive after watched PID exits",
    )
    .await;

    let listed = list_watch_pids(client, port, &token).await;
    assert!(listed.ever_watched);
    assert!(
        listed.entries.is_empty(),
        "dead watched PID should be pruned while standalone proxy stays running"
    );

    proxy_guard.kill_and_wait().expect("cleanup standalone");
}

// Graceful `--replace-stale` retirement uses Unix SIGTERM (`signal_verified_companion_graceful_stop`),
// matching the Unix-only handoff tests in `proxy_lifecycle.rs`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_stale_transfers_watch_registry_and_retires_old_proxy() {
    use std::time::Instant;

    let client = loopback_http_client();
    let (_p1_temp, p1_guard, p1_pid) = spawn_sacrificial_process(client).await;
    let (_p2_temp, p2_guard, p2_pid) = spawn_sacrificial_process(client).await;

    let temp = TempDir::new().expect("target tempdir");
    let cfg_path = write_isolated_config(&temp);
    let pid_path = temp.path().join(PROXY_PID_FILENAME);

    let (old_guard, port, old_resp) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("AGY_COMPANION_TEST_HEALTH_VERSION", "0.0.1-stale")
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path)
            .args([
                "--watch-pid",
                &p1_pid.to_string(),
                "--idle-shutdown-secs",
                "1800",
            ]);
        cmd
    })
    .await;
    let old_pid = old_guard.id();
    let old_health: HealthResponse = old_resp.json().await.expect("parse old health");
    assert_eq!(old_health.version, "0.0.1-stale");
    assert_eq!(old_health.role.as_deref(), Some("bootstrap"));

    let old_token = read_control_token(&pid_path);
    let reg_resp =
        register_watch_pid(client, port, &old_token, p2_pid, WatchClientKind::CliHub).await;
    assert_eq!(reg_resp.watched_count, 2);

    // Spawn replacement proxy with bumped health version and `--replace-stale`.
    let bumped_version = "9.9.9-replacement";
    let mut new_cmd = isolated_cli_command(temp.path());
    new_cmd
        .env("AGY_COMPANION_TEST_HEALTH_VERSION", bumped_version)
        .args(["serve", "--port", &port.to_string(), "--config"])
        .arg(&cfg_path)
        .arg("--replace-stale")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut new_guard = ChildGuard::new(new_cmd.spawn().expect("spawn --replace-stale"));
    let new_pid = new_guard.id();
    assert_ne!(new_pid, old_pid);

    let handoff_deadline = Instant::now() + Duration::from_secs(5);
    let mut upgraded_health = None;
    while Instant::now() < handoff_deadline {
        if let Some(health) = poll_health(client, port).await
            && health.version == bumped_version
        {
            upgraded_health = Some(health);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let upgraded_health = upgraded_health.expect("replacement proxy must bind port");
    assert_eq!(upgraded_health.role.as_deref(), Some("bootstrap"));

    // Old proxy must exit cleanly.
    let old_output = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::task::spawn_blocking(move || old_guard.wait_with_output()),
    )
    .await
    .expect("old proxy must exit after --replace-stale handoff")
    .expect("join old wait")
    .expect("old wait_with_output");
    assert_eq!(
        old_output.status.code(),
        Some(0),
        "old proxy must exit 0; stderr={}",
        String::from_utf8_lossy(&old_output.stderr)
    );

    // Verify new proxy wrote its own proxy.pid + control_token and inherited [P1, P2].
    let new_pid_info = read_proxy_pid(&pid_path)
        .expect("read new proxy.pid")
        .expect("new proxy.pid must exist");
    assert_eq!(new_pid_info.pid, new_pid);
    let new_token = read_control_token(&pid_path);
    assert_ne!(new_token, old_token);

    let listed = list_watch_pids(client, port, &new_token).await;
    assert!(listed.ever_watched);
    let listed_pids: Vec<u32> = listed.entries.iter().map(|e| e.pid).collect();
    assert!(listed_pids.contains(&p1_pid));
    assert!(listed_pids.contains(&p2_pid));

    // Killing P1 keeps replacement proxy alive; killing P2 triggers clean shutdown.
    p1_guard.kill_and_wait().expect("kill P1");
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_proxy_alive_and_healthy(
        &mut new_guard,
        client,
        port,
        "replacement proxy must stay alive while transferred P2 remains live",
    )
    .await;

    p2_guard.kill_and_wait().expect("kill P2");
    let new_output = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::task::spawn_blocking(move || new_guard.wait_with_output()),
    )
    .await
    .expect("replacement proxy must exit promptly after transferred P2 dies")
    .expect("join new wait")
    .expect("new wait_with_output");
    assert_eq!(
        new_output.status.code(),
        Some(0),
        "replacement proxy must exit 0; stderr={}",
        String::from_utf8_lossy(&new_output.stderr)
    );
    assert!(!pid_path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_plane_security_boundaries() {
    let client = loopback_http_client();
    let (_dead_temp, dead_guard, dead_pid) = spawn_sacrificial_process(client).await;
    dead_guard.kill_and_wait().expect("kill sacrificial pid");

    let temp = TempDir::new().expect("target tempdir");
    let cfg_path = write_isolated_config(&temp);
    let pid_path = temp.path().join(PROXY_PID_FILENAME);

    let (proxy_guard, port, _) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;

    let token = read_control_token(&pid_path);

    // 401 on missing or wrong X-Proxy-Control-Token across all /_internal/* endpoints.
    let auth_cases = [
        ("POST", "/_internal/watch-pid", None),
        ("POST", "/_internal/watch-pid", Some("wrong-token")),
        ("GET", "/_internal/watch-pids", None),
        ("GET", "/_internal/watch-pids", Some("wrong-token")),
        ("POST", "/_internal/prepare-handoff", None),
        ("POST", "/_internal/prepare-handoff", Some("wrong-token")),
    ];
    for (method, path, maybe_tok) in auth_cases {
        let mut req = client.request(
            method.parse().expect("valid method"),
            format!("http://127.0.0.1:{port}{path}"),
        );
        if let Some(tok) = maybe_tok {
            req = req.header(PROXY_CONTROL_TOKEN_HEADER, tok);
        }
        let resp = req.send().await.expect("send auth boundary request");
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 for {method} {path} token={maybe_tok:?}"
        );
        assert_eq!(
            resp.headers()
                .get(reqwest::header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            resp.headers()
                .get(reqwest::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }

    // 415 on non-JSON POST.
    for path in ["/_internal/watch-pid", "/_internal/prepare-handoff"] {
        let resp = client
            .post(format!("http://127.0.0.1:{port}{path}"))
            .header(PROXY_CONTROL_TOKEN_HEADER, &token)
            .header(reqwest::header::CONTENT_TYPE, "text/plain")
            .body("{}")
            .send()
            .await
            .expect("send non-JSON POST");
        assert_eq!(
            resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected 415 for non-JSON POST {path}"
        );
    }

    // 405 on wrong HTTP method.
    let method_cases = [
        ("GET", "/_internal/watch-pid"),
        ("POST", "/_internal/watch-pids"),
        ("GET", "/_internal/prepare-handoff"),
        ("PUT", "/_internal/watch-pids"),
    ];
    for (method, path) in method_cases {
        let resp = client
            .request(
                method.parse().expect("valid method"),
                format!("http://127.0.0.1:{port}{path}"),
            )
            .header(PROXY_CONTROL_TOKEN_HEADER, &token)
            .send()
            .await
            .expect("send wrong-method request");
        assert_eq!(
            resp.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "expected 405 for {method} {path}"
        );
    }

    // 410 Gone on dead PID.
    let gone_resp = client
        .post(format!("http://127.0.0.1:{port}/_internal/watch-pid"))
        .header(PROXY_CONTROL_TOKEN_HEADER, &token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&serde_json::json!({
            "pid": dead_pid,
            "kind": "cli",
        }))
        .send()
        .await
        .expect("send dead PID request");
    assert_eq!(gone_resp.status(), StatusCode::GONE);

    proxy_guard.kill_and_wait().expect("cleanup proxy");
}
