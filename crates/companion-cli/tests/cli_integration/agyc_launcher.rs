use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::{Duration, Instant};

use tempfile::TempDir;

#[cfg(unix)]
use companion_cli::daemon::{PROXY_PID_FILENAME, read_proxy_pid};
#[cfg(unix)]
use companion_cli::launch::{DAY_ZERO_NO_PROVIDERS_HINT, PROXY_PLACEHOLDER_API_KEY};
#[cfg(unix)]
use companion_core::{ApiKey, AuthStore, FileAuthStore, GeminiCredentials};
#[cfg(unix)]
use companion_providers::probe_client::{
    PROXY_CONTROL_TOKEN_HEADER, WatchClientKind, WatchPidsResponse,
};
#[cfg(unix)]
use reqwest::StatusCode;

#[cfg(unix)]
use crate::common::{
    ChildGuard, DetachedPidFileGuard, copy_cli_binary, isolated_cli_command_for_exe,
    loopback_http_client,
};
use crate::common::{config_with_port, free_loopback_port, isolated_cli_command};

fn write_isolated_config(temp: &TempDir, port: u16) -> PathBuf {
    let cfg_path = temp.path().join("config.json");
    let mut cfg = config_with_port(port);
    cfg.usage_dir = Some(temp.path().join("usage"));
    cfg.save_secure(&cfg_path).expect("save isolated config");
    cfg_path
}

#[cfg(unix)]
fn write_mock_agy_script(dir: &Path, name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script_path = dir.join(name);
    let body = r#"#!/bin/sh
set -eu
if [ -n "${MOCK_AGY_ENV_OUT:-}" ]; then
  printf '%s\n' \
    "PID=$$" \
    "CLOUD_CODE_URL=${CLOUD_CODE_URL:-}" \
    "GOOGLE_GEMINI_BASE_URL=${GOOGLE_GEMINI_BASE_URL:-}" \
    "GEMINI_API_KEY=${GEMINI_API_KEY:-}" \
    "AGY_COMPANION_PARENT_HYBRID_ACTIVE=${AGY_COMPANION_PARENT_HYBRID_ACTIVE:-}" \
    "JETSKI_MCP_ENV_RESTORE_PREFIX=${JETSKI_MCP_ENV_RESTORE_PREFIX:-}" \
    "JETSKI_MCP_ENV_RESTORE_VARS=${JETSKI_MCP_ENV_RESTORE_VARS:-}" \
    "ARGS=$*" > "${MOCK_AGY_ENV_OUT}"
fi
if [ -n "${MOCK_AGY_READY_FILE:-}" ]; then
  printf '%s\n' "$$" > "${MOCK_AGY_READY_FILE}"
fi
if [ -n "${MOCK_AGY_STOP_FILE:-}" ]; then
  while [ ! -e "${MOCK_AGY_STOP_FILE}" ]; do
    sleep 0.02
  done
fi
printf 'MOCK_STDOUT:%s\n' "$*"
"#;
    fs::write(&script_path, body).expect("write mock agy script");
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))
        .expect("chmod +x mock agy script");
    script_path
}

#[cfg(unix)]
fn parse_env_dump(path: &Path) -> std::collections::HashMap<String, String> {
    let raw = fs::read_to_string(path).expect("read mock agy env dump");
    let mut map = std::collections::HashMap::new();
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    map
}

#[cfg(unix)]
async fn wait_for_file(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.is_file() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for file {}", path.display());
}

#[cfg(unix)]
async fn wait_for_pid_file_removed(pid_path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !pid_path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "timed out waiting for {} removal after watched agy exit",
        pid_path.display()
    );
}

