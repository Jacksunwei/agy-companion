use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use companion_providers::{DEFAULT_PROBE_TIMEOUT, LoopbackProxyClient};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::daemon::{
    DEFAULT_IDLE_SHUTDOWN_SECS, DetachedDaemonOptions, WaitHealthyOptions, WaitHealthyOutcome,
    resolve_runtime_data_dir, spawn_detached_proxy_daemon_configured, wait_for_daemon_healthy,
};
use crate::launch::{AGY_COMPANION_FORCE_SUBCOMMAND_ENV, resolve_companion_daemon_binary};
use crate::sidecar_ui::bind_and_spawn_standalone_ui;
use crate::{CliError, load_config_checked, resolve_cli_config_path};

pub const UI_NO_BROWSER_ENV: &str = "AGY_COMPANION_UI_NO_BROWSER";
const DETACH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HANDSHAKE_LINE_BYTES: usize = 512;
const PROXY_START_TIMEOUT: Duration = Duration::from_secs(5);
const PROXY_START_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiCommandOptions {
    pub port: Option<u16>,
    pub config: Option<PathBuf>,
    pub no_open: bool,
    pub no_start_proxy: bool,
    pub detach: bool,
    pub idle_shutdown_secs: Option<u64>,
    pub internal_detach_child: bool,
}

pub(crate) fn is_ssh_session_from<F>(mut get_env: F) -> bool
where
    F: FnMut(&str) -> Option<OsString>,
{
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|key| get_env(key).is_some_and(|val| !val.to_string_lossy().trim().is_empty()))
}

fn is_ssh_session() -> bool {
    is_ssh_session_from(|k| std::env::var_os(k))
}

pub(crate) fn browser_disabled_by_env_from<F>(mut get_env: F) -> bool
where
    F: FnMut(&str) -> Option<OsString>,
{
    get_env(UI_NO_BROWSER_ENV).is_some_and(|val| {
        let s = val.to_string_lossy();
        let trimmed = s.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
    })
}

fn browser_disabled_by_env() -> bool {
    browser_disabled_by_env_from(|k| std::env::var_os(k))
}

pub(crate) fn format_ui_access_output(port: u16, code: &str, remote_guidance: bool) -> String {
    if remote_guidance {
        format!(
            "Remote / headless access: forward the loopback port over SSH from your local machine:\n  ssh -L {port}:127.0.0.1:{port} <user>@<host>\nThen open:\n  http://127.0.0.1:{port}/?code={code}\n"
        )
    } else {
        format!("Antigravity Companion UI listening at http://127.0.0.1:{port}/?code={code}\n")
    }
}

pub(crate) fn parse_detach_handshake_line(line: &str) -> Result<(u16, String), CliError> {
    let trimmed = line.trim();
    let Some((port_raw, code_raw)) = trimmed.split_once(' ') else {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "detached UI child emitted malformed startup handshake",
        )));
    };
    let port: u16 = port_raw
        .trim()
        .parse()
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| {
            CliError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "detached UI child emitted invalid port",
            ))
        })?;
    let code = code_raw.trim();
    if code.is_empty() || code.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "detached UI child emitted invalid bootstrap code",
        )));
    }
    Ok((port, code.to_string()))
}

pub(crate) fn absolutize_config_path_with(
    config_path: &Path,
    cwd: &Path,
) -> Result<PathBuf, CliError> {
    companion_core::validate_path(config_path)?;
    let abs = if config_path.is_absolute() {
        companion_core::fs_safe::normalize_path(config_path)
    } else {
        companion_core::fs_safe::normalize_path(&cwd.join(config_path))
    };
    companion_core::validate_path(&abs)?;
    Ok(abs)
}

fn absolutize_config_path(config_path: &Path) -> Result<PathBuf, CliError> {
    if config_path.is_absolute() {
        return absolutize_config_path_with(config_path, config_path);
    }
    let cwd = std::env::current_dir()?;
    absolutize_config_path_with(config_path, &cwd)
}

