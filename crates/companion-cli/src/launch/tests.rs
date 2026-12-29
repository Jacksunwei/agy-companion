use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[cfg(unix)]
use super::cli::{
    CliBinaryDiscoveryEnv, TargetOs, build_agy_command, resolve_agy_cli_binary_with,
    resolve_companion_daemon_binary, run_launch_cli_inner,
};
use super::cli::{has_any_configured_provider, is_agyc_basename};
use super::*;
#[cfg(unix)]
use crate::daemon::{DetachedDaemonOptions, build_detached_proxy_daemon_command};

#[test]
fn formats_hybrid_launch_command_with_all_required_env_vars() {
    let rendered = format_hybrid_launch_command(
        4141,
        Path::new("/Applications/Antigravity.app/Contents/MacOS/Antigravity"),
    );
    assert!(rendered.contains("CLOUD_CODE_URL=\"http://127.0.0.1:4141\""));
    assert!(rendered.contains("GOOGLE_GEMINI_BASE_URL=\"http://127.0.0.1:4141\""));
    assert!(rendered.contains("AGY_COMPANION_PARENT_HYBRID_ACTIVE=\"1\""));
    assert!(rendered.contains("GEMINI_API_KEY=\"agy-companion-local\""));
    assert!(rendered.contains("JETSKI_MCP_ENV_RESTORE_PREFIX=\"AGY_COMPANION_ORIG_\""));
    assert!(rendered.contains(
        "JETSKI_MCP_ENV_RESTORE_VARS=\"CLOUD_CODE_URL,GOOGLE_GEMINI_BASE_URL,GEMINI_API_KEY\""
    ));
    assert!(rendered.contains("/Applications/Antigravity.app/Contents/MacOS/Antigravity"));

    let env = build_hybrid_launch_env(4141, &LaunchEnvSnapshot::default());
    assert!(env.set.contains(&(
        companion_core::integration::PARENT_HYBRID_ACTIVE_ENV.to_string(),
        "1".to_string()
    )));
    let restore_vars = env
        .set
        .iter()
        .find(|(k, _)| k == "JETSKI_MCP_ENV_RESTORE_VARS")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(
        !restore_vars.contains(companion_core::integration::PARENT_HYBRID_ACTIVE_ENV),
        "AGY_COMPANION_PARENT_HYBRID_ACTIVE must stay outside JETSKI_MCP_ENV_RESTORE_VARS"
    );

    let quoted = format_hybrid_launch_command(4242, Path::new("/tmp/My App/Antigravity"));
    assert!(quoted.contains("'/tmp/My App/Antigravity'"));
}

#[test]
fn build_hybrid_launch_env_respects_real_gemini_key_and_never_touches_google_api_key() {
    let snap = LaunchEnvSnapshot {
        has_real_gemini_api_key: true,
        ..Default::default()
    };
    let env = build_hybrid_launch_env(4141, &snap);
    assert!(!env.set.iter().any(|(k, _)| k == "GEMINI_API_KEY"));
    assert!(!env.set.iter().any(|(k, _)| k.contains("GOOGLE_API_KEY")));
    assert!(!env.unset.iter().any(|k| k.contains("GOOGLE_API_KEY")));
    assert!(!env.unset.iter().any(|k| k.ends_with("GEMINI_API_KEY")));

    let vars = env
        .set
        .iter()
        .find(|(k, _)| k == "JETSKI_MCP_ENV_RESTORE_VARS")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert_eq!(vars, "CLOUD_CODE_URL,GOOGLE_GEMINI_BASE_URL");
}

#[test]
fn build_hybrid_launch_env_merges_valid_custom_prefix_and_sanitizes_invalid_prefix() {
    let custom = LaunchEnvSnapshot {
        existing_restore_prefix: Some("CUSTOM_".to_string()),
        existing_restore_vars: Some("FOO, BAR".to_string()),
        existing_cloud_code_url: Some("https://orig.example/$(id)".to_string()),
        existing_google_gemini_base_url: Some("https://gen.example".to_string()),
        ..Default::default()
    };
    let env = build_hybrid_launch_env(4242, &custom);
    assert!(env.set.contains(&(
        "JETSKI_MCP_ENV_RESTORE_PREFIX".to_string(),
        "CUSTOM_".to_string()
    )));
    assert!(env.set.contains(&(
        "JETSKI_MCP_ENV_RESTORE_VARS".to_string(),
        "FOO,BAR,CLOUD_CODE_URL,GOOGLE_GEMINI_BASE_URL,GEMINI_API_KEY".to_string()
    )));
    assert!(env.set.contains(&(
        "CUSTOM_CLOUD_CODE_URL".to_string(),
        "https://orig.example/$(id)".to_string()
    )));
    assert!(env.set.contains(&(
        "CUSTOM_GOOGLE_GEMINI_BASE_URL".to_string(),
        "https://gen.example".to_string()
    )));

    // Single-quoted backup value in --print-env prevents shell expansion
    let rendered = format_hybrid_launch_command_with_env(4242, Path::new("/opt/agy"), &custom);
    assert!(rendered.contains("CUSTOM_CLOUD_CODE_URL='https://orig.example/$(id)'"));
    assert!(rendered.contains("CUSTOM_GOOGLE_GEMINI_BASE_URL='https://gen.example'"));

    // Invalid prefix falls back to AGY_COMPANION_ORIG_
    for bad_prefix in ["$(evil)", "123BAD", "BAD-PREFIX", ""] {
        let bad = LaunchEnvSnapshot {
            existing_restore_prefix: Some(bad_prefix.to_string()),
            ..Default::default()
        };
        let env_bad = build_hybrid_launch_env(4141, &bad);
        assert!(env_bad.set.contains(&(
            "JETSKI_MCP_ENV_RESTORE_PREFIX".to_string(),
            DEFAULT_RESTORE_PREFIX.to_string()
        )));
    }
}

