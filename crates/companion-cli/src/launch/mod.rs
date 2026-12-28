use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use companion_core::HealthResponse;
use companion_core::integration::{DEFAULT_RESTORE_PREFIX, is_valid_restore_prefix};
use companion_providers::probe_client::WatchClientKind;
use companion_providers::{DEFAULT_PROBE_TIMEOUT, LoopbackProxyClient};

use crate::daemon::{
    DEFAULT_IDLE_SHUTDOWN_SECS, PROXY_PID_FILENAME, WaitHealthyOptions, WaitHealthyOutcome,
    register_watch_pid_with_retry, resolve_runtime_data_dir, spawn_detached_proxy_daemon,
    wait_for_daemon_healthy,
};
use crate::{CliError, load_config_checked, resolve_cli_config_path};

pub use companion_core::PROXY_PLACEHOLDER_API_KEY;
pub use companion_providers::{
    DEFAULT_PROBE_TIMEOUT as DEFAULT_PROBE_HEALTH_TIMEOUT,
    MAX_PROBE_BODY_BYTES as MAX_PROBE_HEALTH_BODY_BYTES,
};

pub mod cli;
#[cfg(test)]
mod tests;

pub use cli::{
    AGY_CLI_BIN_ENV, AGY_COMPANION_FORCE_SUBCOMMAND_ENV, AgyArgClass, DAY_ZERO_NO_PROVIDERS_HINT,
    classify_agy_args, is_agyc_argv0, resolve_agy_cli_binary, run_agyc_argv0, run_launch_cli,
};
pub(crate) use cli::{
    CliBinaryDiscoveryEnv, TargetOs, resolve_agy_cli_binary_with, resolve_companion_daemon_binary,
};