pub(crate) fn build_detach_child_command(
    exe: &Path,
    abs_config_path: &Path,
    opts: &UiCommandOptions,
    effective_idle_secs: u64,
) -> std::process::Command {
    let resolved_exe = resolve_companion_daemon_binary(exe);
    let mut cmd = std::process::Command::new(&resolved_exe);
    cmd.arg("ui")
        .arg("--internal-detach-child")
        .arg("--idle-shutdown-secs")
        .arg(effective_idle_secs.to_string());
    if let Some(port) = opts.port {
        cmd.arg("--port").arg(port.to_string());
    }
    if opts.config.is_some() {
        cmd.arg("--config").arg(abs_config_path);
    }
    if opts.no_open {
        cmd.arg("--no-open");
    }
    if opts.no_start_proxy {
        cmd.arg("--no-start-proxy");
    }

    cmd.env(AGY_COMPANION_FORCE_SUBCOMMAND_ENV, "1");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let working_dir = abs_config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(PathBuf::from)
        .or_else(|| companion_core::fs_safe::default_home_dir().filter(|p| p.is_dir()))
        .unwrap_or_else(std::env::temp_dir);
    cmd.current_dir(working_dir);

    cmd.env_remove("CLOUD_CODE_URL")
        .env_remove("GOOGLE_GEMINI_BASE_URL")
        .env_remove("AGY_COMPANION_HOOK_ACTIVE")
        .env_remove(companion_core::integration::PARENT_HYBRID_ACTIVE_ENV)
        .env_remove("AGY_COMPANION_INJECTED_URL")
        .env_remove("JETSKI_MCP_ENV_RESTORE_PREFIX")
        .env_remove("JETSKI_MCP_ENV_RESTORE_VARS")
        .env_remove(crate::sidecar_ui::SIDECAR_WEB_PORT_ENV)
        .env_remove(crate::sidecar_ui::SIDECAR_UI_TOKEN_ENV)
        .env_remove(companion_providers::ANTIGRAVITY_LS_ADDRESS_ENV_VAR)
        .env_remove(companion_providers::ANTIGRAVITY_CSRF_TOKEN_ENV_VAR)
        .env_remove(crate::plugin_upgrade::PLUGIN_DIR_ENV);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    cmd
}

fn open_browser_url(url: &str) {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Err(err) = cmd.spawn() {
        tracing::warn!(error = %err, "failed to launch browser for UI URL");
    }
}

async fn ensure_proxy_running_for_ui(config_path: &Path, proxy_port: u16, quiet_stderr: bool) {
    let Ok(probe) = LoopbackProxyClient::with_default_timeouts() else {
        return;
    };
    if probe
        .probe_healthy_companion(proxy_port, None)
        .await
        .is_some()
    {
        return;
    }

    let mut serve_child = match spawn_detached_proxy_daemon_configured(
        config_path,
        DetachedDaemonOptions {
            port: proxy_port,
            idle_shutdown_secs: DEFAULT_IDLE_SHUTDOWN_SECS,
            watch_pid: None,
            replace_stale: false,
        },
    ) {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!(
                error = %err,
                port = proxy_port,
                "failed to start local proxy daemon; continuing standalone UI startup"
            );
            if !quiet_stderr {
                eprintln!(
                    "warning: failed to start local proxy on 127.0.0.1:{proxy_port} ({err}); UI will open anyway"
                );
            }
            return;
        }
    };

    match wait_for_daemon_healthy(
        &probe,
        &mut serve_child,
        WaitHealthyOptions {
            port: proxy_port,
            total_timeout: PROXY_START_TIMEOUT,
            poll_interval: PROXY_START_POLL_INTERVAL,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
            expected_version: None,
        },
    )
    .await
    {
        WaitHealthyOutcome::Ready(_) => {}
        WaitHealthyOutcome::ExitedEarly { status, .. } => {
            tracing::warn!(
                %status,
                port = proxy_port,
                "local proxy daemon exited early; continuing standalone UI startup"
            );
            if !quiet_stderr {
                eprintln!(
                    "warning: local proxy exited early ({status}) on 127.0.0.1:{proxy_port}; UI will open anyway"
                );
            }
        }
        WaitHealthyOutcome::TimedOut { .. } => {
            tracing::warn!(
                port = proxy_port,
                "timed out waiting for local proxy daemon; continuing standalone UI startup"
            );
            if !quiet_stderr {
                eprintln!(
                    "warning: timed out waiting for local proxy on 127.0.0.1:{proxy_port}; UI will open anyway"
                );
            }
        }
    }
}

