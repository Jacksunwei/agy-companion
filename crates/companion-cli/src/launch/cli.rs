use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
#[cfg(not(unix))]
use std::process::Stdio;
use std::process::{Command, ExitCode};
use std::time::Duration;

use companion_core::{AuthStore, Config, FileAuthStore};
use companion_providers::LoopbackProxyClient;
use companion_providers::probe_client::WatchClientKind;

use crate::daemon::{
    DEFAULT_IDLE_SHUTDOWN_SECS, DetachedDaemonOptions, PROXY_PID_FILENAME, WaitHealthyOptions,
    WaitHealthyOutcome, register_watch_pid_with_retry, resolve_runtime_data_dir,
    spawn_detached_proxy_daemon_configured, wait_for_daemon_healthy,
};
use crate::{CliError, load_config_checked, resolve_cli_config_path};

use super::{
    HEALTH_POLL_INTERVAL, HEALTH_POLL_TIMEOUT, LaunchEnvSnapshot, SCRUBBED_LAUNCH_ENV_VARS,
    apply_hybrid_launch_env_to_command, build_hybrid_launch_env,
    format_hybrid_launch_command_with_env,
};

pub const AGY_CLI_BIN_ENV: &str = "AGY_CLI_BIN";
pub const AGY_COMPANION_FORCE_SUBCOMMAND_ENV: &str = "AGY_COMPANION_FORCE_SUBCOMMAND";
pub const DAY_ZERO_NO_PROVIDERS_HINT: &str = "[agyc] No providers configured yet — run `agy-companion ui` to connect Codex, OpenRouter, OpenCode Go, Ollama, or AI Studio.";

const VALUE_TAKING_FLAGS: &[&str] = &[
    "-p",
    "--prompt",
    "-i",
    "--prompt-interactive",
    "--model",
    "--project",
    "--add-dir",
    "--agent",
    "--conversation",
    "-r",
    "--resume",
    "--effort",
    "--hub-port",
    "--mode",
    "--output-format",
    "--input-format",
    "--json-schema",
    "--log-file",
    "--print-timeout",
    "--settings",
];