#[test]
fn build_hybrid_launch_env_preserves_three_state_unset_backup_when_already_tracked_in_restore_vars()
{
    let snap = LaunchEnvSnapshot {
        existing_restore_prefix: Some("OUTER_".to_string()),
        existing_restore_vars: Some("FOO, CLOUD_CODE_URL, GOOGLE_GEMINI_BASE_URL".to_string()),
        existing_cloud_code_url: Some("https://wrapper-cc.example".to_string()),
        existing_google_gemini_base_url: Some("https://wrapper-gem.example".to_string()),
        has_existing_prefixed_cloud_code_url: false,
        has_existing_prefixed_google_gemini_base_url: false,
        ..Default::default()
    };
    let env = build_hybrid_launch_env(4242, &snap);
    assert!(env.set.contains(&(
        "JETSKI_MCP_ENV_RESTORE_PREFIX".to_string(),
        "OUTER_".to_string()
    )));
    assert!(env.set.contains(&(
        "JETSKI_MCP_ENV_RESTORE_VARS".to_string(),
        "FOO,CLOUD_CODE_URL,GOOGLE_GEMINI_BASE_URL,GEMINI_API_KEY".to_string()
    )));
    // Neither backup var may be overwritten or explicitly unset — outer wrapper's 3-state
    // originally-unset sentinel must be preserved untouched.
    assert!(!env.set.iter().any(|(k, _)| k == "OUTER_CLOUD_CODE_URL"));
    assert!(!env.unset.iter().any(|k| k == "OUTER_CLOUD_CODE_URL"));
    assert!(
        !env.set
            .iter()
            .any(|(k, _)| k == "OUTER_GOOGLE_GEMINI_BASE_URL")
    );
    assert!(
        !env.unset
            .iter()
            .any(|k| k == "OUTER_GOOGLE_GEMINI_BASE_URL")
    );
}

#[tokio::test]
async fn run_launch_print_env_emits_command_without_spawning() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let mut buf = Vec::new();
    run_launch_with_env(
        Some(4321),
        Some(cfg_path),
        Some(PathBuf::from("/opt/antigravity")),
        true,
        &LaunchEnvSnapshot::default(),
        &mut buf,
    )
    .await
    .expect("print-env succeeds");
    let out = String::from_utf8(buf).expect("utf8");
    assert!(out.contains("CLOUD_CODE_URL=\"http://127.0.0.1:4321\""));
    assert!(out.contains("GOOGLE_GEMINI_BASE_URL=\"http://127.0.0.1:4321\""));
    assert!(out.contains("GEMINI_API_KEY=\"agy-companion-local\""));
    assert!(out.contains("JETSKI_MCP_ENV_RESTORE_PREFIX=\"AGY_COMPANION_ORIG_\""));
    assert!(out.contains("/opt/antigravity"));
}

async fn spawn_mock_router(router: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;
    (port, handle)
}

#[tokio::test]
async fn probe_running_companion_proxy_with_timeout_rejects_body_over_64_kib() {
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 1. Oversized with Content-Length header
    let big = format!(
        r#"{{"status":"ok","version":"0.1.0","protocol_version":1,"pad":"{}"}}"#,
        "a".repeat(MAX_PROBE_HEALTH_BODY_BYTES + 128)
    );
    let router = axum::Router::new().route("/health", get(move || async move { big.clone() }));
    let (cl_port, cl_handle) = spawn_mock_router(router).await;
    assert_eq!(
        probe_running_companion_proxy_with_timeout(cl_port, Duration::from_secs(2)).await,
        None
    );
    cl_handle.abort();

    // 2. Oversized chunked response without Content-Length header
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw");
    let chunked_port = listener.local_addr().expect("addr").port();
    let chunked_handle = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                .await;
            let chunk = vec![b'x'; 16 * 1024];
            let chunk_header = format!("{:x}\r\n", chunk.len());
            for _ in 0..5 {
                if stream.write_all(chunk_header.as_bytes()).await.is_err()
                    || stream.write_all(&chunk).await.is_err()
                    || stream.write_all(b"\r\n").await.is_err()
                {
                    break;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
        }
    });
    assert_eq!(
        probe_running_companion_proxy_with_timeout(chunked_port, Duration::from_secs(2)).await,
        None
    );
    chunked_handle.abort();
}