async fn run_detach_parent(
    opts: &UiCommandOptions,
    config_path: &Path,
    remote_guidance: bool,
) -> Result<(), CliError> {
    let exe = std::env::current_exe()?;
    let effective_idle_secs = opts
        .idle_shutdown_secs
        .unwrap_or(DEFAULT_IDLE_SHUTDOWN_SECS);
    let std_cmd = build_detach_child_command(&exe, config_path, opts, effective_idle_secs);
    let mut tokio_cmd = tokio::process::Command::from(std_cmd);
    let mut child = tokio_cmd.spawn()?;

    let stdout = child.stdout.take().ok_or_else(|| {
        CliError::Io(std::io::Error::other(
            "detached UI child stdout pipe unavailable",
        ))
    })?;

    let mut reader = BufReader::new(stdout);
    let mut raw_buf = Vec::with_capacity(128);
    let read_res = tokio::time::timeout(DETACH_HANDSHAKE_TIMEOUT, async {
        loop {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                break;
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                let take = (pos + 1).min(MAX_HANDSHAKE_LINE_BYTES.saturating_sub(raw_buf.len()));
                raw_buf.extend_from_slice(&available[..take]);
                reader.consume(pos + 1);
                break;
            }
            let take = available
                .len()
                .min(MAX_HANDSHAKE_LINE_BYTES.saturating_sub(raw_buf.len()));
            raw_buf.extend_from_slice(&available[..take]);
            let consumed = available.len();
            reader.consume(consumed);
            if raw_buf.len() >= MAX_HANDSHAKE_LINE_BYTES {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    })
    .await;

    // Close the pipe cleanly before checking status / printing / opening browser.
    drop(reader);

    match read_res {
        Err(_) => {
            let _ = child.start_kill();
            return Err(CliError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for detached UI server to bind",
            )));
        }
        Ok(Err(err)) => {
            let _ = child.start_kill();
            return Err(CliError::Io(err));
        }
        Ok(Ok(())) => {}
    }

    if raw_buf.is_empty() {
        let status = child.wait().await?;
        return Err(CliError::Io(std::io::Error::other(format!(
            "detached UI server exited early ({status}) before binding"
        ))));
    }

    let line = String::from_utf8(raw_buf).map_err(|_| {
        CliError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "detached UI child emitted non-UTF-8 handshake",
        ))
    })?;
    let (port, code) = parse_detach_handshake_line(&line)?;

    let rendered = format_ui_access_output(port, &code, remote_guidance);
    {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(rendered.as_bytes())?;
        stdout.flush()?;
    }

    if !remote_guidance && !browser_disabled_by_env() {
        open_browser_url(&format!("http://127.0.0.1:{port}/?code={code}"));
    }

    Ok(())
}