const DEFAULT_WINDOWS_PATHEXT: &[&str] = &[".COM", ".EXE", ".BAT", ".CMD"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyArgClass {
    Skip,
    WarmOnly,
    Watch(WatchClientKind),
}

pub fn is_agyc_argv0(argv0: Option<&OsStr>) -> bool {
    let Some(raw) = argv0 else {
        return false;
    };
    is_agyc_basename(&raw.to_string_lossy())
}

pub(crate) fn is_agyc_basename(raw: &str) -> bool {
    let base = raw
        .trim()
        .trim_matches('"')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    base.eq_ignore_ascii_case("agyc") || base.eq_ignore_ascii_case("agyc.exe")
}

fn is_value_taking_equals_form(arg: &str) -> bool {
    let Some((flag, _)) = arg.split_once('=') else {
        return false;
    };
    VALUE_TAKING_FLAGS.contains(&flag)
}

fn is_skip_subcommand(p1: Option<&str>, p2: Option<&str>) -> bool {
    match p1 {
        Some(
            "help" | "changelog" | "install" | "update" | "login" | "logout" | "plugin" | "plugins"
            | "mcp" | "conversations" | "agent" | "agents" | "usage" | "mic-serve",
        ) => true,
        Some("server" | "remote-control") => matches!(p2, Some("status" | "stop")),
        _ => false,
    }
}

fn is_warm_only_subcommand(p1: Option<&str>, p2: Option<&str>) -> bool {
    match p1 {
        Some("models") => true,
        Some("server") => matches!(p2, Some("start" | "restart")),
        _ => false,
    }
}

pub fn classify_agy_args<I, S>(args: I) -> AgyArgClass
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut expect_flag_value = false;
    let mut saw_help_or_version = false;
    let mut saw_hub_flag = false;
    let mut p1: Option<String> = None;
    let mut p2: Option<String> = None;

    for raw in args {
        let os = raw.as_ref();
        if expect_flag_value {
            expect_flag_value = false;
            continue;
        }

        let s = os.to_str();
        if s == Some("--") {
            break;
        }

        if let Some(tok) = s {
            if VALUE_TAKING_FLAGS.contains(&tok) {
                expect_flag_value = true;
                continue;
            }
            if is_value_taking_equals_form(tok) {
                continue;
            }
            if matches!(tok, "-h" | "--help" | "-v" | "--version") {
                saw_help_or_version = true;
                continue;
            }
            if tok == "--hub" {
                saw_hub_flag = true;
                continue;
            }
        }

        if os.to_string_lossy().starts_with('-') {
            continue;
        }

        let pos = s.map(ToOwned::to_owned).unwrap_or_default();
        if p1.is_none() {
            p1 = Some(pos);
        } else if p2.is_none() {
            p2 = Some(pos);
        }
    }

    if saw_help_or_version || is_skip_subcommand(p1.as_deref(), p2.as_deref()) {
        return AgyArgClass::Skip;
    }
    if is_warm_only_subcommand(p1.as_deref(), p2.as_deref()) {
        return AgyArgClass::WarmOnly;
    }
    if saw_hub_flag {
        return AgyArgClass::Watch(WatchClientKind::CliHub);
    }
    if p1.as_deref() == Some("server") {
        return AgyArgClass::Watch(WatchClientKind::CliServer);
    }
    AgyArgClass::Watch(WatchClientKind::Cli)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TargetOs {
    Macos,
    Linux,
    Windows,
}

impl TargetOs {
    pub(crate) fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }
        #[cfg(windows)]
        {
            Self::Windows
        }
        #[cfg(all(not(target_os = "macos"), not(windows)))]
        {
            Self::Linux
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CliBinaryDiscoveryEnv {
    pub agy_cli_bin: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub path_env: Option<OsString>,
    pub path_ext: Option<OsString>,
    pub self_exe: Option<PathBuf>,
    pub skip_system_defaults: bool,
}

impl CliBinaryDiscoveryEnv {
    pub(crate) fn from_process() -> Self {
        let agy_cli_bin = std::env::var_os(AGY_CLI_BIN_ENV)
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        Self {
            agy_cli_bin,
            home_dir: companion_core::fs_safe::default_home_dir(),
            local_app_data,
            path_env: std::env::var_os("PATH"),
            path_ext: std::env::var_os("PATHEXT"),
            self_exe: std::env::current_exe().ok(),
            skip_system_defaults: false,
        }
    }
}

fn is_executable_file(path: &Path) -> bool {
    if companion_core::validate_path(path).is_err() {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn is_reserved_companion_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == "agyc"
        || lower == "agyc.exe"
        || lower == crate::BINARY_NAME
        || lower == format!("{}.exe", crate::BINARY_NAME)
}

fn is_self_or_agyc(candidate: &Path, self_canon: Option<&Path>) -> bool {
    if is_reserved_companion_name(candidate) {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(candidate) {
        if self_canon.is_some_and(|s| s == canon.as_path()) {
            return true;
        }
        if is_reserved_companion_name(&canon) {
            return true;
        }
    }
    false
}

fn parse_windows_pathext(raw: Option<&OsStr>) -> Vec<String> {
    let mut exts = Vec::new();
    if let Some(raw_os) = raw {
        for part in raw_os.to_string_lossy().split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = if trimmed.starts_with('.') {
                trimmed.to_string()
            } else {
                format!(".{trimmed}")
            };
            if !exts
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(&normalized))
            {
                exts.push(normalized);
            }
        }
    }
    if exts.is_empty() {
        for ext in DEFAULT_WINDOWS_PATHEXT {
            exts.push((*ext).to_string());
        }
    }
    exts
}

fn platform_default_agy_candidates(env: &CliBinaryDiscoveryEnv, os: TargetOs) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    match os {
        TargetOs::Macos => {
            if !env.skip_system_defaults {
                candidates.push(PathBuf::from(
                    "/Applications/Antigravity.app/Contents/Resources/app/bin/agy",
                ));
            }
            if let Some(ref home) = env.home_dir
                && companion_core::validate_path(home).is_ok()
            {
                candidates.push(
                    home.join("Applications")
                        .join("Antigravity.app")
                        .join("Contents")
                        .join("Resources")
                        .join("app")
                        .join("bin")
                        .join("agy"),
                );
            }
        }
        TargetOs::Linux => {
            if !env.skip_system_defaults {
                candidates.push(PathBuf::from("/usr/bin/agy"));
                candidates.push(PathBuf::from("/usr/local/bin/agy"));
            }
            if let Some(ref home) = env.home_dir
                && companion_core::validate_path(home).is_ok()
            {
                candidates.push(
                    home.join(".local")
                        .join("share")
                        .join("antigravity")
                        .join("bin")
                        .join("agy"),
                );
            }
        }
        TargetOs::Windows => {
            if let Some(ref local_app_data) = env.local_app_data
                && super::is_valid_windows_base_dir(local_app_data)
            {
                let bin_dir = local_app_data
                    .join("Programs")
                    .join("Antigravity")
                    .join("bin");
                candidates.push(bin_dir.join("agy.cmd"));
                candidates.push(bin_dir.join("agy.exe"));
            }
        }
    }
    candidates
}

pub fn resolve_agy_cli_binary(app_override: Option<&Path>) -> Result<PathBuf, CliError> {
    let env = CliBinaryDiscoveryEnv::from_process();
    resolve_agy_cli_binary_with(app_override, &env, TargetOs::current())
}

pub(crate) fn resolve_agy_cli_binary_with(
    app_override: Option<&Path>,
    env: &CliBinaryDiscoveryEnv,
    os: TargetOs,
) -> Result<PathBuf, CliError> {
    let self_canon = env.self_exe.as_deref().and_then(|p| {
        std::fs::canonicalize(p)
            .ok()
            .or_else(|| Some(p.to_path_buf()))
    });

    // 1. Explicit `--app <PATH>` or `AGY_CLI_BIN` override.
    let explicit = app_override.or(env.agy_cli_bin.as_deref());
    if let Some(path) = explicit {
        companion_core::validate_path(path)?;
        if is_self_or_agyc(path, self_canon.as_deref()) {
            return Err(CliError::Install(format!(
                "refusing to launch '{}' because it resolves to agy-companion/agyc itself",
                path.display()
            )));
        }
        if !is_executable_file(path) {
            return Err(CliError::Install(format!(
                "Antigravity CLI ('agy') override '{}' was not found or is not executable. Set --app or {AGY_CLI_BIN_ENV} to a valid 'agy' binary.",
                path.display()
            )));
        }
        return Ok(path.to_path_buf());
    }

    // 2. Platform defaults.
    for candidate in platform_default_agy_candidates(env, os) {
        if is_executable_file(&candidate) && !is_self_or_agyc(&candidate, self_canon.as_deref()) {
            return Ok(candidate);
        }
    }

    // 3. Walk $PATH skipping agyc/agy-companion to prevent infinite self-recursion.
    if let Some(ref path_env) = env.path_env {
        let windows_exts =
            (os == TargetOs::Windows).then(|| parse_windows_pathext(env.path_ext.as_deref()));

        for dir in std::env::split_paths(path_env) {
            if dir.as_os_str().is_empty() || companion_core::validate_path(&dir).is_err() {
                continue;
            }
            if let Some(ref exts) = windows_exts {
                for ext in exts {
                    let candidate = dir.join(format!("agy{ext}"));
                    if is_executable_file(&candidate)
                        && !is_self_or_agyc(&candidate, self_canon.as_deref())
                    {
                        return Ok(candidate);
                    }
                    let lower_ext = ext.to_ascii_lowercase();
                    if lower_ext != *ext {
                        let lower_candidate = dir.join(format!("agy{lower_ext}"));
                        if is_executable_file(&lower_candidate)
                            && !is_self_or_agyc(&lower_candidate, self_canon.as_deref())
                        {
                            return Ok(lower_candidate);
                        }
                    }
                }
            } else {
                let candidate = dir.join("agy");
                if is_executable_file(&candidate)
                    && !is_self_or_agyc(&candidate, self_canon.as_deref())
                {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(CliError::Install(format!(
        "Antigravity CLI ('agy') was not found. Install Antigravity CLI ('agy'), ensure 'agy' is on PATH, or set {AGY_CLI_BIN_ENV} / --app <PATH>."
    )))
}

const ANSI_RESET: &str = "\x1b[0m";
const ANSI_DIM: &str = "\x1b[2m";
const ANSI_GREEN: &str = "\x1b[32m";
const ANSI_YELLOW: &str = "\x1b[33m";
const ANSI_CYAN: &str = "\x1b[36m";
const ANSI_BOLD_CYAN: &str = "\x1b[1;36m";

pub(crate) fn configured_provider_names(
    config_path: &Path,
    config: &Config,
) -> Option<Vec<String>> {
    let auth_store = FileAuthStore::for_config_path(config_path).ok()?;
    let gemini_creds = auth_store.load_gemini().ok().flatten();
    let codex_creds = auth_store.load_codex().ok().flatten();
    let ollama_creds = auth_store.load_ollama().ok().flatten();
    let openrouter_creds = auth_store.load_openrouter().ok().flatten();
    let opencode_go_configured = auth_store.load_opencode_go().ok().flatten().is_some();

    let redacted = config.redacted_with_all_auth(
        gemini_creds.as_ref(),
        codex_creds.as_ref(),
        ollama_creds.as_ref(),
        openrouter_creds.as_ref(),
    );
    let providers = &redacted.providers;
    let mut names = Vec::with_capacity(6 + providers.custom_endpoints.len());
    if providers.gemini.api_key_configured {
        names.push("Gemini".to_string());
    }
    if providers.codex.authenticated {
        names.push("Codex".to_string());
    }
    if providers.ollama.api_key_configured {
        names.push("Ollama".to_string());
    }
    if providers.openrouter.api_key_configured {
        names.push("OpenRouter".to_string());
    }
    if opencode_go_configured {
        names.push("OpenCode Go".to_string());
    }
    if providers.ollama_local.enabled && !providers.ollama_local.enabled_models.is_empty() {
        names.push("Ollama Local".to_string());
    }
    for endpoint in &providers.custom_endpoints {
        if endpoint.enabled {
            let trimmed = endpoint.name.trim();
            let label = if trimmed.is_empty() {
                "Custom".to_string()
            } else {
                trimmed.to_string()
            };
            if !names.iter().any(|existing| existing == &label) {
                names.push(label);
            }
        }
    }
    Some(names)
}

#[cfg(test)]
pub(crate) fn has_any_configured_provider(config_path: &Path, config: &Config) -> bool {
    configured_provider_names(config_path, config).is_none_or(|names| !names.is_empty())
}

pub(crate) fn format_hub_startup_banner(
    version: &str,
    port: u16,
    providers: Option<&[&str]>,
    use_color: bool,
) -> String {
    let url = format!("http://127.0.0.1:{port}");
    let provider_suffix = match providers {
        Some([]) => {
            if use_color {
                format!(
                    " {ANSI_DIM}({ANSI_RESET}{ANSI_YELLOW}no providers configured yet{ANSI_RESET}{ANSI_DIM}){ANSI_RESET}"
                )
            } else {
                " (no providers configured yet)".to_string()
            }
        }
        Some(list) => {
            let joined = list.join(", ");
            if use_color {
                format!(
                    " {ANSI_DIM}({ANSI_RESET}{ANSI_GREEN}{joined}{ANSI_RESET}{ANSI_DIM}){ANSI_RESET}"
                )
            } else {
                format!(" ({joined})")
            }
        }
        None => String::new(),
    };

    if use_color {
        format!(
            "\n  {ANSI_BOLD_CYAN}Antigravity Companion{ANSI_RESET} {ANSI_DIM}v{version}{ANSI_RESET}\n  {ANSI_DIM}Proxy:    {ANSI_RESET}  {ANSI_CYAN}{url}{ANSI_RESET}{provider_suffix}\n  {ANSI_DIM}Dashboard:{ANSI_RESET}  Run {ANSI_BOLD_CYAN}`agy-companion ui`{ANSI_RESET} to configure models and providers.\n\n"
        )
    } else {
        format!(
            "\n  Antigravity Companion v{version}\n  Proxy:      {url}{provider_suffix}\n  Dashboard:  Run `agy-companion ui` to configure models and providers.\n\n"
        )
    }
}

pub(crate) fn build_agy_command(
    agy_bin: &Path,
    args: &[OsString],
    hybrid_env: Option<&super::HybridLaunchEnv>,
) -> Command {
    let is_windows_batch = agy_bin
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));

    let mut cmd = if cfg!(windows) && is_windows_batch {
        let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| OsString::from("cmd.exe"));
        let mut c = Command::new(comspec);
        c.arg("/C").arg(agy_bin).args(args);
        c
    } else {
        let mut c = Command::new(agy_bin);
        c.args(args);
        c
    };

    if let Some(env) = hybrid_env {
        apply_hybrid_launch_env_to_command(&mut cmd, env);
    } else {
        for var in SCRUBBED_LAUNCH_ENV_VARS {
            cmd.env_remove(var);
        }
    }
    cmd
}

fn exec_or_spawn_agy(
    agy_bin: &Path,
    args: &[OsString],
    hybrid_env: Option<&super::HybridLaunchEnv>,
) -> Result<ExitCode, CliError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut cmd = build_agy_command(agy_bin, args, hybrid_env);
        let err = cmd.exec();
        Err(CliError::Io(err))
    }
    #[cfg(not(unix))]
    {
        let mut cmd = build_agy_command(agy_bin, args, hybrid_env);
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let mut child = cmd.spawn()?;
        let status = child.wait()?;
        Ok(exit_code_from_status(status))
    }
}