#[tokio::test]
async fn probe_running_companion_proxy_with_timeout_respects_fast_timeout() {
    use axum::routing::get;

    let router = axum::Router::new().route(
        "/health",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            axum::Json(HealthResponse {
                status: "ok".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                protocol_version: 1,
                role: None,
            })
        }),
    );
    let (port, handle) = spawn_mock_router(router).await;

    assert_eq!(
        probe_running_companion_proxy_with_timeout(port, Duration::ZERO).await,
        None
    );

    let started = Instant::now();
    let res = probe_running_companion_proxy_with_timeout(port, Duration::from_millis(250)).await;
    let elapsed = started.elapsed();
    assert_eq!(res, None);
    assert!(
        elapsed < Duration::from_millis(800),
        "expected fast timeout (<800ms), got {elapsed:?}"
    );
    handle.abort();
}

#[tokio::test]
async fn probe_running_companion_proxy_accepts_healthy_and_rejects_non_200_or_redirect() {
    use axum::http::StatusCode;
    use axum::response::Redirect;
    use axum::routing::get;

    // 1. Valid 200 OK health response
    let ok_router = axum::Router::new().route(
        "/health",
        get(|| async {
            axum::Json(HealthResponse {
                status: "ok".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                protocol_version: 1,
                role: None,
            })
        }),
    );
    let (ok_port, ok_handle) = spawn_mock_router(ok_router).await;
    let health = probe_running_companion_proxy(ok_port)
        .await
        .expect("healthy proxy should return Some");
    assert_eq!(health.status, "ok");
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(health.protocol_version, 1);
    ok_handle.abort();

    // 2. Redirect (302) rejected
    let redirect_router =
        axum::Router::new().route("/health", get(|| async { Redirect::temporary("/other") }));
    let (redir_port, redir_handle) = spawn_mock_router(redirect_router).await;
    assert_eq!(probe_running_companion_proxy(redir_port).await, None);
    redir_handle.abort();

    // 3. Non-200 (204 No Content and 503 Service Unavailable) rejected
    for status in [StatusCode::NO_CONTENT, StatusCode::SERVICE_UNAVAILABLE] {
        let err_router = axum::Router::new().route("/health", get(move || async move { status }));
        let (err_port, err_handle) = spawn_mock_router(err_router).await;
        assert_eq!(probe_running_companion_proxy(err_port).await, None);
        err_handle.abort();
    }
}

#[test]
fn apply_hybrid_launch_env_to_command_scrubs_sidecar_and_hook_vars() {
    let hybrid_env = build_hybrid_launch_env(4141, &LaunchEnvSnapshot::default());
    let mut cmd = Command::new("antigravity");
    apply_hybrid_launch_env_to_command(&mut cmd, &hybrid_env);

    let envs: std::collections::HashMap<&std::ffi::OsStr, Option<&std::ffi::OsStr>> =
        cmd.get_envs().collect();
    for scrubbed in SCRUBBED_LAUNCH_ENV_VARS {
        assert_eq!(
            envs.get(std::ffi::OsStr::new(scrubbed)),
            Some(&None),
            "{scrubbed} must be explicitly removed on launched app command"
        );
    }
    assert_eq!(
        envs.get(std::ffi::OsStr::new("CLOUD_CODE_URL")),
        Some(&Some(std::ffi::OsStr::new("http://127.0.0.1:4141")))
    );
}