pub(crate) const HEALTH_POLL_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(100);
pub(crate) const SCRUBBED_LAUNCH_ENV_VARS: &[&str] = &[
    "ANTIGRAVITY_SIDECAR_WEB_PORT",
    "ANTIGRAVITY_SIDECAR_UI_TOKEN",
    "ANTIGRAVITY_LS_ADDRESS",
    "ANTIGRAVITY_CSRF_TOKEN",
    "AGY_COMPANION_PLUGIN_DIR",
    "AGY_COMPANION_HOOK_ACTIVE",
    "AGY_COMPANION_FORCE_SUBCOMMAND",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchEnvSnapshot {
    pub existing_restore_prefix: Option<String>,
    pub existing_restore_vars: Option<String>,
    pub existing_cloud_code_url: Option<String>,
    pub existing_google_gemini_base_url: Option<String>,
    /// True only if the resolved restore prefix already had `<prefix>CLOUD_CODE_URL` set.
    pub has_existing_prefixed_cloud_code_url: bool,
    /// True only if the resolved restore prefix already had `<prefix>GOOGLE_GEMINI_BASE_URL` set.
    pub has_existing_prefixed_google_gemini_base_url: bool,
    /// True if `CLOUD_CODE_URL` was already tracked in `JETSKI_MCP_ENV_RESTORE_VARS`.
    pub vars_already_has_cloud_code_url: bool,
    /// True if `GOOGLE_GEMINI_BASE_URL` was already tracked in `JETSKI_MCP_ENV_RESTORE_VARS`.
    pub vars_already_has_google_gemini_base_url: bool,
    /// True only if the resolved restore prefix already had `<prefix>GEMINI_API_KEY` set
    /// AND `GEMINI_API_KEY` was already tracked in `JETSKI_MCP_ENV_RESTORE_VARS`.
    pub preserve_existing_prefixed_gemini_api_key: bool,
    /// True iff `GEMINI_API_KEY` is set, non-empty/non-whitespace, and NOT `PROXY_PLACEHOLDER_API_KEY`.
    /// Deliberately stores only a `bool` (never plaintext secret) per S2.
    pub has_real_gemini_api_key: bool,
}

impl LaunchEnvSnapshot {
    pub fn from_process() -> Self {
        let existing_restore_prefix = std::env::var("JETSKI_MCP_ENV_RESTORE_PREFIX").ok();
        let existing_restore_vars = std::env::var("JETSKI_MCP_ENV_RESTORE_VARS").ok();
        let effective_prefix = existing_restore_prefix
            .as_deref()
            .filter(|p| is_valid_restore_prefix(p))
            .unwrap_or(DEFAULT_RESTORE_PREFIX);

        let existing_cloud_code_url = std::env::var("CLOUD_CODE_URL").ok();
        let existing_google_gemini_base_url = std::env::var("GOOGLE_GEMINI_BASE_URL").ok();
        let has_existing_prefixed_cloud_code_url =
            std::env::var_os(format!("{effective_prefix}CLOUD_CODE_URL")).is_some();
        let has_existing_prefixed_google_gemini_base_url =
            std::env::var_os(format!("{effective_prefix}GOOGLE_GEMINI_BASE_URL")).is_some();
        let vars_already_has = |name: &str| {
            existing_restore_vars
                .as_deref()
                .is_some_and(|raw| raw.split(',').any(|tok| tok.trim() == name))
        };
        let vars_already_has_cloud_code_url = vars_already_has("CLOUD_CODE_URL");
        let vars_already_has_google_gemini_base_url = vars_already_has("GOOGLE_GEMINI_BASE_URL");
        let vars_already_has_gemini_key = vars_already_has("GEMINI_API_KEY");
        let preserve_existing_prefixed_gemini_api_key = vars_already_has_gemini_key
            && std::env::var_os(format!("{effective_prefix}GEMINI_API_KEY")).is_some();
        let has_real_gemini_api_key = std::env::var("GEMINI_API_KEY").ok().is_some_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && !companion_core::is_placeholder_api_key(trimmed)
        });

        Self {
            existing_restore_prefix,
            existing_restore_vars,
            existing_cloud_code_url,
            existing_google_gemini_base_url,
            has_existing_prefixed_cloud_code_url,
            has_existing_prefixed_google_gemini_base_url,
            vars_already_has_cloud_code_url,
            vars_already_has_google_gemini_base_url,
            preserve_existing_prefixed_gemini_api_key,
            has_real_gemini_api_key,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HybridLaunchEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
}

pub fn build_hybrid_launch_env(port: u16, snapshot: &LaunchEnvSnapshot) -> HybridLaunchEnv {
    let prefix = snapshot
        .existing_restore_prefix
        .as_deref()
        .filter(|p| is_valid_restore_prefix(p))
        .unwrap_or(DEFAULT_RESTORE_PREFIX)
        .to_string();

    let mut vars: Vec<String> = Vec::new();
    if let Some(ref existing) = snapshot.existing_restore_vars {
        for raw in existing.split(',') {
            let tok = raw.trim();
            if !tok.is_empty() && !vars.iter().any(|v| v == tok) {
                vars.push(tok.to_string());
            }
        }
    }

    let mut push_unique = |name: &str| {
        if !vars.iter().any(|v| v == name) {
            vars.push(name.to_string());
        }
    };
    push_unique("CLOUD_CODE_URL");
    push_unique("GOOGLE_GEMINI_BASE_URL");
    if !snapshot.has_real_gemini_api_key {
        push_unique("GEMINI_API_KEY");
    }

    let mut set = Vec::new();
    let mut unset = Vec::new();
    let proxy_url = format!("http://127.0.0.1:{port}");

    set.push(("CLOUD_CODE_URL".to_string(), proxy_url.clone()));
    set.push(("GOOGLE_GEMINI_BASE_URL".to_string(), proxy_url));
    set.push((
        companion_core::integration::PARENT_HYBRID_ACTIVE_ENV.to_string(),
        "1".to_string(),
    ));

    if !snapshot.has_real_gemini_api_key {
        set.push((
            "GEMINI_API_KEY".to_string(),
            PROXY_PLACEHOLDER_API_KEY.to_string(),
        ));
    }

    set.push(("JETSKI_MCP_ENV_RESTORE_PREFIX".to_string(), prefix.clone()));
    set.push(("JETSKI_MCP_ENV_RESTORE_VARS".to_string(), vars.join(",")));

    let existing_vars_has = |name: &str| {
        snapshot
            .existing_restore_vars
            .as_deref()
            .is_some_and(|raw| raw.split(',').any(|tok| tok.trim() == name))
    };
    let preserve_cloud_code_backup = snapshot.has_existing_prefixed_cloud_code_url
        || snapshot.vars_already_has_cloud_code_url
        || existing_vars_has("CLOUD_CODE_URL");
    if !preserve_cloud_code_backup {
        let backup_key = format!("{prefix}CLOUD_CODE_URL");
        if let Some(ref orig) = snapshot.existing_cloud_code_url {
            set.push((backup_key, orig.clone()));
        } else {
            unset.push(backup_key);
        }
    }

    let preserve_google_gemini_base_backup = snapshot.has_existing_prefixed_google_gemini_base_url
        || snapshot.vars_already_has_google_gemini_base_url
        || existing_vars_has("GOOGLE_GEMINI_BASE_URL");
    if !preserve_google_gemini_base_backup {
        let backup_key = format!("{prefix}GOOGLE_GEMINI_BASE_URL");
        if let Some(ref orig) = snapshot.existing_google_gemini_base_url {
            set.push((backup_key, orig.clone()));
        } else {
            unset.push(backup_key);
        }
    }

    if !snapshot.has_real_gemini_api_key && !snapshot.preserve_existing_prefixed_gemini_api_key {
        unset.push(format!("{prefix}GEMINI_API_KEY"));
    }

    HybridLaunchEnv { set, unset }
}

pub async fn probe_running_companion_proxy_with_timeout(
    port: u16,
    timeout: Duration,
) -> Option<HealthResponse> {
    if timeout.is_zero() {
        return None;
    }
    let client = LoopbackProxyClient::new(timeout, timeout).ok()?;
    client.probe_healthy_companion(port, Some(timeout)).await
}

pub async fn probe_running_companion_proxy(port: u16) -> Option<HealthResponse> {
    probe_running_companion_proxy_with_timeout(port, DEFAULT_PROBE_HEALTH_TIMEOUT).await
}

pub(crate) fn is_valid_windows_base_dir(dir: &Path) -> bool {
    !dir.as_os_str().is_empty()
        && !dir.to_string_lossy().trim().is_empty()
        && dir.is_absolute()
        && companion_core::validate_path(dir).is_ok()
}

#[cfg(any(windows, test))]
pub(crate) fn discover_windows_antigravity_exe(
    local_app_data: Option<&Path>,
    program_files: Option<&Path>,
) -> PathBuf {
    let candidates = [
        local_app_data
            .filter(|dir| is_valid_windows_base_dir(dir))
            .map(|dir| {
                dir.join("Programs")
                    .join("Antigravity")
                    .join("Antigravity.exe")
            }),
        program_files
            .filter(|dir| is_valid_windows_base_dir(dir))
            .map(|dir| dir.join("Antigravity").join("Antigravity.exe")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if companion_core::fs_safe::inspect_regular_file_if_exists(&candidate, None)
            .is_ok_and(|meta| meta.is_some())
        {
            return candidate;
        }
    }
    PathBuf::from("antigravity")
}

pub fn default_antigravity_app_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Applications/Antigravity.app/Contents/MacOS/Antigravity")
    }
    #[cfg(windows)]
    {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        let program_files = std::env::var_os("ProgramFiles")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        discover_windows_antigravity_exe(local_app_data.as_deref(), program_files.as_deref())
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        PathBuf::from("antigravity")
    }
}

