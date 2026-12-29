use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use tempfile::TempDir;

use crate::common::{
    ChildGuard, config_with_port, free_loopback_port, isolated_cli_command, loopback_http_client,
    run_with_captured_files,
};

fn write_isolated_config(temp: &TempDir) -> PathBuf {
    let cfg_path = temp.path().join("config.json");
    let mut cfg = config_with_port(free_loopback_port());
    cfg.usage_dir = Some(temp.path().join("usage"));
    cfg.save_secure(&cfg_path).expect("save isolated config");
    cfg_path
}

fn extract_code_from_stdout(output: &str, port: u16) -> String {
    let prefix = format!("http://127.0.0.1:{port}/?code=");
    let after = output
        .split(&prefix)
        .nth(1)
        .unwrap_or_else(|| panic!("expected '{prefix}<CODE>' in stdout: {output}"));
    after
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("empty bootstrap code in stdout: {output}"))
        .to_string()
}

fn read_stdout_until_code_url(
    stdout: std::process::ChildStdout,
    port: u16,
    timeout: Duration,
) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut captured = String::new();
        let needle = format!("http://127.0.0.1:{port}/?code=");
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    captured.push_str(&line);
                    if captured.contains(&needle) {
                        break;
                    }
                }
            }
        }
        let _ = tx.send(captured);
    });
    rx.recv_timeout(timeout)
        .expect("timed out waiting for standalone UI URL on stdout")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_no_open_enforces_browser_auth_csrf_cookie_and_standalone_surface() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_isolated_config(&temp);
    let ui_port = free_loopback_port();

    let mut cmd = isolated_cli_command(temp.path());
    cmd.args([
        "ui",
        "--no-open",
        "--no-start-proxy",
        "--port",
        &ui_port.to_string(),
        "--config",
    ])
    .arg(&cfg_path)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut guard = ChildGuard::new(cmd.spawn().expect("spawn agy-companion ui"));
    let stdout = guard.take_stdout().expect("stdout pipe");
    let banner_out = tokio::task::spawn_blocking(move || {
        read_stdout_until_code_url(stdout, ui_port, Duration::from_secs(6))
    })
    .await
    .expect("join stdout reader");

    assert!(
        banner_out.contains(&format!("ssh -L {ui_port}:127.0.0.1:{ui_port}")),
        "expected ssh -L guidance in stdout:\n{banner_out}"
    );
    let code = extract_code_from_stdout(&banner_out, ui_port);

    let client = loopback_http_client();
    let base_url = format!("http://127.0.0.1:{ui_port}");

    // 1. GET / injects browser auth meta, frame-ancestors 'none', and X-Frame-Options: DENY.
    let index_resp = client
        .get(format!("{base_url}/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(index_resp.status(), StatusCode::OK);
    let csp = index_resp
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        csp.contains("frame-ancestors 'none'"),
        "expected frame-ancestors 'none' in CSP: {csp}"
    );
    assert_eq!(
        index_resp
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let html = index_resp.text().await.expect("read index html");
    assert!(
        html.contains(r#"<meta name="agyc-auth-mode" content="browser">"#),
        "expected standalone browser auth meta tag in HTML"
    );

    let expected_host = format!("127.0.0.1:{ui_port}");
    let expected_origin = format!("http://127.0.0.1:{ui_port}");

    // 2. Cross-port CSRF rejection (`Sec-Fetch-Site: same-site` -> 403).
    let csrf_resp = client
        .post(format!("{base_url}/_api/exchange"))
        .header(reqwest::header::HOST, &expected_host)
        .header(reqwest::header::ORIGIN, &expected_origin)
        .header("sec-fetch-site", "same-site")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .expect("POST /_api/exchange same-site");
    assert_eq!(csrf_resp.status(), StatusCode::FORBIDDEN);

    // 3. Valid POST /_api/exchange burns `?code=` and sets HttpOnly SameSite=Strict cookie.
    let ex_resp = client
        .post(format!("{base_url}/_api/exchange"))
        .header(reqwest::header::HOST, &expected_host)
        .header(reqwest::header::ORIGIN, &expected_origin)
        .header("sec-fetch-site", "same-origin")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .expect("POST /_api/exchange");
    assert_eq!(ex_resp.status(), StatusCode::OK);
    let set_cookie = ex_resp
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("Set-Cookie header on /_api/exchange")
        .to_string();
    assert!(
        set_cookie.starts_with("agyc_ui="),
        "Set-Cookie: {set_cookie}"
    );
    assert!(set_cookie.contains("HttpOnly"), "Set-Cookie: {set_cookie}");
    assert!(
        set_cookie.contains("SameSite=Strict"),
        "Set-Cookie: {set_cookie}"
    );
    assert!(
        set_cookie.contains("Path=/_api/refresh_token"),
        "Set-Cookie: {set_cookie}"
    );
    let cookie_pair = set_cookie
        .split(';')
        .next()
        .expect("cookie key=val")
        .trim()
        .to_string();

    let ex_json: serde_json::Value = ex_resp.json().await.expect("parse exchange JSON");
    assert_eq!(ex_json.get("ok").and_then(|v| v.as_bool()), Some(true));
    let token = ex_json
        .get("token")
        .and_then(|v| v.as_str())
        .expect("sidecar token")
        .to_string();
    assert!(!token.is_empty());

    // 4. Reusing burned `?code=` fails 401.
    let replay_resp = client
        .post(format!("{base_url}/_api/exchange"))
        .header(reqwest::header::HOST, &expected_host)
        .header(reqwest::header::ORIGIN, &expected_origin)
        .header("sec-fetch-site", "same-origin")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .expect("replay /_api/exchange");
    assert_eq!(replay_resp.status(), StatusCode::UNAUTHORIZED);

    // 5. POST /_api/refresh_token with reload cookie returns token.
    let refresh_resp = client
        .post(format!("{base_url}/_api/refresh_token"))
        .header(reqwest::header::HOST, &expected_host)
        .header(reqwest::header::ORIGIN, &expected_origin)
        .header("sec-fetch-site", "same-origin")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::COOKIE, &cookie_pair)
        .body("{}")
        .send()
        .await
        .expect("POST /_api/refresh_token");
    assert_eq!(refresh_resp.status(), StatusCode::OK);
    let refresh_json: serde_json::Value = refresh_resp.json().await.expect("parse refresh JSON");
    assert_eq!(
        refresh_json.get("token").and_then(|v| v.as_str()),
        Some(token.as_str())
    );

    // 6. POST /_api/get_settings returns host_surface == "standalone_browser".
    let settings_resp = client
        .post(format!("{base_url}/_api/get_settings"))
        .header("x-sidecar-token", &token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
        .expect("POST /_api/get_settings");
    assert_eq!(settings_resp.status(), StatusCode::OK);
    let settings_json: serde_json::Value = settings_resp.json().await.expect("parse settings JSON");
    assert_eq!(
        settings_json.get("host_surface").and_then(|v| v.as_str()),
        Some("standalone_browser")
    );

    guard.kill_and_wait().expect("stop standalone ui process");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_detach_exits_zero_immediately_and_stops_after_idle_timeout() {
    let temp = TempDir::new().expect("tempdir");
    let cfg_path = write_isolated_config(&temp);
    let ui_port = free_loopback_port();

    let mut cmd = isolated_cli_command(temp.path());
    cmd.args([
        "ui",
        "--detach",
        "--no-open",
        "--no-start-proxy",
        "--idle-shutdown-secs",
        "1",
        "--port",
        &ui_port.to_string(),
        "--config",
    ])
    .arg(&cfg_path);

    let capture_dir = temp.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        run_with_captured_files(&mut cmd, &capture_dir, "ui-detach")
    })
    .await
    .expect("join detach ui parent")
    .expect("run ui --detach");
    assert_eq!(
        out.status.code(),
        Some(0),
        "ui --detach parent must exit 0; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let _code = extract_code_from_stdout(&stdout, ui_port);

    // Background detached UI server responds immediately on GET /.
    let client = loopback_http_client();
    let url = format!("http://127.0.0.1:{ui_port}/");
    let resp = client.get(&url).send().await.expect("GET / on detached UI");
    assert_eq!(resp.status(), StatusCode::OK);

    // Detached UI server exits cleanly after --idle-shutdown-secs 1.
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut closed = false;
    while Instant::now() < deadline {
        if client
            .get(&url)
            .timeout(Duration::from_millis(200))
            .send()
            .await
            .is_err()
        {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        closed,
        "detached UI server must shut down cleanly after --idle-shutdown-secs 1"
    );
}