#[test]
fn discover_windows_antigravity_exe_prefers_local_app_data_then_program_files_then_fallback() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let local_app_data = tmp.path().join("LocalAppData");
    let program_files = tmp.path().join("ProgramFiles");

    // Neither installed -> fallback to "antigravity"
    assert_eq!(
        discover_windows_antigravity_exe(Some(&local_app_data), Some(&program_files)),
        PathBuf::from("antigravity")
    );

    // Only ProgramFiles installed -> returns ProgramFiles\Antigravity\Antigravity.exe
    let pf_exe = program_files.join("Antigravity").join("Antigravity.exe");
    std::fs::create_dir_all(pf_exe.parent().unwrap()).expect("mkdir pf");
    std::fs::write(&pf_exe, b"stub").expect("write pf exe");
    assert_eq!(
        discover_windows_antigravity_exe(Some(&local_app_data), Some(&program_files)),
        pf_exe
    );

    // Both installed -> prefers %LOCALAPPDATA%\Programs\Antigravity\Antigravity.exe
    let local_exe = local_app_data
        .join("Programs")
        .join("Antigravity")
        .join("Antigravity.exe");
    std::fs::create_dir_all(local_exe.parent().unwrap()).expect("mkdir local");
    std::fs::write(&local_exe, b"stub").expect("write local exe");
    assert_eq!(
        discover_windows_antigravity_exe(Some(&local_app_data), Some(&program_files)),
        local_exe
    );

    // Empty, whitespace, relative, and traversal env values must fall back to "antigravity".
    for bad in [
        Path::new(""),
        Path::new("   "),
        Path::new("."),
        Path::new("../escape"),
    ] {
        assert_eq!(
            discover_windows_antigravity_exe(Some(bad), Some(bad)),
            PathBuf::from("antigravity"),
            "invalid Windows base dir {:?} must be rejected",
            bad
        );
    }

    // Symlinked Antigravity.exe must be rejected (no symlink following).
    #[cfg(unix)]
    {
        let sym_local = tmp.path().join("SymLocal");
        let sym_pf = tmp.path().join("SymPf");
        let decoy_target = tmp.path().join("decoy.exe");
        std::fs::write(&decoy_target, b"decoy").expect("write decoy");

        let sym_local_exe = sym_local
            .join("Programs")
            .join("Antigravity")
            .join("Antigravity.exe");
        std::fs::create_dir_all(sym_local_exe.parent().unwrap()).expect("mkdir sym local");
        std::os::unix::fs::symlink(&decoy_target, &sym_local_exe).expect("symlink local");

        let sym_pf_exe = sym_pf.join("Antigravity").join("Antigravity.exe");
        std::fs::create_dir_all(sym_pf_exe.parent().unwrap()).expect("mkdir sym pf");
        std::os::unix::fs::symlink(&decoy_target, &sym_pf_exe).expect("symlink pf");

        assert_eq!(
            discover_windows_antigravity_exe(Some(&sym_local), Some(&sym_pf)),
            PathBuf::from("antigravity"),
            "symlinked Antigravity.exe must be rejected"
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_launch_registers_spawned_desktop_pid_via_watch_pid() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    use axum::http::HeaderMap;
    use axum::routing::{get, post};
    use companion_providers::probe_client::{
        PROXY_CONTROL_TOKEN_HEADER, WatchPidRequest, WatchPidResponse,
    };

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let usage_dir = tmp.path().join("usage");
    std::fs::create_dir_all(&usage_dir).expect("mkdir usage");
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::json!({ "usage_dir": usage_dir }).to_string(),
    )
    .expect("write config");

    let fake_app = tmp.path().join("fake-antigravity");
    std::fs::write(&fake_app, "#!/bin/sh\nsleep 2\n").expect("write fake app");
    std::fs::set_permissions(&fake_app, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake app");

    let recorded: Arc<Mutex<Option<(String, WatchPidRequest)>>> = Arc::new(Mutex::new(None));
    let recorded_clone = Arc::clone(&recorded);
    let router = axum::Router::new()
        .route(
            "/health",
            get(|| async {
                axum::Json(HealthResponse {
                    status: "ok".to_string(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    protocol_version: 1,
                    role: Some("bootstrap".to_string()),
                })
            }),
        )
        .route(
            "/_internal/watch-pid",
            post(move |headers: HeaderMap, body: String| {
                let rec = Arc::clone(&recorded_clone);
                async move {
                    let tok = headers
                        .get(PROXY_CONTROL_TOKEN_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    let parsed: WatchPidRequest = serde_json::from_str(&body).unwrap();
                    let pid = parsed.pid;
                    *rec.lock().unwrap() = Some((tok, parsed));
                    axum::Json(WatchPidResponse {
                        ok: true,
                        pid,
                        watched_count: 1,
                        proxy_version: env!("CARGO_PKG_VERSION").to_string(),
                        port: 0,
                    })
                }
            }),
        );
    let (port, handle) = spawn_mock_router(router).await;

    let tok = crate::daemon::generate_control_token().expect("tok");
    let expected_tok = tok.expose().to_string();
    let pid_path = tmp.path().join(PROXY_PID_FILENAME);
    let _pid_guard = crate::daemon::write_proxy_pid(
        &pid_path,
        &crate::daemon::ProxyPidInfo::for_current_process(port).with_control_token(tok),
    )
    .expect("write pid");

    let mut out = Vec::new();
    run_launch_with_env(
        Some(port),
        Some(cfg_path),
        Some(fake_app),
        false,
        &LaunchEnvSnapshot::default(),
        &mut out,
    )
    .await
    .expect("launch succeeds");

    let (seen_tok, seen_req) = recorded
        .lock()
        .unwrap()
        .clone()
        .expect("watch-pid must be registered");
    assert_eq!(seen_tok, expected_tok);
    assert!(seen_req.pid > 1);
    assert_eq!(seen_req.kind, Some(WatchClientKind::Desktop));
    assert!(seen_req.start_token.is_some());
    // Terminate fake app cleanly so no orphan sleep lingers.
    let _ = Command::new("/bin/kill")
        .args(["-TERM", &seen_req.pid.to_string()])
        .output();
    handle.abort();
}

#[test]
fn is_agyc_argv0_matches_unix_and_windows_case_insensitively() {
    for raw in [
        "agyc",
        "/usr/local/bin/agyc",
        "/Users/test/.local/bin/agyc",
        "AGYC",
        "agyc.exe",
        "AGYC.EXE",
        r"C:\Users\test\AppData\Local\agy-companion\bin\agyc.exe",
    ] {
        assert!(is_agyc_basename(raw), "expected '{raw}' to match agyc");
        assert!(
            is_agyc_argv0(Some(OsStr::new(raw))),
            "expected OsStr '{raw}' to match agyc"
        );
    }

    for non_match in [
        "",
        "agy-companion",
        "/usr/local/bin/agy-companion",
        "agy",
        "agyc-helper",
        "my-agyc",
    ] {
        assert!(
            !is_agyc_basename(non_match),
            "expected '{non_match}' not to match agyc"
        );
    }
    assert!(!is_agyc_argv0(None));
}

#[test]
fn classify_agy_args_covers_skip_warm_only_and_watch_decision_table() {
    use companion_providers::probe_client::WatchClientKind;

    // Skip: global flags outside value-taking flags and before `--`
    for args in [
        vec!["--help"],
        vec!["-h"],
        vec!["--version"],
        vec!["-v"],
        vec!["--hub", "--help"],
        vec!["models", "--version"],
    ] {
        assert_eq!(
            classify_agy_args(&args),
            AgyArgClass::Skip,
            "expected Skip for {args:?}"
        );
    }

    // Skip: subcommands and 2-token subcommands
    for sub in [
        "help",
        "changelog",
        "install",
        "update",
        "login",
        "logout",
        "plugin",
        "plugins",
        "mcp",
        "conversations",
        "agent",
        "agents",
        "usage",
        "mic-serve",
    ] {
        assert_eq!(
            classify_agy_args([sub]),
            AgyArgClass::Skip,
            "expected Skip for '{sub}'"
        );
    }
    assert_eq!(classify_agy_args(["server", "status"]), AgyArgClass::Skip);
    assert_eq!(classify_agy_args(["server", "stop"]), AgyArgClass::Skip);
    assert_eq!(
        classify_agy_args(["remote-control", "status"]),
        AgyArgClass::Skip
    );
    assert_eq!(
        classify_agy_args(["remote-control", "stop"]),
        AgyArgClass::Skip
    );

    // WarmOnly
    assert_eq!(classify_agy_args(["models"]), AgyArgClass::WarmOnly);
    assert_eq!(
        classify_agy_args(["server", "start"]),
        AgyArgClass::WarmOnly
    );
    assert_eq!(
        classify_agy_args(["server", "restart"]),
        AgyArgClass::WarmOnly
    );

    // Watch(CliHub)
    assert_eq!(
        classify_agy_args(["--hub"]),
        AgyArgClass::Watch(WatchClientKind::CliHub)
    );
    assert_eq!(
        classify_agy_args(["--project", "/tmp/proj", "--hub"]),
        AgyArgClass::Watch(WatchClientKind::CliHub)
    );

    // Watch(CliServer)
    assert_eq!(
        classify_agy_args(["server"]),
        AgyArgClass::Watch(WatchClientKind::CliServer)
    );
    assert_eq!(
        classify_agy_args(["server", "run"]),
        AgyArgClass::Watch(WatchClientKind::CliServer)
    );

    // Watch(Cli): bare, flags, value-taking flags swallowing --help/--hub/login, `--` delimiter
    for args in [
        vec![],
        vec!["-c"],
        vec!["-r", "conv-123"],
        vec!["-p", "hello"],
        vec!["-p", "--help"],
        vec!["-p", "login"],
        vec!["--prompt=--version"],
        vec!["--model", "--hub"],
        vec!["--project=/tmp/p", "-i", "fix bug"],
        vec!["--settings", "help"],
        vec!["--", "--help"],
        vec!["--", "login"],
        vec!["--", "--hub"],
        vec!["acp"],
        vec!["agentview"],
        vec!["remote-control", "start"],
    ] {
        assert_eq!(
            classify_agy_args(&args),
            AgyArgClass::Watch(WatchClientKind::Cli),
            "expected Watch(Cli) for {args:?}"
        );
    }
}

#[cfg(unix)]
fn write_executable_stub(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("write stub");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod stub");
}

#[cfg(unix)]
#[test]
fn resolve_agy_cli_binary_respects_precedence_pathext_and_self_recursion_guard() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let self_bin = tmp.path().join("self").join("agy-companion");
    write_executable_stub(&self_bin);

    let app_override = tmp.path().join("override").join("agy");
    write_executable_stub(&app_override);
    let env_override = tmp.path().join("env").join("agy");
    write_executable_stub(&env_override);
    let path_dir1 = tmp.path().join("bin1");
    let path_dir2 = tmp.path().join("bin2");
    std::fs::create_dir_all(&path_dir1).expect("mkdir bin1");
    std::fs::create_dir_all(&path_dir2).expect("mkdir bin2");

    // Put a symlink `agy -> agy-companion`, `agyc`, and mixed-case `agyc.Exe` in bin1 to verify
    // self-recursion guard.
    std::os::unix::fs::symlink(&self_bin, path_dir1.join("agy")).expect("symlink self");
    write_executable_stub(&path_dir1.join("agyc"));
    let mixed_case_agyc = tmp.path().join("mixed").join("agyc.Exe");
    write_executable_stub(&mixed_case_agyc);
    let mixed_case_companion = tmp.path().join("mixed").join("AGY-COMPANION.eXe");
    write_executable_stub(&mixed_case_companion);
    let real_path_agy = path_dir2.join("agy");
    write_executable_stub(&real_path_agy);

    let path_env = std::env::join_paths([&path_dir1, &path_dir2]).expect("join paths");

    // 1. `--app` wins over `AGY_CLI_BIN` and `$PATH`
    let env = CliBinaryDiscoveryEnv {
        agy_cli_bin: Some(env_override.clone()),
        home_dir: Some(tmp.path().join("empty-home")),
        local_app_data: None,
        path_env: Some(path_env.clone()),
        path_ext: None,
        self_exe: Some(self_bin.clone()),
        ..Default::default()
    };
    assert_eq!(
        resolve_agy_cli_binary_with(Some(&app_override), &env, TargetOs::Linux).unwrap(),
        app_override
    );

    // 2. `AGY_CLI_BIN` wins over `$PATH`
    assert_eq!(
        resolve_agy_cli_binary_with(None, &env, TargetOs::Linux).unwrap(),
        env_override
    );

    // 3. `$PATH` skips self-symlink & agyc in bin1, finds real agy in bin2
    let env_path_only = CliBinaryDiscoveryEnv {
        agy_cli_bin: None,
        home_dir: Some(tmp.path().join("empty-home")),
        local_app_data: None,
        path_env: Some(path_env),
        path_ext: None,
        self_exe: Some(self_bin.clone()),
        ..Default::default()
    };
    // Note: on Linux dev hosts `/usr/bin/agy` doesn't exist in test, or if it does on a real
    // machine, check only if not present on host.
    if !Path::new("/usr/bin/agy").exists() && !Path::new("/usr/local/bin/agy").exists() {
        assert_eq!(
            resolve_agy_cli_binary_with(None, &env_path_only, TargetOs::Linux).unwrap(),
            real_path_agy
        );
    }

    // 4. Platform default (macOS ~/Applications/.../agy)
    let mac_home_agy = tmp
        .path()
        .join("home")
        .join("Applications/Antigravity.app/Contents/Resources/app/bin/agy");
    write_executable_stub(&mac_home_agy);
    let env_mac = CliBinaryDiscoveryEnv {
        home_dir: Some(tmp.path().join("home")),
        self_exe: Some(self_bin.clone()),
        ..Default::default()
    };
    if !Path::new("/Applications/Antigravity.app/Contents/Resources/app/bin/agy").exists() {
        assert_eq!(
            resolve_agy_cli_binary_with(None, &env_mac, TargetOs::Macos).unwrap(),
            mac_home_agy
        );
    }

    // 5. Windows platform default & PATHEXT ordering
    let win_local_app_data = tmp.path().join("LocalAppData");
    let win_agy_cmd = win_local_app_data.join("Programs/Antigravity/bin/agy.cmd");
    write_executable_stub(&win_agy_cmd);
    let env_win_default = CliBinaryDiscoveryEnv {
        local_app_data: Some(win_local_app_data),
        self_exe: Some(self_bin.clone()),
        ..Default::default()
    };
    assert_eq!(
        resolve_agy_cli_binary_with(None, &env_win_default, TargetOs::Windows).unwrap(),
        win_agy_cmd
    );

    let win_path_dir = tmp.path().join("win_path");
    let win_path_cmd = win_path_dir.join("agy.cmd");
    let win_path_exe = win_path_dir.join("agy.exe");
    write_executable_stub(&win_path_cmd);
    write_executable_stub(&win_path_exe);
    let env_win_pathext_cmd_first = CliBinaryDiscoveryEnv {
        path_env: Some(win_path_dir.clone().into_os_string()),
        path_ext: Some(".CMD;.EXE".into()),
        self_exe: Some(self_bin.clone()),
        ..Default::default()
    };
    let resolved_cmd =
        resolve_agy_cli_binary_with(None, &env_win_pathext_cmd_first, TargetOs::Windows).unwrap();
    assert!(
        resolved_cmd
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("agy.cmd")),
        "expected agy.cmd when .CMD precedes .EXE in PATHEXT, got {}",
        resolved_cmd.display()
    );

    let env_win_pathext_exe_first = CliBinaryDiscoveryEnv {
        path_env: Some(win_path_dir.into_os_string()),
        path_ext: Some(".EXE;.CMD".into()),
        self_exe: Some(self_bin.clone()),
        ..Default::default()
    };
    let resolved_exe =
        resolve_agy_cli_binary_with(None, &env_win_pathext_exe_first, TargetOs::Windows).unwrap();
    assert!(
        resolved_exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("agy.exe")),
        "expected agy.exe when .EXE precedes .CMD in PATHEXT, got {}",
        resolved_exe.display()
    );

    // 6. Explicit override pointing to self or reserved names (including mixed-case `.Exe`) is rejected
    for reserved in [&self_bin, &mixed_case_agyc, &mixed_case_companion] {
        let self_err = resolve_agy_cli_binary_with(Some(reserved), &env_path_only, TargetOs::Linux)
            .expect_err("self/reserved binary override must be rejected");
        assert!(self_err.to_string().contains("itself"));
    }

    // 7. Missing binary error is actionable
    let empty_env = CliBinaryDiscoveryEnv {
        home_dir: Some(tmp.path().join("missing-home")),
        path_env: Some(tmp.path().join("empty-bin").into_os_string()),
        self_exe: Some(self_bin),
        ..Default::default()
    };
    let missing_err = resolve_agy_cli_binary_with(
        Some(&tmp.path().join("missing-agy")),
        &empty_env,
        TargetOs::Windows,
    )
    .expect_err("missing override must fail");
    assert!(missing_err.to_string().contains("AGY_CLI_BIN"));
}