#[cfg(unix)]
async fn list_watch_pids(
    client: &reqwest::Client,
    port: u16,
    pid_path: &Path,
) -> WatchPidsResponse {
    let info = read_proxy_pid(pid_path)
        .expect("read proxy.pid")
        .expect("proxy.pid must exist");
    let tok = info
        .control_token
        .expect("proxy.pid must include control_token");
    let resp = client
        .get(format!("http://127.0.0.1:{port}/_internal/watch-pids"))
        .header(PROXY_CONTROL_TOKEN_HEADER, tok.expose())
        .send()
        .await
        .expect("GET /_internal/watch-pids");
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<WatchPidsResponse>()
        .await
        .expect("parse WatchPidsResponse")
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launch_cli_injects_hybrid_env_day0_hint_and_watches_cli_and_hub_lifecycles() {
    let temp = TempDir::new().expect("tempdir");
    let port = free_loopback_port();
    let cfg_path = write_isolated_config(&temp, port);
    let pid_path = temp.path().join(PROXY_PID_FILENAME);
    let _pid_guard = DetachedPidFileGuard::new(pid_path.clone());
    let mock_agy = write_mock_agy_script(temp.path(), "mock-agy");
    let client = loopback_http_client();

    // 1. Day-0 (0 providers configured): `launch --cli` emits stderr hint, keeps stdout pure,
    //    sets conditional placeholder GEMINI_API_KEY + Hybrid Mode env, and watches WatchClientKind::Cli.
    let dump_day0 = temp.path().join("day0.env");
    let ready_day0 = temp.path().join("day0.ready");
    let stop_day0 = temp.path().join("day0.stop");

    let mut cmd_day0 = isolated_cli_command(temp.path());
    cmd_day0
        .env("MOCK_AGY_ENV_OUT", &dump_day0)
        .env("MOCK_AGY_READY_FILE", &ready_day0)
        .env("MOCK_AGY_STOP_FILE", &stop_day0)
        .args([
            "launch",
            "--port",
            &port.to_string(),
            "--config",
            &cfg_path.to_string_lossy(),
            "--cli",
            "--app",
            &mock_agy.to_string_lossy(),
            "--",
            "-p",
            "hello",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let child_day0 = ChildGuard::new(cmd_day0.spawn().expect("spawn launch --cli day0"));
    let child_day0_pid = child_day0.id();

    wait_for_file(&ready_day0, Duration::from_secs(6)).await;
    let env_day0 = parse_env_dump(&dump_day0);
    let expected_url = format!("http://127.0.0.1:{port}");
    assert_eq!(
        env_day0.get("PID").map(String::as_str),
        Some(child_day0_pid.to_string().as_str())
    );
    assert_eq!(
        env_day0.get("CLOUD_CODE_URL").map(String::as_str),
        Some(expected_url.as_str())
    );
    assert_eq!(
        env_day0.get("GOOGLE_GEMINI_BASE_URL").map(String::as_str),
        Some(expected_url.as_str())
    );
    assert_eq!(
        env_day0.get("GEMINI_API_KEY").map(String::as_str),
        Some(PROXY_PLACEHOLDER_API_KEY)
    );
    assert_eq!(
        env_day0
            .get("AGY_COMPANION_PARENT_HYBRID_ACTIVE")
            .map(String::as_str),
        Some("1")
    );
    assert!(
        !env_day0
            .get("JETSKI_MCP_ENV_RESTORE_PREFIX")
            .map(String::as_str)
            .unwrap_or_default()
            .is_empty()
    );
    let restore_vars = env_day0
        .get("JETSKI_MCP_ENV_RESTORE_VARS")
        .map(String::as_str)
        .unwrap_or_default();
    assert!(restore_vars.contains("CLOUD_CODE_URL"));
    assert!(restore_vars.contains("GOOGLE_GEMINI_BASE_URL"));
    assert!(restore_vars.contains("GEMINI_API_KEY"));
    assert_eq!(env_day0.get("ARGS").map(String::as_str), Some("-p hello"));

    let listed_day0 = list_watch_pids(client, port, &pid_path).await;
    assert!(
        listed_day0
            .entries
            .iter()
            .any(|e| e.pid == child_day0_pid && e.kind == WatchClientKind::Cli),
        "expected WatchClientKind::Cli for pid {child_day0_pid}: {:?}",
        listed_day0.entries
    );

    // Confirm proxy stays alive past WATCH_PID_POLL_INTERVAL (500ms) while mock agy runs.
    tokio::time::sleep(Duration::from_millis(650)).await;
    let health_mid = client
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .expect("proxy /health while mock agy alive");
    assert_eq!(health_mid.status(), StatusCode::OK);

    // Stop mock agy -> stdout stays pure, stderr shows Day-0 hint, and proxy shuts down cleanly.
    fs::write(&stop_day0, "stop\n").expect("write stop_day0");
    let out_day0 = tokio::task::spawn_blocking(move || child_day0.wait_with_output())
        .await
        .expect("join day0")
        .expect("wait day0");
    assert_eq!(out_day0.status.code(), Some(0));
    let stdout_day0 = String::from_utf8_lossy(&out_day0.stdout);
    let stderr_day0 = String::from_utf8_lossy(&out_day0.stderr);
    assert_eq!(stdout_day0.trim(), "MOCK_STDOUT:-p hello");
    assert!(!stdout_day0.contains(DAY_ZERO_NO_PROVIDERS_HINT));
    assert!(
        stderr_day0.contains(DAY_ZERO_NO_PROVIDERS_HINT),
        "expected Day-0 hint on stderr; got: {stderr_day0}"
    );
    wait_for_pid_file_removed(&pid_path, Duration::from_secs(4)).await;

    // 2. Configured provider + real GEMINI_API_KEY + `--hub`:
    //    Day-0 hint disappears, real GEMINI_API_KEY is preserved, WatchClientKind::CliHub is registered.
    FileAuthStore::for_config_path(&cfg_path)
        .expect("auth store")
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyAgycCliTestKey1").unwrap(),
        ))
        .expect("save gemini auth");

    let dump_hub = temp.path().join("hub.env");
    let ready_hub = temp.path().join("hub.ready");
    let stop_hub = temp.path().join("hub.stop");

    let mut cmd_hub = isolated_cli_command(temp.path());
    cmd_hub
        .env("GEMINI_API_KEY", "real-user-gemini-key-99")
        .env("MOCK_AGY_ENV_OUT", &dump_hub)
        .env("MOCK_AGY_READY_FILE", &ready_hub)
        .env("MOCK_AGY_STOP_FILE", &stop_hub)
        .args([
            "launch",
            "--port",
            &port.to_string(),
            "--config",
            &cfg_path.to_string_lossy(),
            "--cli",
            "--app",
            &mock_agy.to_string_lossy(),
            "--",
            "--hub",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let child_hub = ChildGuard::new(cmd_hub.spawn().expect("spawn launch --cli --hub"));
    let child_hub_pid = child_hub.id();
    wait_for_file(&ready_hub, Duration::from_secs(6)).await;

    let env_hub = parse_env_dump(&dump_hub);
    assert_eq!(
        env_hub.get("GEMINI_API_KEY").map(String::as_str),
        Some("real-user-gemini-key-99")
    );
    let listed_hub = list_watch_pids(client, port, &pid_path).await;
    assert!(
        listed_hub
            .entries
            .iter()
            .any(|e| e.pid == child_hub_pid && e.kind == WatchClientKind::CliHub),
        "expected WatchClientKind::CliHub for pid {child_hub_pid}: {:?}",
        listed_hub.entries
    );

    fs::write(&stop_hub, "stop\n").expect("write stop_hub");
    let out_hub = tokio::task::spawn_blocking(move || child_hub.wait_with_output())
        .await
        .expect("join hub")
        .expect("wait hub");
    assert_eq!(out_hub.status.code(), Some(0));
    let stderr_hub = String::from_utf8_lossy(&out_hub.stderr);
    assert!(
        !stderr_hub.contains(DAY_ZERO_NO_PROVIDERS_HINT),
        "Day-0 hint must not appear when a provider is configured; got: {stderr_hub}"
    );
    wait_for_pid_file_removed(&pid_path, Duration::from_secs(4)).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn argv0_agyc_symlink_skip_fast_path_and_hub_watch_without_rc_mutations() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().expect("tempdir");
    let home = temp.path().join("home");
    fs::create_dir_all(&home).expect("mkdir home");
    let bashrc = home.join(".bashrc");
    let zshrc = home.join(".zshrc");
    fs::write(&bashrc, "# sentinel bashrc\n").expect("write .bashrc");
    fs::write(&zshrc, "# sentinel zshrc\n").expect("write .zshrc");

    let port = free_loopback_port();
    let cfg_path = write_isolated_config(&temp, port);
    let pid_path = temp.path().join(PROXY_PID_FILENAME);
    let _pid_guard = DetachedPidFileGuard::new(pid_path.clone());

    let bin_dir = temp.path().join("bin");
    let stable_bin = bin_dir.join("agy-companion");
    copy_cli_binary(&stable_bin);
    let agyc_link = bin_dir.join("agyc");
    symlink(&stable_bin, &agyc_link).expect("symlink agyc -> agy-companion");

    let mock_dir = temp.path().join("mock_bin");
    fs::create_dir_all(&mock_dir).expect("mkdir mock_bin");
    write_mock_agy_script(&mock_dir, "agy");

    // Put bin_dir BEFORE mock_dir on PATH to prove `resolve_agy_cli_binary` skips `agyc`/`agy-companion`
    // and resolves `mock_dir/agy` without self-recursion (keep /bin:/usr/bin for `ps` and `sleep`).
    let path_env = format!("{}:{}:/bin:/usr/bin", bin_dir.display(), mock_dir.display());
    let client = loopback_http_client();

    // 1. `agyc --version` (`Skip` fast-path): passes `--version` to mock `agy` WITHOUT starting proxy.
    let dump_ver = temp.path().join("ver.env");
    let mut cmd_ver = isolated_cli_command_for_exe(&agyc_link, &home);
    cmd_ver
        .env("PATH", &path_env)
        .env("AGY_COMPANION_CONFIG", &cfg_path)
        .env("MOCK_AGY_ENV_OUT", &dump_ver)
        .arg("--version");
    let out_ver = tokio::task::spawn_blocking(move || cmd_ver.output())
        .await
        .expect("join agyc --version")
        .expect("run agyc --version");
    assert_eq!(out_ver.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out_ver.stdout).trim(),
        "MOCK_STDOUT:--version"
    );
    assert!(
        !pid_path.exists(),
        "Skip fast-path (`agyc --version`) must not start proxy"
    );
    assert!(
        client
            .get(format!("http://127.0.0.1:{port}/health"))
            .timeout(Duration::from_millis(200))
            .send()
            .await
            .is_err(),
        "Skip fast-path must not bind proxy port"
    );

    // 2. `agyc --hub` (`Watch(CliHub)`): starts/watches proxy and exits cleanly after mock `agy` exits.
    let dump_hub = temp.path().join("argv0_hub.env");
    let ready_hub = temp.path().join("argv0_hub.ready");
    let stop_hub = temp.path().join("argv0_hub.stop");

    let mut cmd_hub = isolated_cli_command_for_exe(&agyc_link, &home);
    cmd_hub
        .env("PATH", &path_env)
        .env("AGY_COMPANION_CONFIG", &cfg_path)
        .env("MOCK_AGY_ENV_OUT", &dump_hub)
        .env("MOCK_AGY_READY_FILE", &ready_hub)
        .env("MOCK_AGY_STOP_FILE", &stop_hub)
        .arg("--hub")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let child_hub = ChildGuard::new(cmd_hub.spawn().expect("spawn agyc --hub"));
    let child_hub_pid = child_hub.id();
    wait_for_file(&ready_hub, Duration::from_secs(6)).await;

    let env_hub = parse_env_dump(&dump_hub);
    assert_eq!(
        env_hub.get("CLOUD_CODE_URL").map(String::as_str),
        Some(format!("http://127.0.0.1:{port}").as_str())
    );
    let listed = list_watch_pids(client, port, &pid_path).await;
    assert!(
        listed
            .entries
            .iter()
            .any(|e| e.pid == child_hub_pid && e.kind == WatchClientKind::CliHub),
        "expected WatchClientKind::CliHub for argv[0] agyc pid {child_hub_pid}: {:?}",
        listed.entries
    );

    fs::write(&stop_hub, "stop\n").expect("stop argv0 hub");
    let out_hub = tokio::task::spawn_blocking(move || child_hub.wait_with_output())
        .await
        .expect("join argv0 hub")
        .expect("wait argv0 hub");
    assert_eq!(out_hub.status.code(), Some(0));
    wait_for_pid_file_removed(&pid_path, Duration::from_secs(4)).await;

    // Zero .bashrc / .zshrc edits.
    assert_eq!(fs::read_to_string(&bashrc).unwrap(), "# sentinel bashrc\n");
    assert_eq!(fs::read_to_string(&zshrc).unwrap(), "# sentinel zshrc\n");
}

#[test]
fn launch_cli_print_env_is_cross_platform_and_does_not_start_proxy() {
    let temp = TempDir::new().expect("tempdir");
    let port = free_loopback_port();
    let cfg_path = write_isolated_config(&temp, port);
    let fake_agy = temp
        .path()
        .join(if cfg!(windows) { "agy.cmd" } else { "agy" });
    fs::write(&fake_agy, "echo ok\n").expect("write fake agy");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755))
            .expect("chmod +x fake agy");
    }

    let out = isolated_cli_command(temp.path())
        .args([
            "launch",
            "--port",
            &port.to_string(),
            "--config",
            &cfg_path.to_string_lossy(),
            "--cli",
            "--app",
            &fake_agy.to_string_lossy(),
            "--print-env",
            "--",
            "-p",
            "hello",
        ])
        .output()
        .expect("run launch --cli --print-env");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&format!("CLOUD_CODE_URL=\"http://127.0.0.1:{port}\"")));
    assert!(stdout.contains(&format!(
        "GOOGLE_GEMINI_BASE_URL=\"http://127.0.0.1:{port}\""
    )));
    assert!(stdout.contains("AGY_COMPANION_PARENT_HYBRID_ACTIVE=\"1\""));
    assert!(stdout.contains("JETSKI_MCP_ENV_RESTORE_PREFIX="));
    assert!(stdout.contains("JETSKI_MCP_ENV_RESTORE_VARS="));
    assert!(stdout.contains("-p hello"));
    assert!(
        !temp.path().join("proxy.pid").exists(),
        "--print-env must not start proxy"
    );
}
