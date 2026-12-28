use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use companion_providers::LoopbackProxyClient;
use companion_providers::probe_client::WatchClientKind;

use crate::daemon::{
    DEFAULT_IDLE_SHUTDOWN_SECS, DetachedDaemonOptions, PROXY_PID_FILENAME, WaitHealthyOptions,
    WaitHealthyOutcome, read_proxy_pid, register_watch_pid_with_retry, resolve_runtime_data_dir,
    spawn_detached_proxy_daemon_configured, wait_for_daemon_healthy,
};
use crate::{CliError, load_config_checked, resolve_cli_config_path};

pub const HOOK_ENV_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
pub const HOOK_ENV_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
#[cfg(debug_assertions)]
pub const HOOK_ENV_WAIT_PROBE_TIMEOUT: Duration = Duration::from_millis(1000);
#[cfg(not(debug_assertions))]
pub const HOOK_ENV_WAIT_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(all(not(windows), debug_assertions))]
pub const HOOK_ENV_STARTUP_TIMEOUT: Duration = Duration::from_millis(5000);
#[cfg(all(not(windows), not(debug_assertions)))]
pub const HOOK_ENV_STARTUP_TIMEOUT: Duration = Duration::from_millis(2000);
#[cfg(all(windows, debug_assertions))]
pub const HOOK_ENV_STARTUP_TIMEOUT: Duration = Duration::from_millis(12000);
#[cfg(all(windows, not(debug_assertions)))]
pub const HOOK_ENV_STARTUP_TIMEOUT: Duration = Duration::from_millis(5000);
pub const HOOK_ENV_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Default)]
pub struct HookEnvOptions {
    pub ensure_running: bool,
    pub print_port: bool,
    pub port_override: Option<u16>,
    pub config_override: Option<PathBuf>,
    pub plugins_dir_override: Option<PathBuf>,
}

/// Fail-open login-shell hook helper: checks plugin installation, probes `/health`,
/// optionally spawns the detached Managed On-Demand Daemon, and prints ONLY `<port>\n`
/// to `out` when healthy and `--print-port` is set. Always returns cleanly so the CLI
/// exits `0` and never breaks a user's login shell.
pub async fn run_hook_env<W: Write, E: Write>(opts: HookEnvOptions, out: &mut W, err_out: &mut E) {
    match try_hook_env(&opts).await {
        Ok(Some(port)) => {
            if opts.print_port {
                let _ = writeln!(out, "{port}");
            }
        }
        Ok(None) => {}
        Err(reason) => {
            let _ = writeln!(err_out, "hook-env: {reason}");
        }
    }
}

async fn try_hook_env(opts: &HookEnvOptions) -> Result<Option<u16>, String> {
    let resolving_desktop_pid =
        if std::env::var("ANTIGRAVITY_RESOLVING_ENVIRONMENT").as_deref() == Ok("1") {
            tokio::task::spawn_blocking(crate::process::find_antigravity_ancestor_pid)
                .await
                .ok()
                .flatten()
        } else {
            None
        };
    try_hook_env_with_watch_pid(opts, resolving_desktop_pid).await
}

