use std::fs;
use std::time::Duration;

use companion_core::{ApiKey, AuthStore, FileAuthStore, GeminiCredentials};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[cfg(feature = "dev-debug")]
use crate::common::ChildGuard;
use crate::common::{
    config_with_port, free_loopback_port, isolated_cli_command, loopback_http_client,
    spawn_serve_and_wait_healthy,
};

async fn spawn_mock_gemini_unary(
    response_text: &'static str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock gemini");
    let port = listener.local_addr().expect("addr").port();
    let handle = tokio::spawn(async move {
        let body = serde_json::json!({
            "candidates": [{
                "content": {
                    "parts": [{ "text": response_text }],
                    "role": "model"
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 7,
                "candidatesTokenCount": 3,
                "totalTokenCount": 10
            }
        })
        .to_string();
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let body = body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });
    tokio::task::yield_now().await;
    (port, handle)
}

async fn wait_for_sidecar_ui_ready(client: &reqwest::Client, ui_port: u16) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let url = format!("http://127.0.0.1:{ui_port}/");
    while tokio::time::Instant::now() < deadline {
        if let Ok(resp) = client
            .get(&url)
            .timeout(Duration::from_secs(1))
            .send()
            .await
            && resp.status() == reqwest::StatusCode::OK
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("sidecar UI on 127.0.0.1:{ui_port} did not become ready in time");
}

#[cfg(not(feature = "dev-debug"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_build_returns_404_for_debug_api_and_ignores_debug_json_on_disk() {
    let (upstream_port, upstream_handle) = spawn_mock_gemini_unary("release-ok").await;

    let temp = TempDir::new().expect("tempdir");
    let cfg_path = temp.path().join("config.json");
    let debug_cfg_path = temp.path().join("debug.json");
    let usage_dir = temp.path().join("usage");

    let mut cfg = config_with_port(free_loopback_port());
    cfg.providers.gemini.base_url = format!("http://127.0.0.1:{upstream_port}");
    cfg.usage_dir = Some(usage_dir);
    cfg.save_secure(&cfg_path).expect("save config");
    FileAuthStore::for_config_path(&cfg_path)
        .expect("auth store")
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict("AIzaSyRelDebugIgn1234").unwrap(),
        ))
        .expect("save gemini auth");

    // Pre-seed debug.json with enabled: true; release builds must ignore it completely.
    fs::write(
        &debug_cfg_path,
        r#"{"schema_version":1,"enabled":true,"ttl_secs":86400}"#,
    )
    .expect("seed debug.json");

    let sidecar_port = free_loopback_port();
    let token = "release-sidecar-token";
    let client = loopback_http_client();
    let (guard, port, _health) = spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
        let mut cmd = isolated_cli_command(temp.path());
        cmd.env("ANTIGRAVITY_SIDECAR_WEB_PORT", sidecar_port.to_string())
            .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", token)
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path);
        cmd
    })
    .await;

    wait_for_sidecar_ui_ready(client, sidecar_port).await;

    for endpoint in ["/_api/get_debug_config", "/_api/set_debug_config"] {
        let body = if endpoint.ends_with("set_debug_config") {
            r#"{"enabled":true}"#
        } else {
            "{}"
        };
        let resp = client
            .post(format!("http://127.0.0.1:{sidecar_port}{endpoint}"))
            .header("x-sidecar-token", token)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .expect("post debug endpoint");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::NOT_FOUND,
            "release build must return 404 for {endpoint}"
        );
    }

    let llm_resp = client
        .post(format!(
            "http://127.0.0.1:{port}/v1beta/models/gemini-4-hydrogen:generateContent"
        ))
        .header("content-type", "application/json")
        .body(r#"{"contents":[{"parts":[{"text":"hello release"}]}]}"#)
        .send()
        .await
        .expect("send generateContent");
    assert_eq!(llm_resp.status(), reqwest::StatusCode::OK);
    let llm_text = llm_resp.text().await.expect("read body");
    assert!(llm_text.contains("release-ok"));

    let _ = guard.kill_and_wait();
    upstream_handle.abort();

    let debug_dir = temp.path().join("debug");
    assert!(
        !debug_dir.exists(),
        "release build must never create debug/ cache directory"
    );
}