#[test]
fn has_any_configured_provider_checks_all_providers_and_day0_hint() {
    use companion_core::{
        ApiKey, AuthStore, CodexAuthMode, CodexCredentials, Config, FileAuthStore,
        GeminiCredentials, OllamaCredentials, OpenCodeGoCredentials, OpenRouterCredentials,
        SecretString,
    };

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    assert!(!has_any_configured_provider(&cfg_path, &cfg));

    // Local Ollama enabled but empty enabled_models -> still unconfigured
    cfg.providers.ollama_local.enabled = true;
    cfg.providers.ollama_local.enabled_models.clear();
    assert!(!has_any_configured_provider(&cfg_path, &cfg));

    // Local Ollama enabled with >=1 model -> configured
    cfg.providers.ollama_local.enabled_models = vec!["llama3.2".to_string()];
    assert!(has_any_configured_provider(&cfg_path, &cfg));
    cfg.providers.ollama_local.enabled = false;

    let auth = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    std::fs::create_dir_all(auth.auth_dir().unwrap()).expect("mkdir auth");

    // Gemini
    auth.save_gemini(&GeminiCredentials::new(
        ApiKey::parse_strict("AIzaSyD1234567890abcd").unwrap(),
    ))
    .unwrap();
    assert!(has_any_configured_provider(&cfg_path, &cfg));
    auth.clear_gemini().unwrap();
    assert!(!has_any_configured_provider(&cfg_path, &cfg));

    // Codex
    auth.save_codex(&CodexCredentials {
        schema_version: companion_core::AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("acc"),
        refresh_token: SecretString::new("ref"),
        id_token: None,
        account_id: "acct_12345678".to_string(),
        expires_at_ms: 1_900_000_000_000,
        plan_type: None,
        email_hint: None,
        last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        quota_binding: None,
    })
    .unwrap();
    assert!(has_any_configured_provider(&cfg_path, &cfg));
    auth.clear_codex().unwrap();

    // Ollama
    auth.save_ollama(&OllamaCredentials::parse("ol_secret_12345").unwrap())
        .unwrap();
    assert!(has_any_configured_provider(&cfg_path, &cfg));
    auth.clear_ollama().unwrap();

    // OpenRouter
    auth.save_openrouter(&OpenRouterCredentials::parse("sk-or-v1-secret-12345").unwrap())
        .unwrap();
    assert!(has_any_configured_provider(&cfg_path, &cfg));
    auth.clear_openrouter().unwrap();

    // OpenCode Go
    auth.save_opencode_go(&OpenCodeGoCredentials::parse("sk-ocgo-secret-12345").unwrap())
        .unwrap();
    assert!(has_any_configured_provider(&cfg_path, &cfg));
    auth.clear_opencode_go().unwrap();
    assert!(!has_any_configured_provider(&cfg_path, &cfg));

    // Custom Endpoints: disabled -> unconfigured, enabled -> configured with endpoint name
    cfg.providers
        .custom_endpoints
        .push(companion_core::CustomEndpointConfig {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            enabled: false,
            preset: Some("deepseek".to_string()),
            enabled_models: vec!["deepseek-chat".to_string()],
            manual_models: vec![],
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        });
    assert!(!has_any_configured_provider(&cfg_path, &cfg));
    cfg.providers.custom_endpoints[0].enabled = true;
    assert!(has_any_configured_provider(&cfg_path, &cfg));
    assert_eq!(
        super::cli::configured_provider_names(&cfg_path, &cfg),
        Some(vec!["DeepSeek".to_string()])
    );
}