async fn try_hook_env_with_watch_pid(
    opts: &HookEnvOptions,
    watch_pid: Option<u32>,
) -> Result<Option<u16>, String> {
    if opts.port_override == Some(0) {
        return Err(CliError::InvalidPort(0).to_string());
    }

    let plugins_dir = match opts.plugins_dir_override.as_deref() {
        Some(dir) => {
            companion_core::validate_path(dir).map_err(|e| e.to_string())?;
            dir.to_path_buf()
        }
        None => companion_core::default_plugins_dir().map_err(|e| e.to_string())?,
    };

    let plugin_json = plugins_dir.join("agy-companion").join("plugin.json");
    // Use fs::metadata so legacy/manual plugin directory symlinks (`~/.gemini/config/plugins/agy-companion -> ./plugin`)
    // work transparently while missing/dangling symlinks, dirs, and FIFOs return false without blocking.
    if !fs::metadata(&plugin_json).is_ok_and(|meta| meta.is_file()) {
        return Err(format!(
            "plugin not installed at '{}'; skipping",
            plugin_json.display()
        ));
    }

    let config_path =
        resolve_cli_config_path(opts.config_override.as_deref()).map_err(|e| e.to_string())?;
    let mut config = load_config_checked(&config_path).map_err(|e| e.to_string())?;
    if let Some(port) = opts.port_override {
        config.proxy.port =
            std::num::NonZeroU16::new(port).ok_or_else(|| CliError::InvalidPort(0).to_string())?;
    }
    config.validate().map_err(|e| e.to_string())?;
    let port = config.proxy.port.get();
    let runtime_pid_path = resolve_runtime_data_dir(&config)
        .ok()
        .map(|dir| dir.join(PROXY_PID_FILENAME));

    let probe = LoopbackProxyClient::new(HOOK_ENV_WAIT_PROBE_TIMEOUT, HOOK_ENV_CONNECT_TIMEOUT)
        .map_err(|e| e.to_string())?;

    if probe
        .probe_healthy_companion(port, Some(HOOK_ENV_PROBE_TIMEOUT))
        .await
        .is_some()
    {
        if let (Some(pid), Some(pid_path)) = (watch_pid, runtime_pid_path.as_ref()) {
            let _ = register_watch_pid_with_retry(
                &probe,
                pid_path,
                port,
                pid,
                WatchClientKind::Desktop,
            )
            .await;
        }
        return Ok(Some(port));
    }

    if !opts.ensure_running {
        return Ok(None);
    }

    let mut child = spawn_detached_proxy_daemon_configured(
        &config_path,
        DetachedDaemonOptions {
            port,
            idle_shutdown_secs: DEFAULT_IDLE_SHUTDOWN_SECS,
            watch_pid,
            replace_stale: false,
        },
    )
    .map_err(|e| e.to_string())?;

    match wait_for_daemon_healthy(
        &probe,
        &mut child,
        WaitHealthyOptions {
            port,
            total_timeout: HOOK_ENV_STARTUP_TIMEOUT,
            poll_interval: HOOK_ENV_POLL_INTERVAL,
            probe_timeout: HOOK_ENV_WAIT_PROBE_TIMEOUT,
            expected_version: None,
        },
    )
    .await
    {
        WaitHealthyOutcome::Ready(_) => {
            if let (Some(pid), Some(pid_path)) = (watch_pid, runtime_pid_path.as_ref()) {
                let child_won_bind = matches!(
                    read_proxy_pid(pid_path),
                    Ok(Some(info)) if info.pid == child.id()
                );
                if !child_won_bind {
                    let _ = register_watch_pid_with_retry(
                        &probe,
                        pid_path,
                        port,
                        pid,
                        WatchClientKind::Desktop,
                    )
                    .await;
                }
            }
            Ok(Some(port))
        }
        WaitHealthyOutcome::ExitedEarly { .. } => Err(format!(
            "detached proxy daemon exited before becoming healthy on 127.0.0.1:{port}"
        )),
        WaitHealthyOutcome::TimedOut { .. } => Err(format!(
            "timed out waiting for agy-companion proxy on 127.0.0.1:{port}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use axum::http::StatusCode;
    use axum::routing::get;
    #[cfg(unix)]
    use companion_proxy::HealthResponse;
    use tempfile::TempDir;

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

    fn setup_plugin_dir(tmp: &TempDir) -> PathBuf {
        let plugins_dir = tmp.path().join("plugins");
        let plugin_root = plugins_dir.join("agy-companion");
        fs::create_dir_all(&plugin_root).unwrap();
        fs::write(
            plugin_root.join("plugin.json"),
            r#"{"name":"agy-companion"}"#,
        )
        .unwrap();
        plugins_dir
    }

    #[tokio::test]
    async fn hook_env_skips_cleanly_when_plugin_json_is_missing() {
        let tmp = TempDir::new().unwrap();
        let empty_plugins = tmp.path().join("plugins");
        fs::create_dir_all(&empty_plugins).unwrap();

        let mut out = Vec::new();
        let mut err = Vec::new();
        run_hook_env(
            HookEnvOptions {
                ensure_running: false,
                print_port: true,
                port_override: Some(4141),
                config_override: Some(tmp.path().join("config.json")),
                plugins_dir_override: Some(empty_plugins),
            },
            &mut out,
            &mut err,
        )
        .await;

        assert!(out.is_empty(), "stdout must stay empty when plugin missing");
        let err_text = String::from_utf8(err).unwrap();
        assert!(err_text.contains("plugin not installed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hook_env_supports_dev_symlink_plugin_dir_and_honors_print_port_flag() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let real_plugin = tmp.path().join("repo-plugin");
        fs::create_dir_all(&real_plugin).unwrap();
        fs::write(
            real_plugin.join("plugin.json"),
            r#"{"name":"agy-companion"}"#,
        )
        .unwrap();
        let plugins_dir = tmp.path().join("plugins");
        fs::create_dir_all(&plugins_dir).unwrap();
        symlink(&real_plugin, plugins_dir.join("agy-companion")).unwrap();

        let router = axum::Router::new().route(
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
        let (port, handle) = spawn_mock_router(router).await;

        // With --print-port
        let mut out = Vec::new();
        let mut err = Vec::new();
        run_hook_env(
            HookEnvOptions {
                ensure_running: false,
                print_port: true,
                port_override: Some(port),
                config_override: Some(tmp.path().join("config.json")),
                plugins_dir_override: Some(plugins_dir.clone()),
            },
            &mut out,
            &mut err,
        )
        .await;
        assert_eq!(String::from_utf8(out).unwrap(), format!("{port}\n"));
        assert!(
            err.is_empty(),
            "unexpected stderr: {}",
            String::from_utf8_lossy(&err)
        );

        // Without --print-port -> 0 bytes stdout
        let mut out_silent = Vec::new();
        let mut err_silent = Vec::new();
        run_hook_env(
            HookEnvOptions {
                ensure_running: false,
                print_port: false,
                port_override: Some(port),
                config_override: Some(tmp.path().join("config.json")),
                plugins_dir_override: Some(plugins_dir),
            },
            &mut out_silent,
            &mut err_silent,
        )
        .await;
        assert!(out_silent.is_empty());
        assert!(err_silent.is_empty());

        handle.abort();
    }

    #[tokio::test]
    async fn hook_env_rejects_traversal_and_corrupt_config_without_leaking_secret() {
        let tmp = TempDir::new().unwrap();
        let plugins_dir = setup_plugin_dir(&tmp);

        // Traversal --plugins-dir
        let mut out = Vec::new();
        let mut err = Vec::new();
        run_hook_env(
            HookEnvOptions {
                ensure_running: false,
                print_port: true,
                port_override: Some(4141),
                config_override: Some(tmp.path().join("config.json")),
                plugins_dir_override: Some(PathBuf::from("/tmp/../escape")),
            },
            &mut out,
            &mut err,
        )
        .await;
        assert!(out.is_empty());
        assert!(!err.is_empty());

        // Corrupt config containing a synthetic secret must never echo secret to stderr
        let secret = "super-secret-value-never-log";
        let bad_cfg = tmp.path().join("bad-config.json");
        fs::write(
            &bad_cfg,
            format!(r#"{{"providers":{{"gemini":{{"api_key":"{secret}"}}}},"#),
        )
        .unwrap();
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        run_hook_env(
            HookEnvOptions {
                ensure_running: false,
                print_port: true,
                port_override: None,
                config_override: Some(bad_cfg),
                plugins_dir_override: Some(plugins_dir),
            },
            &mut out2,
            &mut err2,
        )
        .await;
        assert!(out2.is_empty());
        let err_str = String::from_utf8(err2).unwrap();
        assert!(!err_str.is_empty());
        assert!(!err_str.contains(secret));
    }

    #[tokio::test]
    async fn hook_env_fails_open_on_slow_or_non_companion_health_endpoint() {
        let tmp = TempDir::new().unwrap();
        let plugins_dir = setup_plugin_dir(&tmp);

        // Slow /health (> 250ms) without --ensure-running
        let slow_router = axum::Router::new().route(
            "/health",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                StatusCode::OK
            }),
        );
        let (slow_port, slow_handle) = spawn_mock_router(slow_router).await;
        let started = Instant::now();
        let mut out = Vec::new();
        let mut err = Vec::new();
        run_hook_env(
            HookEnvOptions {
                ensure_running: false,
                print_port: true,
                port_override: Some(slow_port),
                config_override: Some(tmp.path().join("config.json")),
                plugins_dir_override: Some(plugins_dir.clone()),
            },
            &mut out,
            &mut err,
        )
        .await;
        assert!(out.is_empty());
        assert!(started.elapsed() < Duration::from_millis(800));
        slow_handle.abort();

        // Non-companion server returning 404
        let foreign_router =
            axum::Router::new().route("/health", get(|| async { StatusCode::NOT_FOUND }));
        let (foreign_port, foreign_handle) = spawn_mock_router(foreign_router).await;
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        run_hook_env(
            HookEnvOptions {
                ensure_running: false,
                print_port: true,
                port_override: Some(foreign_port),
                config_override: Some(tmp.path().join("config.json")),
                plugins_dir_override: Some(plugins_dir),
            },
            &mut out2,
            &mut err2,
        )
        .await;
        assert!(out2.is_empty());
        foreign_handle.abort();
    }

    #[test]
    fn hook_env_timeout_budget_splits_warm_probe_and_startup_timeouts() {
        assert_eq!(HOOK_ENV_CONNECT_TIMEOUT, Duration::from_millis(150));
        assert!(HOOK_ENV_PROBE_TIMEOUT <= Duration::from_millis(500));
        assert!(HOOK_ENV_WAIT_PROBE_TIMEOUT >= HOOK_ENV_PROBE_TIMEOUT);
        assert!(HOOK_ENV_STARTUP_TIMEOUT > HOOK_ENV_WAIT_PROBE_TIMEOUT);

        if cfg!(debug_assertions) {
            assert_eq!(HOOK_ENV_WAIT_PROBE_TIMEOUT, Duration::from_millis(1000));
            if cfg!(windows) {
                assert_eq!(HOOK_ENV_STARTUP_TIMEOUT, Duration::from_millis(12000));
            } else {
                assert_eq!(HOOK_ENV_STARTUP_TIMEOUT, Duration::from_millis(5000));
            }
        } else {
            assert_eq!(HOOK_ENV_WAIT_PROBE_TIMEOUT, Duration::from_millis(500));
            if cfg!(windows) {
                assert_eq!(HOOK_ENV_STARTUP_TIMEOUT, Duration::from_millis(5000));
            } else {
                assert_eq!(HOOK_ENV_STARTUP_TIMEOUT, Duration::from_millis(2000));
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hook_env_registers_watch_pid_when_proxy_is_already_healthy() {
        use std::sync::{Arc, Mutex};

        use axum::http::HeaderMap;
        use axum::routing::post;
        use companion_providers::probe_client::{
            PROXY_CONTROL_TOKEN_HEADER, WatchPidRequest, WatchPidResponse,
        };
        use companion_proxy::HealthResponse;

        let tmp = TempDir::new().unwrap();
        let plugins_dir = setup_plugin_dir(&tmp);
        let usage_dir = tmp.path().join("usage");
        fs::create_dir_all(&usage_dir).unwrap();
        let cfg_path = tmp.path().join("config.json");
        fs::write(
            &cfg_path,
            serde_json::json!({ "usage_dir": usage_dir }).to_string(),
        )
        .unwrap();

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

        let tok = crate::daemon::generate_control_token().unwrap();
        let expected_tok = tok.expose().to_string();
        let pid_path = tmp.path().join(PROXY_PID_FILENAME);
        let _pid_guard = crate::daemon::write_proxy_pid(
            &pid_path,
            &crate::daemon::ProxyPidInfo::for_current_process(port).with_control_token(tok),
        )
        .unwrap();

        let self_pid = std::process::id();
        let got = try_hook_env_with_watch_pid(
            &HookEnvOptions {
                ensure_running: true,
                print_port: true,
                port_override: Some(port),
                config_override: Some(cfg_path),
                plugins_dir_override: Some(plugins_dir),
            },
            Some(self_pid),
        )
        .await
        .expect("try_hook_env_with_watch_pid");
        assert_eq!(got, Some(port));

        let (seen_tok, seen_req) = recorded
            .lock()
            .unwrap()
            .clone()
            .expect("watch-pid must be registered");
        assert_eq!(seen_tok, expected_tok);
        assert_eq!(seen_req.pid, self_pid);
        assert_eq!(seen_req.kind, Some(WatchClientKind::Desktop));
        assert!(seen_req.start_token.is_some());
        handle.abort();
    }
}