#[cfg(feature = "dev-debug")]
mod dev_debug_enabled_tests {
    #[cfg(unix)]
    use std::process::Command;
    use std::time::SystemTime;

    use serde_json::Value;

    use super::*;
    use crate::common::isolated_tokio_cli_command;

    fn list_debug_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.filter_map(Result::ok) {
            let p = entry.path();
            if p.is_dir() {
                if let Ok(sub_entries) = fs::read_dir(&p) {
                    for sub in sub_entries.filter_map(Result::ok) {
                        let sp = sub.path();
                        if sp
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("llm-debug-") && n.ends_with(".json"))
                        {
                            out.push(sp);
                        }
                    }
                }
            } else if p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("llm-debug-") && n.ends_with(".json"))
            {
                out.push(p);
            }
        }
        out.sort();
        out
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dev_debug_sidecar_api_adopt_running_capture_redaction_and_ttl_sweep() {
        let (upstream_port, upstream_handle) = spawn_mock_gemini_unary("debug-capture-ok").await;

        let temp = TempDir::new().expect("tempdir");
        let cfg_path = temp.path().join("config.json");
        let debug_cfg_path = temp.path().join("debug.json");
        let usage_dir = temp.path().join("usage");
        let debug_dir = temp.path().join("debug");

        let mut cfg = config_with_port(free_loopback_port());
        cfg.providers.gemini.base_url = format!("http://127.0.0.1:{upstream_port}");
        cfg.usage_dir = Some(usage_dir);
        cfg.save_secure(&cfg_path).expect("save config");
        FileAuthStore::for_config_path(&cfg_path)
            .expect("auth store")
            .save_gemini(&GeminiCredentials::new(
                ApiKey::parse_strict("AIzaSyDevDebugKey1234").unwrap(),
            ))
            .expect("save gemini auth");

        // Pre-seed an expired capture file (2 days old) and a fresh file in debug/.
        fs::create_dir_all(&debug_dir).expect("mkdir debug");
        let expired_file = debug_dir.join("llm-debug-1-p1-000001-gemini.json");
        let fresh_file = debug_dir.join("llm-debug-2-p1-000002-gemini.json");
        fs::write(&expired_file, "{}\n").expect("write expired");
        fs::write(&fresh_file, "{}\n").expect("write fresh");
        let old_mtime = SystemTime::now() - Duration::from_secs(48 * 3600);
        fs::File::options()
            .write(true)
            .open(&expired_file)
            .expect("open expired")
            .set_modified(old_mtime)
            .expect("set_modified");

        // 1. Start primary proxy process (runs startup TTL sweep!).
        let client = loopback_http_client();
        let (proxy_guard, port, _health) =
            spawn_serve_and_wait_healthy(client, &cfg_path, |port| {
                let mut cmd = isolated_cli_command(temp.path());
                cmd.args(["serve", "--port", &port.to_string(), "--config"])
                    .arg(&cfg_path);
                cmd
            })
            .await;

        assert!(
            !expired_file.exists(),
            "startup TTL sweep must delete expired capture file"
        );
        assert!(
            fresh_file.exists(),
            "fresh capture file must survive startup"
        );

        // 2. Start a second sidecar process in `--adopt-running` mode hosting the Sidecar Web UI.
        let sidecar_port = free_loopback_port();
        let token = "dev-debug-sidecar-tok";
        let mut adopt_cmd = isolated_cli_command(temp.path());
        adopt_cmd
            .env("ANTIGRAVITY_SIDECAR_WEB_PORT", sidecar_port.to_string())
            .env("ANTIGRAVITY_SIDECAR_UI_TOKEN", token)
            .args(["serve", "--port", &port.to_string(), "--config"])
            .arg(&cfg_path)
            .arg("--adopt-running");
        let adopt_guard = ChildGuard::new(adopt_cmd.spawn().expect("spawn adopt sidecar"));
        wait_for_sidecar_ui_ready(client, sidecar_port).await;

        // Enforce X-Sidecar-Token (401) & application/json (415).
        for endpoint in ["/_api/get_debug_config", "/_api/set_debug_config"] {
            let unauth = client
                .post(format!("http://127.0.0.1:{sidecar_port}{endpoint}"))
                .header("content-type", "application/json")
                .body("{}")
                .send()
                .await
                .expect("unauth");
            assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

            let wrong_ct = client
                .post(format!("http://127.0.0.1:{sidecar_port}{endpoint}"))
                .header("x-sidecar-token", token)
                .header("content-type", "text/plain")
                .body("{}")
                .send()
                .await
                .expect("wrong_ct");
            assert_eq!(
                wrong_ct.status(),
                reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE
            );
        }

        // Initial GET returns disabled default without creating debug.json.
        let get_resp = client
            .post(format!(
                "http://127.0.0.1:{sidecar_port}/_api/get_debug_config"
            ))
            .header("x-sidecar-token", token)
            .header("content-type", "application/json")
            .body("{}")
            .send()
            .await
            .expect("get_debug_config");
        assert_eq!(get_resp.status(), reqwest::StatusCode::OK);
        let get_json: Value = get_resp.json().await.expect("parse get_debug_config");
        assert_eq!(get_json["enabled"], false);
        assert_eq!(get_json["ttl_secs"], 86_400);
        assert_eq!(
            get_json["config_path"].as_str(),
            Some(debug_cfg_path.to_str().unwrap())
        );
        assert_eq!(
            get_json["cache_dir"].as_str(),
            Some(debug_dir.to_str().unwrap())
        );
        assert!(!debug_cfg_path.exists());

        // Reject unknown fields in set_debug_config.
        let bad_set = client
            .post(format!(
                "http://127.0.0.1:{sidecar_port}/_api/set_debug_config"
            ))
            .header("x-sidecar-token", token)
            .header("content-type", "application/json")
            .body(r#"{"enabled":true,"extra":123}"#)
            .send()
            .await
            .expect("bad set");
        assert_eq!(bad_set.status(), reqwest::StatusCode::BAD_REQUEST);

        // Seed another file older than 60s so toggling with ttl_secs=60 sweeps it.
        let short_ttl_expired = debug_dir.join("llm-debug-3-p1-000003-gemini.json");
        fs::write(&short_ttl_expired, "{}\n").expect("write short ttl expired");
        fs::File::options()
            .write(true)
            .open(&short_ttl_expired)
            .expect("open short ttl")
            .set_modified(SystemTime::now() - Duration::from_secs(120))
            .expect("set_modified short ttl");

        // Enable via --adopt-running Sidecar UI -> writes 0600 debug.json & sweeps expired file.
        let set_on = client
            .post(format!(
                "http://127.0.0.1:{sidecar_port}/_api/set_debug_config"
            ))
            .header("x-sidecar-token", token)
            .header("content-type", "application/json")
            .body(r#"{"enabled":true,"ttl_secs":60}"#)
            .send()
            .await
            .expect("set_debug_config on");
        assert_eq!(set_on.status(), reqwest::StatusCode::OK);
        let set_on_json: Value = set_on.json().await.expect("parse set on");
        assert_eq!(set_on_json["enabled"], true);
        assert_eq!(set_on_json["ttl_secs"], 60);
        assert!(debug_cfg_path.is_file());
        assert!(
            !short_ttl_expired.exists(),
            "set_debug_config must trigger TTL sweep with updated ttl_secs"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&debug_cfg_path)
                    .expect("debug.json meta")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }

        // Send live request through primary proxy -> hot-reloads debug.json and writes capture.
        let req_resp = client
            .post(format!(
                "http://127.0.0.1:{port}/v1beta/models/gemini-4-hydrogen:generateContent"
            ))
            .header("content-type", "application/json")
            .header("authorization", "Bearer live-secret-bearer-token-9999")
            .header("x-goog-api-key", "AIzaSyInboundHeaderSecret1")
            .body(r#"{"contents":[{"parts":[{"text":"hello dev debug"}]}]}"#)
            .send()
            .await
            .expect("send generateContent");
        assert_eq!(req_resp.status(), reqwest::StatusCode::OK);
        let body_text = req_resp.text().await.expect("read body");
        assert!(body_text.contains("debug-capture-ok"));

        // Wait for async writer task to flush capture file to debug/.
        let write_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut captured_path = None;
        while tokio::time::Instant::now() < write_deadline {
            let files = list_debug_files(&debug_dir);
            if let Some(found) = files.into_iter().find(|p| p != &fresh_file) {
                captured_path = Some(found);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let captured_path = captured_path.expect("capture file must be written to debug/");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&debug_dir)
                    .expect("debug dir meta")
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(&captured_path)
                    .expect("capture file meta")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }

        let raw_capture = fs::read_to_string(&captured_path).expect("read capture file");
        assert!(!raw_capture.contains("AIzaSyDevDebugKey1234"));
        assert!(!raw_capture.contains("AIzaSyInboundHeaderSecret1"));
        assert!(!raw_capture.contains("live-secret-bearer-token-9999"));
        let capture_json: Value = serde_json::from_str(&raw_capture).expect("parse capture JSON");
        assert_eq!(capture_json["provider"], "gemini");
        assert_eq!(
            capture_json["inbound_request"]["headers"]["authorization"],
            "Bearer <redacted>"
        );
        assert_eq!(
            capture_json["inbound_request"]["headers"]["x-goog-api-key"],
            "<redacted>"
        );
        assert_eq!(capture_json["client_response"]["status"], 200);
        assert_eq!(
            capture_json["upstream_attempts"][0]["request"]["headers"]["x-goog-api-key"],
            "<redacted>"
        );

        // Disable via Sidecar UI; subsequent request must not create another capture file.
        let set_off = client
            .post(format!(
                "http://127.0.0.1:{sidecar_port}/_api/set_debug_config"
            ))
            .header("x-sidecar-token", token)
            .header("content-type", "application/json")
            .body(r#"{"enabled":false}"#)
            .send()
            .await
            .expect("set_debug_config off");
        assert_eq!(set_off.status(), reqwest::StatusCode::OK);
        let count_before = list_debug_files(&debug_dir).len();

        let req_resp2 = client
            .post(format!(
                "http://127.0.0.1:{port}/v1beta/models/gemini-4-hydrogen:generateContent"
            ))
            .header("content-type", "application/json")
            .body(r#"{"contents":[{"parts":[{"text":"after disable"}]}]}"#)
            .send()
            .await
            .expect("send after disable");
        assert_eq!(req_resp2.status(), reqwest::StatusCode::OK);

        // Clean shutdown drains writer before exiting; confirm no extra file was written.
        let _ = adopt_guard.kill_and_wait();
        #[cfg(unix)]
        {
            let pid = proxy_guard.id().to_string();
            let _ = tokio::task::spawn_blocking(move || {
                Command::new("kill").args(["-TERM", &pid]).status()
            })
            .await;
            let output = tokio::task::spawn_blocking(move || proxy_guard.wait_with_output())
                .await
                .expect("join wait")
                .expect("wait_with_output");
            assert_eq!(output.status.code(), Some(0));
        }
        #[cfg(not(unix))]
        let _ = proxy_guard.kill_and_wait();

        upstream_handle.abort();
        assert_eq!(list_debug_files(&debug_dir).len(), count_before);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dev_debug_uninstall_purge_removes_debug_json_and_cache_dir_and_preserves_symlink_target()
     {
        let temp = TempDir::new().expect("tempdir");
        let home = temp.path().join("home");
        let xdg_config = temp.path().join("xdg_config");
        let xdg_data = temp.path().join("xdg_data");
        let plugins_dir = temp.path().join("plugins");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&plugins_dir).expect("mkdir plugins");

        let cfg_path = xdg_config.join("agy-companion").join("config.json");
        let cfg = config_with_port(free_loopback_port());
        cfg.save_secure(&cfg_path).expect("save config");
        let debug_cfg_path = xdg_config.join("agy-companion").join("debug.json");
        fs::write(
            &debug_cfg_path,
            r#"{"schema_version":1,"enabled":true,"ttl_secs":86400}"#,
        )
        .expect("write debug.json");

        let debug_dir = xdg_data.join("agy-companion").join("debug");
        fs::create_dir_all(&debug_dir).expect("mkdir debug");
        let capture_file = debug_dir.join("llm-debug-1-p1-000001-gemini.json");
        fs::write(&capture_file, "{}\n").expect("write capture");

        let install_out = isolated_tokio_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .args([
                "install",
                "--plugins-dir",
                plugins_dir.to_str().unwrap(),
                "--no-launcher-hook",
                "--no-start-proxy",
                "--json",
            ])
            .output()
            .await
            .expect("install");
        assert_eq!(
            install_out.status.code(),
            Some(0),
            "stderr={}",
            String::from_utf8_lossy(&install_out.stderr)
        );

        // Non-purge uninstall preserves debug.json and debug/.
        let uninst_out = isolated_tokio_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .args([
                "uninstall",
                "--plugins-dir",
                plugins_dir.to_str().unwrap(),
                "--json",
            ])
            .output()
            .await
            .expect("uninstall");
        assert_eq!(uninst_out.status.code(), Some(0));
        let uninst_json: Value = serde_json::from_slice(&uninst_out.stdout).expect("uninst json");
        let preserved = uninst_json["preserved_paths"].as_array().unwrap();
        assert!(
            preserved
                .iter()
                .any(|p| p.as_str() == Some(debug_cfg_path.to_str().unwrap()))
        );
        assert!(
            preserved
                .iter()
                .any(|p| p.as_str() == Some(debug_dir.to_str().unwrap()))
        );
        assert!(debug_cfg_path.is_file());
        assert!(capture_file.is_file());

        // Dry-run --purge reports debug.json and debug/ without deleting them.
        let dry_purge_out = isolated_tokio_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .args([
                "uninstall",
                "--plugins-dir",
                plugins_dir.to_str().unwrap(),
                "--purge",
                "--dry-run",
                "--json",
            ])
            .output()
            .await
            .expect("dry purge");
        assert_eq!(dry_purge_out.status.code(), Some(0));
        let dry_json: Value = serde_json::from_slice(&dry_purge_out.stdout).expect("dry json");
        let dry_purged = dry_json["purged_paths"].as_array().unwrap();
        assert!(
            dry_purged
                .iter()
                .any(|p| p.as_str() == Some(debug_cfg_path.to_str().unwrap()))
        );
        assert!(
            dry_purged
                .iter()
                .any(|p| p.as_str() == Some(debug_dir.to_str().unwrap()))
        );
        assert!(debug_cfg_path.is_file());
        assert!(capture_file.is_file());

        // Real --purge deletes debug.json and debug/.
        let purge_out = isolated_tokio_cli_command(&home)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .args([
                "uninstall",
                "--plugins-dir",
                plugins_dir.to_str().unwrap(),
                "--purge",
                "--json",
            ])
            .output()
            .await
            .expect("purge");
        assert_eq!(purge_out.status.code(), Some(0));
        let purge_json: Value = serde_json::from_slice(&purge_out.stdout).expect("purge json");
        let purged = purge_json["purged_paths"].as_array().unwrap();
        assert!(
            purged
                .iter()
                .any(|p| p.as_str() == Some(debug_cfg_path.to_str().unwrap()))
        );
        assert!(
            purged
                .iter()
                .any(|p| p.as_str() == Some(debug_dir.to_str().unwrap()))
        );
        assert!(!debug_cfg_path.exists());
        assert!(!debug_dir.exists());

        // Symlinked debug/ directory must be refused without deleting its target.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let victim_dir = temp.path().join("victim_dir");
            fs::create_dir_all(&victim_dir).expect("mkdir victim");
            let victim_sentinel = victim_dir.join("keep.txt");
            fs::write(&victim_sentinel, "KEEP\n").expect("write victim");

            fs::create_dir_all(debug_dir.parent().unwrap()).expect("mkdir data dir");
            symlink(&victim_dir, &debug_dir).expect("symlink debug dir");

            let sym_purge_out = isolated_tokio_cli_command(&home)
                .env("XDG_CONFIG_HOME", &xdg_config)
                .env("XDG_DATA_HOME", &xdg_data)
                .args([
                    "uninstall",
                    "--plugins-dir",
                    plugins_dir.to_str().unwrap(),
                    "--purge",
                    "--json",
                ])
                .output()
                .await
                .expect("symlink purge");
            assert_eq!(sym_purge_out.status.code(), Some(0));
            let sym_json: Value =
                serde_json::from_slice(&sym_purge_out.stdout).expect("sym purge json");
            let warnings = sym_json["warnings"].as_array().unwrap();
            assert!(
                warnings.iter().any(|w| {
                    w.as_str()
                        .is_some_and(|s| s.to_lowercase().contains("symlink"))
                }),
                "expected symlink warning, got {warnings:?}"
            );
            assert!(
                victim_sentinel.is_file(),
                "symlink target must never be deleted"
            );
        }
    }
}