pub fn format_hybrid_launch_command(port: u16, app_path: &Path) -> String {
    format_hybrid_launch_command_with_env(port, app_path, &LaunchEnvSnapshot::default())
}

pub fn format_hybrid_launch_command_with_env(
    port: u16,
    app_path: &Path,
    snapshot: &LaunchEnvSnapshot,
) -> String {
    let env = build_hybrid_launch_env(port, snapshot);
    let mut lines: Vec<String> = Vec::with_capacity(env.set.len() + 1);
    for (key, value) in &env.set {
        let is_backup_var = key.ends_with("CLOUD_CODE_URL") && key != "CLOUD_CODE_URL"
            || key.ends_with("GOOGLE_GEMINI_BASE_URL") && key != "GOOGLE_GEMINI_BASE_URL";
        let formatted_val = if is_backup_var || !is_safe_double_quoted_value(value) {
            shell_quote_single(value)
        } else {
            format!("\"{value}\"")
        };
        lines.push(format!("{key}={formatted_val} \\"));
    }
    lines.push(shell_quote(&app_path.display().to_string()));
    lines.join("\n")
}

fn is_safe_double_quoted_value(raw: &str) -> bool {
    raw.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'/' | b'.' | b'_' | b'-' | b','))
}

fn shell_quote_single(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

pub(crate) fn shell_quote(raw: &str) -> String {
    if !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':'))
    {
        raw.to_string()
    } else {
        shell_quote_single(raw)
    }
}