#[cfg(unix)]
#[test]
fn run_launch_cli_print_env_prints_hybrid_env_and_args_with_zero_day0_hint() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let fake_agy = tmp.path().join("fake-agy");
    write_executable_stub(&fake_agy);

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let args = vec![
        std::ffi::OsString::from("--hub"),
        std::ffi::OsString::from("--project"),
        std::ffi::OsString::from("/tmp/my proj"),
    ];

    let code = run_launch_cli_inner(
        Some(4321),
        Some(cfg_path),
        Some(fake_agy.clone()),
        true,
        &args,
        &mut stdout,
        &mut stderr,
    )
    .expect("print-env succeeds");

    assert_eq!(code, std::process::ExitCode::SUCCESS);
    assert!(stderr.is_empty(), "--print-env must not emit Day-0 hint");
    let out = String::from_utf8(stdout).expect("utf8");
    assert!(out.contains("CLOUD_CODE_URL=\"http://127.0.0.1:4321\""));
    assert!(out.contains("GOOGLE_GEMINI_BASE_URL=\"http://127.0.0.1:4321\""));
    assert!(out.contains(&fake_agy.display().to_string()));
    assert!(out.contains("--hub --project '/tmp/my proj'"));
}

#[cfg(unix)]
#[test]
fn cli_proxy_daemon_command_resolves_symlink_sets_force_subcommand_and_agy_scrubs_it() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");

    // 1. Symlinked agyc -> agy-companion resolves to real agy-companion binary and sets force env.
    let real_companion = tmp.path().join("bin").join("agy-companion");
    write_executable_stub(&real_companion);
    let agyc_symlink = tmp.path().join("local-bin").join("agyc");
    std::fs::create_dir_all(agyc_symlink.parent().unwrap()).expect("mkdir local-bin");
    std::os::unix::fs::symlink(&real_companion, &agyc_symlink).expect("symlink agyc");

    assert_eq!(
        resolve_companion_daemon_binary(&agyc_symlink),
        std::fs::canonicalize(&real_companion).unwrap()
    );
    let daemon_cmd = build_detached_proxy_daemon_command(
        &agyc_symlink,
        &cfg_path,
        DetachedDaemonOptions {
            port: 24141,
            idle_shutdown_secs: 1800,
            watch_pid: Some(4242),
            replace_stale: false,
        },
    );
    assert_eq!(
        daemon_cmd.get_program(),
        std::fs::canonicalize(&real_companion).unwrap().as_os_str()
    );
    let daemon_envs: std::collections::HashMap<&OsStr, Option<&OsStr>> =
        daemon_cmd.get_envs().collect();
    assert_eq!(
        daemon_envs.get(OsStr::new(AGY_COMPANION_FORCE_SUBCOMMAND_ENV)),
        Some(&Some(OsStr::new("1")))
    );

    // 2. Hardlinked/copied agyc without canonical target falls back to sibling agy-companion, or
    // retains AGY_COMPANION_FORCE_SUBCOMMAND=1 when standalone.
    let hardlink_dir = tmp.path().join("hardlink");
    let standalone_agyc = hardlink_dir.join("agyc");
    write_executable_stub(&standalone_agyc);
    assert_eq!(
        resolve_companion_daemon_binary(&standalone_agyc),
        standalone_agyc
    );
    let standalone_cmd = build_detached_proxy_daemon_command(
        &standalone_agyc,
        &cfg_path,
        DetachedDaemonOptions {
            port: 24141,
            idle_shutdown_secs: 1800,
            watch_pid: None,
            replace_stale: false,
        },
    );
    let standalone_envs: std::collections::HashMap<&OsStr, Option<&OsStr>> =
        standalone_cmd.get_envs().collect();
    assert_eq!(
        standalone_envs.get(OsStr::new(AGY_COMPANION_FORCE_SUBCOMMAND_ENV)),
        Some(&Some(OsStr::new("1")))
    );

    let sibling_companion = hardlink_dir.join("agy-companion");
    write_executable_stub(&sibling_companion);
    assert_eq!(
        resolve_companion_daemon_binary(&standalone_agyc),
        sibling_companion
    );

    // 3. Spawned/exec'd `agy` always scrubs AGY_COMPANION_FORCE_SUBCOMMAND (both Skip and Hybrid).
    let skip_cmd = build_agy_command(Path::new("/usr/bin/agy"), &[], None);
    let skip_envs: std::collections::HashMap<&OsStr, Option<&OsStr>> =
        skip_cmd.get_envs().collect();
    assert_eq!(
        skip_envs.get(OsStr::new(AGY_COMPANION_FORCE_SUBCOMMAND_ENV)),
        Some(&None)
    );
    let hybrid_env = build_hybrid_launch_env(24141, &LaunchEnvSnapshot::default());
    let hybrid_cmd = build_agy_command(Path::new("/usr/bin/agy"), &[], Some(&hybrid_env));
    let hybrid_envs: std::collections::HashMap<&OsStr, Option<&OsStr>> =
        hybrid_cmd.get_envs().collect();
    assert_eq!(
        hybrid_envs.get(OsStr::new(AGY_COMPANION_FORCE_SUBCOMMAND_ENV)),
        Some(&None)
    );
}