#[cfg(not(unix))]
pub(crate) fn exit_code_from_status(status: std::process::ExitStatus) -> ExitCode {
    match status.code() {
        Some(0) => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(u8::try_from(code.clamp(1, 255)).unwrap_or(1)),
        None => ExitCode::FAILURE,
    }
}

pub(crate) fn resolve_companion_daemon_binary(current_exe: &Path) -> PathBuf {
    if !is_agyc_argv0(Some(current_exe.as_os_str())) {
        return current_exe.to_path_buf();
    }
    if let Ok(canon) = std::fs::canonicalize(current_exe)
        && !is_agyc_argv0(Some(canon.as_os_str()))
    {
        return canon;
    }
    let sibling_name = if cfg!(windows) {
        format!("{}.exe", crate::BINARY_NAME)
    } else {
        crate::BINARY_NAME.to_string()
    };
    let sibling = current_exe.with_file_name(sibling_name);
    if is_executable_file(&sibling) {
        return sibling;
    }
    current_exe.to_path_buf()
}

fn ensure_proxy_running_sync(
    config_path: &Path,
    port: u16,
    runtime_pid_path: Option<&Path>,
    watch_kind: Option<WatchClientKind>,
    stderr: &mut dyn Write,
) -> bool {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let _ = writeln!(
                stderr,
                "[agyc] warning: failed to initialize async runtime for proxy startup ({err}); launching agy without Hybrid Mode"
            );
            return false;
        }
    };

    let ready = rt.block_on(async {
        let Ok(probe) = LoopbackProxyClient::with_default_timeouts() else {
            return false;
        };

        let already_running = probe.probe_healthy_companion(port, None).await.is_some();
        if !already_running {
            let unix_watch_pid = if cfg!(unix) && watch_kind.is_some() {
                Some(std::process::id())
            } else {
                None
            };
            let mut serve_child = match spawn_detached_proxy_daemon_configured(
                config_path,
                DetachedDaemonOptions {
                    port,
                    idle_shutdown_secs: DEFAULT_IDLE_SHUTDOWN_SECS,
                    watch_pid: unix_watch_pid,
                    replace_stale: false,
                },
            ) {
                Ok(child) => child,
                Err(err) => {
                    let _ = writeln!(
                        stderr,
                        "[agyc] warning: failed to start proxy daemon ({err}); launching agy without Hybrid Mode"
                    );
                    return false;
                }
            };

            match wait_for_daemon_healthy(
                &probe,
                &mut serve_child,
                WaitHealthyOptions {
                    port,
                    total_timeout: HEALTH_POLL_TIMEOUT,
                    poll_interval: HEALTH_POLL_INTERVAL,
                    probe_timeout: Duration::from_millis(500),
                    expected_version: None,
                },
            )
            .await
            {
                WaitHealthyOutcome::Ready(_) => {}
                WaitHealthyOutcome::ExitedEarly { status, .. } => {
                    let _ = writeln!(
                        stderr,
                        "[agyc] warning: proxy exited early ({status}) on 127.0.0.1:{port}; launching agy without Hybrid Mode"
                    );
                    return false;
                }
                WaitHealthyOutcome::TimedOut { .. } => {
                    let _ = writeln!(
                        stderr,
                        "[agyc] warning: timed out waiting for proxy on 127.0.0.1:{port}; launching agy without Hybrid Mode"
                    );
                    return false;
                }
            }
        }

        #[cfg(unix)]
        if let (Some(kind), Some(pid_path)) = (watch_kind, runtime_pid_path) {
            let _ = register_watch_pid_with_retry(
                &probe,
                pid_path,
                port,
                std::process::id(),
                kind,
            )
            .await;
        }
        #[cfg(not(unix))]
        let _ = (watch_kind, runtime_pid_path);

        true
    });

    drop(rt);
    ready
}