pub async fn run_launch<W: Write>(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    app_override: Option<PathBuf>,
    print_env: bool,
    out: &mut W,
) -> Result<(), CliError> {
    let snapshot = LaunchEnvSnapshot::from_process();
    run_launch_with_env(
        port_override,
        config_override,
        app_override,
        print_env,
        &snapshot,
        out,
    )
    .await
}

pub(crate) fn apply_hybrid_launch_env_to_command(
    app_cmd: &mut Command,
    hybrid_env: &HybridLaunchEnv,
) {
    for var in SCRUBBED_LAUNCH_ENV_VARS {
        app_cmd.env_remove(var);
    }
    for var in &hybrid_env.unset {
        app_cmd.env_remove(var);
    }
    for (key, val) in &hybrid_env.set {
        app_cmd.env(key, val);
    }
}

pub async fn run_launch_with_env<W: Write>(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    app_override: Option<PathBuf>,
    print_env: bool,
    snapshot: &LaunchEnvSnapshot,
    out: &mut W,
) -> Result<(), CliError> {
    if port_override == Some(0) {
        return Err(CliError::InvalidPort(0));
    }

    let config_path = resolve_cli_config_path(config_override.as_deref())?;
    let mut config = load_config_checked(&config_path)?;
    if let Some(port) = port_override {
        config.proxy.port = std::num::NonZeroU16::new(port).ok_or(CliError::InvalidPort(0))?;
    }
    config.validate()?;

    let app_path = match app_override {
        Some(path) => {
            companion_core::validate_path(&path)?;
            path
        }
        None => default_antigravity_app_path(),
    };

    let port = config.proxy.port.get();
    if print_env {
        writeln!(
            out,
            "{}",
            format_hybrid_launch_command_with_env(port, &app_path, snapshot)
        )?;
        return Ok(());
    }

    let probe = LoopbackProxyClient::with_default_timeouts()?;
    if probe.probe_healthy_companion(port, None).await.is_none() {
        let mut serve_child =
            spawn_detached_proxy_daemon(port, &config_path, DEFAULT_IDLE_SHUTDOWN_SECS)?;

        match wait_for_daemon_healthy(
            &probe,
            &mut serve_child,
            WaitHealthyOptions {
                port,
                total_timeout: HEALTH_POLL_TIMEOUT,
                poll_interval: HEALTH_POLL_INTERVAL,
                probe_timeout: DEFAULT_PROBE_TIMEOUT,
                expected_version: None,
            },
        )
        .await
        {
            WaitHealthyOutcome::Ready(_) => {}
            WaitHealthyOutcome::ExitedEarly { status, .. } => {
                return Err(CliError::Io(std::io::Error::other(format!(
                    "agy-companion proxy exited early ({status}) before becoming healthy on 127.0.0.1:{port}"
                ))));
            }
            WaitHealthyOutcome::TimedOut { .. } => {
                return Err(CliError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("timed out waiting for agy-companion proxy on 127.0.0.1:{port}"),
                )));
            }
        }
    }

    let proxy_url = format!("http://127.0.0.1:{port}");
    let hybrid_env = build_hybrid_launch_env(port, snapshot);
    let mut app_cmd = Command::new(&app_path);
    apply_hybrid_launch_env_to_command(&mut app_cmd, &hybrid_env);
    app_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = app_cmd.spawn()?;
    if let Ok(runtime_data_dir) = resolve_runtime_data_dir(&config) {
        let runtime_pid_path = runtime_data_dir.join(PROXY_PID_FILENAME);
        let _ = register_watch_pid_with_retry(
            &probe,
            &runtime_pid_path,
            port,
            child.id(),
            WatchClientKind::Desktop,
        )
        .await;
    }

    writeln!(
        out,
        "Launched {} in Hybrid Mode via {} (original Google AI Pro models + proxy models).",
        app_path.display(),
        proxy_url
    )?;
    Ok(())
}