async fn ui_shutdown_signal(allow_sighup: bool) {
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let mut sighup = if allow_sighup {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok()
    } else {
        None
    };
    #[cfg(not(unix))]
    let _ = allow_sighup;

    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Some(ref mut stream) = sigterm {
            let _ = stream.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    #[cfg(unix)]
    let hangup = async {
        if let Some(ref mut stream) = sighup {
            let _ = stream.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let hangup = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
        _ = hangup => {}
    }
}

pub async fn run_ui(opts: UiCommandOptions) -> Result<(), CliError> {
    if opts.port == Some(0) {
        return Err(CliError::InvalidPort(0));
    }

    let config_path = absolutize_config_path(&resolve_cli_config_path(opts.config.as_deref())?)?;
    let config = load_config_checked(&config_path)?;
    config.validate()?;
    crate::precheck_existing_auth_dir(&config_path)?;
    // Validate runtime data directory path up front so UpdateManager never fails silently later.
    let _ = resolve_runtime_data_dir(&config);

    let is_ssh = is_ssh_session();
    let remote_guidance = opts.no_open || is_ssh;

    if opts.detach && !opts.internal_detach_child {
        return run_detach_parent(&opts, &config_path, remote_guidance).await;
    }

    let effective_idle_secs = opts
        .idle_shutdown_secs
        .unwrap_or(if opts.internal_detach_child {
            DEFAULT_IDLE_SHUTDOWN_SECS
        } else {
            0
        });

    // Bind the UI listener before probing or starting the proxy so a busy --port
    // fails fast without waiting on or spuriously spawning the proxy daemon.
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let spawned = bind_and_spawn_standalone_ui(
        config_path.clone(),
        opts.port.unwrap_or(0),
        remote_guidance,
        async move {
            let _ = shutdown_rx.wait_for(|&stopped| stopped).await;
        },
    )
    .await?;

    if !opts.no_start_proxy {
        ensure_proxy_running_for_ui(
            &config_path,
            config.proxy.port.get(),
            opts.internal_detach_child,
        )
        .await;
    }

    let port = spawned.addr.port();
    if opts.internal_detach_child {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{port} {}", spawned.code)?;
        stdout.flush()?;
    } else {
        let rendered = format_ui_access_output(port, &spawned.code, remote_guidance);
        {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(rendered.as_bytes())?;
            stdout.flush()?;
        }
        if !remote_guidance && !browser_disabled_by_env() {
            open_browser_url(&format!("http://127.0.0.1:{port}/?code={}", spawned.code));
        }
    }

    let idle_timeout = (effective_idle_secs > 0).then(|| Duration::from_secs(effective_idle_secs));
    let activity = spawned.activity.clone();
    let idle_fut = async move {
        match idle_timeout {
            None => std::future::pending::<()>().await,
            Some(timeout) => {
                let poll_interval =
                    (timeout / 40).clamp(Duration::from_millis(25), Duration::from_secs(1));
                loop {
                    if activity.in_flight_count() == 0 && activity.idle_duration() >= timeout {
                        tracing::info!(
                            idle_secs = timeout.as_secs(),
                            "standalone UI idle timeout reached; shutting down"
                        );
                        return;
                    }
                    tokio::time::sleep(poll_interval).await;
                }
            }
        }
    };

    tokio::select! {
        _ = ui_shutdown_signal(!opts.internal_detach_child) => {}
        _ = idle_fut => {}
    }

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), spawned.handle).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_session_detection_checks_standard_ssh_env_vars() {
        assert!(!is_ssh_session_from(|_| None));
        assert!(!is_ssh_session_from(|_| Some(OsString::from("   "))));
        for var in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
            assert!(
                is_ssh_session_from(|k| (k == var).then(|| OsString::from("1"))),
                "expected SSH detected for {var}"
            );
        }
    }

    #[test]
    fn format_ui_access_output_formats_exact_ssh_guidance_and_local_url() {
        let guidance = format_ui_access_output(45123, "abc123", true);
        assert_eq!(
            guidance,
            "Remote / headless access: forward the loopback port over SSH from your local machine:\n  ssh -L 45123:127.0.0.1:45123 <user>@<host>\nThen open:\n  http://127.0.0.1:45123/?code=abc123\n"
        );

        let local = format_ui_access_output(45123, "abc123", false);
        assert_eq!(
            local,
            "Antigravity Companion UI listening at http://127.0.0.1:45123/?code=abc123\n"
        );
    }

    #[test]
    fn parse_detach_handshake_line_validates_port_and_code() {
        assert_eq!(
            parse_detach_handshake_line("41234 deadbeef01\n").expect("valid handshake"),
            (41234, "deadbeef01".to_string())
        );
        assert!(parse_detach_handshake_line("").is_err());
        assert!(parse_detach_handshake_line("0 deadbeef").is_err());
        assert!(parse_detach_handshake_line("70000 deadbeef").is_err());
        assert!(parse_detach_handshake_line("41234 ").is_err());
        assert!(parse_detach_handshake_line("41234 bad code").is_err());
    }

    #[test]
    fn browser_disabled_by_env_accepts_1_and_true() {
        assert!(!browser_disabled_by_env_from(|_| None));
        assert!(!browser_disabled_by_env_from(|_| Some(OsString::from("0"))));
        assert!(browser_disabled_by_env_from(|k| {
            (k == UI_NO_BROWSER_ENV).then(|| OsString::from("1"))
        }));
        assert!(browser_disabled_by_env_from(|k| {
            (k == UI_NO_BROWSER_ENV).then(|| OsString::from("TRUE"))
        }));
    }

    #[test]
    fn absolutize_config_path_resolves_relative_paths_and_rejects_traversal() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let rel = Path::new("./relsub/config.json");
        let abs = absolutize_config_path_with(rel, tmp.path()).expect("absolutize relative");
        assert!(abs.is_absolute(), "expected absolute path: {abs:?}");
        assert_eq!(abs, tmp.path().join("relsub").join("config.json"));

        let bare = absolutize_config_path_with(Path::new("config.json"), tmp.path())
            .expect("absolutize bare");
        assert_eq!(bare, tmp.path().join("config.json"));

        let already_abs = tmp.path().join("sub").join(".").join("config.json");
        assert_eq!(
            absolutize_config_path_with(&already_abs, Path::new("/other")).expect("already abs"),
            tmp.path().join("sub").join("config.json")
        );

        assert!(absolutize_config_path_with(Path::new("../escape.json"), tmp.path()).is_err());

        // Process helper also resolves a relative path against current_dir cleanly.
        let proc_abs = absolutize_config_path(rel).expect("process absolutize");
        assert!(proc_abs.is_absolute());
        assert!(proc_abs.ends_with(Path::new("relsub/config.json")));
    }

    #[test]
    fn build_detach_child_command_passes_absolutized_config_and_scrubs_sensitive_env() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let rel_dir = tmp.path().join("relsub");
        std::fs::create_dir_all(&rel_dir).expect("mkdir relsub");
        let abs_cfg_path = rel_dir.join("config.json");
        let opts = UiCommandOptions {
            port: Some(49152),
            config: Some(PathBuf::from("./relsub/config.json")),
            no_open: true,
            no_start_proxy: true,
            detach: true,
            idle_shutdown_secs: Some(900),
            internal_detach_child: false,
        };
        let cmd = build_detach_child_command(
            Path::new("/usr/local/bin/agy-companion"),
            &abs_cfg_path,
            &opts,
            900,
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "ui",
                "--internal-detach-child",
                "--idle-shutdown-secs",
                "900",
                "--port",
                "49152",
                "--config",
                abs_cfg_path.to_string_lossy().as_ref(),
                "--no-open",
                "--no-start-proxy",
            ]
        );
        assert_eq!(cmd.get_current_dir(), Some(rel_dir.as_path()));
        let envs: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert_eq!(
            envs.get(std::ffi::OsStr::new(AGY_COMPANION_FORCE_SUBCOMMAND_ENV)),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new("CLOUD_CODE_URL")),
            Some(&None)
        );
        assert_eq!(
            envs.get(std::ffi::OsStr::new(
                crate::sidecar_ui::SIDECAR_WEB_PORT_ENV
            )),
            Some(&None)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_ui_fails_fast_on_busy_port_without_probing_or_starting_proxy() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;

        // Occupy a loopback port so `--port` fails with AddrInUse.
        let busy_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind busy port");
        let busy_port = busy_listener.local_addr().expect("busy addr").port();

        // Set up a mock proxy port that records any /health probe and stalls if hit.
        let health_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&health_hits);
        let mock_proxy = axum::Router::new().route(
            "/health",
            axum::routing::get(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    axum::Json(companion_core::HealthResponse::ok(env!(
                        "CARGO_PKG_VERSION"
                    )))
                }
            }),
        );
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock proxy");
        let proxy_port = proxy_listener.local_addr().expect("proxy addr").port();
        let proxy_srv = tokio::spawn(async move {
            let _ = axum::serve(proxy_listener, mock_proxy).await;
        });
        tokio::task::yield_now().await;

        let tmp = tempfile::TempDir::new().expect("tmp");
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = companion_core::Config::default();
        cfg.proxy.port = std::num::NonZeroU16::new(proxy_port).expect("non-zero");
        cfg.usage_dir = Some(tmp.path().join("usage"));
        cfg.save_secure(&cfg_path).expect("save config");

        let started = Instant::now();
        let err = run_ui(UiCommandOptions {
            port: Some(busy_port),
            config: Some(cfg_path),
            no_open: true,
            no_start_proxy: false,
            detach: false,
            idle_shutdown_secs: Some(0),
            internal_detach_child: false,
        })
        .await
        .expect_err("busy port must fail");

        let elapsed = started.elapsed();
        assert!(
            matches!(&err, CliError::Io(io_err) if io_err.kind() == std::io::ErrorKind::AddrInUse),
            "expected AddrInUse, got {err:?}"
        );
        assert_eq!(
            health_hits.load(Ordering::SeqCst),
            0,
            "busy --port must fail before probing or starting proxy"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "busy --port should fail fast, took {elapsed:?}"
        );

        drop(busy_listener);
        proxy_srv.abort();
    }
}