#[cfg(windows)]
fn register_windows_child_watch_pid(
    port: u16,
    runtime_pid_path: Option<&Path>,
    child_pid: u32,
    kind: WatchClientKind,
) {
    let Some(pid_path) = runtime_pid_path else {
        return;
    };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    rt.block_on(async {
        if let Ok(probe) = LoopbackProxyClient::with_default_timeouts() {
            let _ = register_watch_pid_with_retry(&probe, pid_path, port, child_pid, kind).await;
        }
    });
}

pub fn run_agyc_argv0<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    match run_launch_cli_inner(None, None, None, false, &args, &mut stdout, &mut stderr) {
        Ok(code) => code,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub fn run_launch_cli<W: Write, E: Write>(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    app_override: Option<PathBuf>,
    print_env: bool,
    args: &[OsString],
    out: &mut W,
    err_out: &mut E,
) -> Result<ExitCode, CliError> {
    run_launch_cli_inner(
        port_override,
        config_override,
        app_override,
        print_env,
        args,
        out,
        err_out,
    )
}

pub(crate) fn run_launch_cli_inner<W: Write, E: Write>(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    app_override: Option<PathBuf>,
    print_env: bool,
    args: &[OsString],
    out: &mut W,
    err_out: &mut E,
) -> Result<ExitCode, CliError> {
    let class = classify_agy_args(args);
    if class == AgyArgClass::Skip && !print_env {
        let agy_bin = resolve_agy_cli_binary(app_override.as_deref())?;
        return exec_or_spawn_agy(&agy_bin, args, None);
    }

    if port_override == Some(0) {
        return Err(CliError::InvalidPort(0));
    }

    let config_path = resolve_cli_config_path(config_override.as_deref())?;
    let mut config = load_config_checked(&config_path)?;
    if let Some(port) = port_override {
        config.proxy.port = std::num::NonZeroU16::new(port).ok_or(CliError::InvalidPort(0))?;
    }
    config.validate()?;
    let port = config.proxy.port.get();

    let agy_bin = resolve_agy_cli_binary(app_override.as_deref())?;
    let snapshot = LaunchEnvSnapshot::from_process();

    if print_env {
        let mut rendered = format_hybrid_launch_command_with_env(port, &agy_bin, &snapshot);
        if !args.is_empty() {
            let quoted_args: Vec<String> = args
                .iter()
                .map(|a| super::shell_quote(&a.to_string_lossy()))
                .collect();
            rendered.push(' ');
            rendered.push_str(&quoted_args.join(" "));
        }
        writeln!(out, "{rendered}")?;
        return Ok(ExitCode::SUCCESS);
    }

    let provider_names = configured_provider_names(&config_path, &config);
    if class == AgyArgClass::Watch(WatchClientKind::CliHub) {
        let use_color = crate::install::OutputStyle::detect(std::io::stderr().is_terminal()).color;
        let provider_refs: Option<Vec<&str>> = provider_names
            .as_ref()
            .map(|names| names.iter().map(String::as_str).collect());
        let banner = format_hub_startup_banner(
            env!("CARGO_PKG_VERSION"),
            port,
            provider_refs.as_deref(),
            use_color,
        );
        let _ = write!(err_out, "{banner}");
    } else if provider_names.as_deref().is_some_and(|v| v.is_empty()) {
        let _ = writeln!(err_out, "{DAY_ZERO_NO_PROVIDERS_HINT}");
    }

    let watch_kind = match class {
        AgyArgClass::Skip => None,
        AgyArgClass::WarmOnly => None,
        AgyArgClass::Watch(kind) => Some(kind),
    };
    let runtime_pid_path = resolve_runtime_data_dir(&config)
        .ok()
        .map(|dir| dir.join(PROXY_PID_FILENAME));

    let proxy_ready = ensure_proxy_running_sync(
        &config_path,
        port,
        runtime_pid_path.as_deref(),
        watch_kind,
        err_out,
    );

    let hybrid_env = proxy_ready.then(|| build_hybrid_launch_env(port, &snapshot));

    #[cfg(unix)]
    {
        exec_or_spawn_agy(&agy_bin, args, hybrid_env.as_ref())
    }
    #[cfg(not(unix))]
    {
        let mut cmd = build_agy_command(&agy_bin, args, hybrid_env.as_ref());
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let mut child = cmd.spawn()?;
        if proxy_ready && let Some(kind) = watch_kind {
            #[cfg(windows)]
            register_windows_child_watch_pid(port, runtime_pid_path.as_deref(), child.id(), kind);
        }
        let status = child.wait()?;
        Ok(exit_code_from_status(status))
    }
}