#[test]
fn format_hub_startup_banner_renders_plain_and_colored_variants() {
    let plain =
        super::cli::format_hub_startup_banner("1.2.3", 24141, Some(&["Gemini", "Codex"]), false);
    assert!(plain.contains("Antigravity Companion v1.2.3"));
    assert!(plain.contains("http://127.0.0.1:24141 (Gemini, Codex)"));
    assert!(plain.contains("Run `agy-companion ui` to configure models and providers."));
    assert!(!plain.contains("\x1b["));

    let plain_day0 = super::cli::format_hub_startup_banner("1.2.3", 24141, Some(&[]), false);
    assert!(plain_day0.contains("http://127.0.0.1:24141 (no providers configured yet)"));
    assert!(!plain_day0.contains("\x1b["));

    let colored =
        super::cli::format_hub_startup_banner("1.2.3", 24141, Some(&["OpenRouter"]), true);
    assert!(colored.contains("\x1b[1;36mAntigravity Companion\x1b[0m"));
    assert!(colored.contains("\x1b[32mOpenRouter\x1b[0m"));
    assert!(colored.contains("\x1b[1;36m`agy-companion ui`\x1b[0m"));

    let colored_day0 = super::cli::format_hub_startup_banner("1.2.3", 24141, Some(&[]), true);
    assert!(colored_day0.contains("\x1b[33mno providers configured yet\x1b[0m"));

    let unknown = super::cli::format_hub_startup_banner("1.2.3", 24141, None, false);
    assert!(unknown.contains("Proxy:      http://127.0.0.1:24141\n"));
}

#[test]
fn configured_provider_names_reports_empty_for_day0_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let usage_dir = tmp.path().join("usage");
    std::fs::create_dir_all(&usage_dir).unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::json!({ "usage_dir": usage_dir }).to_string(),
    )
    .unwrap();

    let cfg: companion_core::Config =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        super::cli::configured_provider_names(&cfg_path, &cfg),
        Some(vec![])
    );
    assert!(!super::cli::has_any_configured_provider(&cfg_path, &cfg));
}
