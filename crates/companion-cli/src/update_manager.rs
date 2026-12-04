use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use companion_core::fs_safe::{self, FileStamp, FsError, OpenRegularMode, SymlinkPolicy};
use companion_core::{
    CONFIG_PATH_ENV_VAR, CheckBackoffKind, CheckErrorKind, CheckTrigger, Clock, Config, CoreError,
    DEFAULT_CLOCK_SKEW_TOLERANCE as CORE_CLOCK_SKEW_TOLERANCE, DEFAULT_HEARTBEAT_INTERVAL,
    INSTALL_CHANNEL_ENV_VAR, InstallChannel, JitterMode, LastUpgradeRecord, SchedulerAction,
    SchedulerConfig, SemVer, SystemClock, UpdateCheckLock, UpdateScheduler, UpdateState,
    UpdateStateLock, UpgradeOutcome, conditional_etag_for_channel, default_config_path,
    default_plugins_dir, extract_install_channel_best_effort, infer_runtime_install_channel,
    load_update_state, merge_update_state, parse_rate_limit_delay, sanitize_check_error,
    sanitize_etag, save_update_state, update_state_path, validate_upstream_url,
    write_atomic_secure,
};
use companion_ui::{UpdateLifecycleState, UpdateStatusSnapshot};
use serde::{Deserialize, Serialize};

pub const NO_UPDATE_CHECK_ENV: &str = "AGY_COMPANION_NO_UPDATE_CHECK";
pub const NPM_REGISTRY_LATEST_URL: &str = "https://registry.npmjs.org/agy-companion/latest";
pub const PYPI_SIMPLE_JSON_URL: &str = "https://pypi.org/simple/agy-companion/";
pub const GITHUB_RELEASES_LATEST_API_URL: &str =
    "https://api.github.com/repos/Jacksunwei/agy-companion/releases/latest";
pub const GITHUB_RELEASES_LATEST_WEB_URL: &str =
    "https://github.com/Jacksunwei/agy-companion/releases/latest";
pub const GITHUB_RELEASE_TAG_PREFIX: &str =
    "https://github.com/Jacksunwei/agy-companion/releases/tag/v";

#[cfg(debug_assertions)]
pub const TEST_NPM_REGISTRY_URL_ENV: &str = "AGY_COMPANION_TEST_NPM_REGISTRY_URL";
#[cfg(debug_assertions)]
pub const TEST_PYPI_REGISTRY_URL_ENV: &str = "AGY_COMPANION_TEST_PYPI_REGISTRY_URL";
#[cfg(debug_assertions)]
pub const TEST_GITHUB_API_URL_ENV: &str = "AGY_COMPANION_TEST_GITHUB_API_URL";
#[cfg(debug_assertions)]
pub const TEST_GITHUB_WEB_URL_ENV: &str = "AGY_COMPANION_TEST_GITHUB_WEB_URL";

pub const UPGRADE_LOCK_FILENAME: &str = "upgrade.lock";
pub const UPGRADE_LOG_FILENAME: &str = "upgrade.log";

pub const DEFAULT_STARTUP_DELAY: Duration = Duration::from_secs(5);
pub const HEARTBEAT_INTERVAL: Duration = DEFAULT_HEARTBEAT_INTERVAL;
pub const DEFAULT_CHECK_TTL: Duration = companion_core::DEFAULT_CHECK_TTL;
pub const DEFAULT_CLOCK_SKEW_TOLERANCE: Duration = CORE_CLOCK_SKEW_TOLERANCE;
pub const DEFAULT_MANUAL_COOLDOWN: Duration = companion_core::DEFAULT_MANUAL_COOLDOWN;
pub const DEFAULT_UPGRADE_TIMEOUT: Duration = Duration::from_secs(180);
pub const UPGRADE_HARD_WALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub const WINDOW_B_RECONCILE_INTERVAL: Duration = Duration::from_secs(2);
pub const UI_ACTIVITY_STAMP_THROTTLE: Duration = Duration::from_secs(2);

pub const MAX_NPM_RESPONSE_BYTES: usize = 256 * 1024;
pub const MAX_PYPI_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_GITHUB_RESPONSE_BYTES: usize = 256 * 1024;
pub const MAX_UPGRADE_LOCK_BYTES: u64 = 4096;
pub const MAX_SANITIZED_ERROR_CHARS: usize = companion_core::MAX_CHECK_ERROR_CHARS;

const REGISTRY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REGISTRY_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const UPGRADE_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Grace window before a sibling window declares an external `Upgrading` run dead after
/// seeing an exited child PID; exceeds Window A's `UPGRADE_POLL_INTERVAL` + disk commit
/// so Window B never races a just-exited zombie child and falsely marks a succeeded upgrade failed.
const EXTERNAL_UPGRADE_DEAD_LOCK_GRACE: Duration = Duration::from_millis(250);

const NPM_ACCEPT_HEADER: &str = "application/json";
const PYPI_SIMPLE_ACCEPT_HEADER: &str = "application/vnd.pypi.simple.v1+json";
const GITHUB_API_ACCEPT_HEADER: &str = "application/vnd.github+json";

const NPX_UPGRADE_ARGS: &[&str] = &["-y", "agy-companion@latest", "install", "--channel", "npx"];
const UVX_UPGRADE_ARGS: &[&str] = &["--refresh", "agy-companion", "install", "--channel", "uvx"];

#[cfg(unix)]
const UNIX_STANDARD_SYSTEM_BIN_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

#[cfg(unix)]
const UNIX_HOMEBREW_OPT_DIRS: &[&str] = &["/opt/homebrew/opt", "/usr/local/opt"];

#[cfg(unix)]
const UNIX_STANDARD_HOME_BIN_SUBDIRS: &[&str] = &[
    ".local/bin",
    ".cargo/bin",
    ".volta/bin",
    ".local/share/mise/shims",
    ".asdf/shims",
];

const SCRUBBED_EXACT_ENV_VARS: &[&str] = &[
    "CLOUD_CODE_URL",
    "GOOGLE_GEMINI_BASE_URL",
    "GEMINI_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "OLLAMA_API_KEY",
];

const SCRUBBED_ENV_PREFIXES: &[&str] = &[
    "ANTIGRAVITY_SIDECAR_",
    "ANTIGRAVITY_LS_",
    "AGY_COMPANION_",
    "JETSKI_MCP_ENV_RESTORE_",
];

const TRIGGER_NONE: u8 = 0;
const TRIGGER_UI_ACTIVITY: u8 = 1;
const TRIGGER_HEARTBEAT: u8 = 2;
const TRIGGER_STARTUP: u8 = 3;
const TRIGGER_CONFIG_REENABLED: u8 = 4;
const TRIGGER_UI_WAKE: u8 = 5;
const TRIGGER_UI_ONLINE: u8 = 6;

fn trigger_to_priority(trigger: CheckTrigger) -> u8 {
    match trigger {
        CheckTrigger::UiActivity => TRIGGER_UI_ACTIVITY,
        CheckTrigger::Heartbeat | CheckTrigger::ScheduledTimer => TRIGGER_HEARTBEAT,
        CheckTrigger::Startup => TRIGGER_STARTUP,
        CheckTrigger::ConfigReenabled => TRIGGER_CONFIG_REENABLED,
        CheckTrigger::UiWake => TRIGGER_UI_WAKE,
        CheckTrigger::UiOnline => TRIGGER_UI_ONLINE,
        CheckTrigger::Manual => TRIGGER_NONE,
    }
}

fn priority_to_trigger(priority: u8) -> Option<CheckTrigger> {
    match priority {
        TRIGGER_UI_ACTIVITY => Some(CheckTrigger::UiActivity),
        TRIGGER_HEARTBEAT => Some(CheckTrigger::Heartbeat),
        TRIGGER_STARTUP => Some(CheckTrigger::Startup),
        TRIGGER_CONFIG_REENABLED => Some(CheckTrigger::ConfigReenabled),
        TRIGGER_UI_WAKE => Some(CheckTrigger::UiWake),
        TRIGGER_UI_ONLINE => Some(CheckTrigger::UiOnline),
        _ => None,
    }
}

pub fn is_env_truthy(raw: &str) -> bool {
    let trimmed = raw.trim();
    !(trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("false"))
}

pub fn is_update_check_disabled_by_env() -> bool {
    std::env::var(NO_UPDATE_CHECK_ENV)
        .ok()
        .is_some_and(|v| is_env_truthy(&v))
        || std::env::var("CI").ok().is_some_and(|v| is_env_truthy(&v))
}

pub fn sanitize_error_message(raw: &str) -> String {
    sanitize_check_error(raw)
}

fn duration_to_ms_u64(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn version_is_newer(candidate: &str, current: &str) -> bool {
    match (SemVer::parse(candidate), SemVer::parse(current)) {
        (Ok(c), Ok(cur)) => c > cur,
        _ => false,
    }
}

fn version_reached_target(running: &str, target: &str) -> bool {
    match (SemVer::parse(running), SemVer::parse(target)) {
        (Ok(r), Ok(t)) => r >= t,
        _ => running == target,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpgradeLockInfo {
    pub pid: u32,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_token: Option<String>,
}

fn read_upgrade_lock(path: &Path) -> Option<UpgradeLockInfo> {
    let raw = match fs_safe::read_regular_file_utf8_bounded(
        path,
        MAX_UPGRADE_LOCK_BYTES,
        SymlinkPolicy::Reject,
    ) {
        Ok(Some((raw, _))) => raw,
        _ => return None,
    };
    serde_json::from_str(&raw).ok()
}

fn write_upgrade_lock(path: &Path, info: &UpgradeLockInfo) -> Result<(), String> {
    let mut payload =
        serde_json::to_string_pretty(info).map_err(|err| format!("serialize lock: {err}"))?;
    payload.push('\n');
    write_atomic_secure(path, payload.as_bytes()).map_err(|err| format!("write lock: {err}"))
}

fn remove_upgrade_lock(path: &Path) {
    let _ = fs::remove_file(path);
}

fn is_upgrade_lock_active(
    lock: &UpgradeLockInfo,
    now_ms: u64,
    max_wall_age_ms: u64,
    inspect_pid: impl Fn(u32) -> Option<crate::process::WatchedProcessIdentity>,
) -> bool {
    if lock.pid <= 1 || lock.pid > i32::MAX as u32 {
        return false;
    }
    // Check OS process liveness and start_token identity FIRST to defeat PID recycling
    // regardless of wall-clock skew.
    let Some(live) = inspect_pid(lock.pid) else {
        return false;
    };
    let identity_verified = match (&lock.start_token, &live.start_token) {
        (Some(expected), Some(actual)) if expected != actual => return false,
        (Some(_), Some(_)) => true,
        _ => false,
    };
    let skew_ms = duration_to_ms_u64(DEFAULT_CLOCK_SKEW_TOLERANCE);
    if !identity_verified && lock.started_at_ms > now_ms.saturating_add(skew_ms) {
        return false;
    }
    if now_ms.saturating_sub(lock.started_at_ms) > max_wall_age_ms {
        return false;
    }
    true
}

fn default_inspect_pid(pid: u32) -> Option<crate::process::WatchedProcessIdentity> {
    crate::process::snapshot_watched_process(pid)
}

#[cfg(unix)]
fn is_dir_world_writable(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(dir) {
        Ok(meta) => meta.is_dir() && (meta.permissions().mode() & 0o002 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_dir_world_writable(_dir: &Path) -> bool {
    false
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn channel_executable_names(channel: InstallChannel) -> &'static [&'static str] {
    #[cfg(windows)]
    {
        match channel {
            InstallChannel::Npx => &["npx.cmd", "npx.exe"],
            InstallChannel::Uvx => &["uvx.exe"],
            InstallChannel::Direct | InstallChannel::Local => &[],
        }
    }
    #[cfg(not(windows))]
    {
        match channel {
            InstallChannel::Npx => &["npx"],
            InstallChannel::Uvx => &["uvx"],
            InstallChannel::Direct | InstallChannel::Local => &[],
        }
    }
}

fn channel_upgrade_args(channel: InstallChannel) -> &'static [&'static str] {
    match channel {
        InstallChannel::Npx => NPX_UPGRADE_ARGS,
        InstallChannel::Uvx => UVX_UPGRADE_ARGS,
        InstallChannel::Direct | InstallChannel::Local => &[],
    }
}

#[cfg(unix)]
fn collect_homebrew_keg_node_bin_dirs(homebrew_opt_dirs: &[&Path]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for opt_root in homebrew_opt_dirs {
        if !opt_root.is_dir() || is_dir_world_writable(opt_root) {
            continue;
        }
        let Ok(entries) = fs::read_dir(opt_root) else {
            continue;
        };
        let mut kegs: Vec<(u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Some(major_str) = name_str.strip_prefix("node@") else {
                continue;
            };
            if major_str.is_empty() || !major_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(major) = major_str.parse::<u64>() else {
                continue;
            };
            let keg_path = entry.path();
            if !keg_path.is_dir() || is_dir_world_writable(&keg_path) {
                continue;
            }
            kegs.push((major, keg_path.join("bin")));
        }
        kegs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        out.extend(kegs.into_iter().map(|(_, bin)| bin));
    }
    out
}

#[cfg(unix)]
fn collect_nvm_node_bin_dirs(home_dir: &Path) -> Vec<PathBuf> {
    let nvm_root = home_dir.join(".nvm/versions/node");
    if !nvm_root.is_dir() || is_dir_world_writable(&nvm_root) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&nvm_root) else {
        return Vec::new();
    };
    let mut versions: Vec<(SemVer, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let ver_str = name_str.strip_prefix('v').unwrap_or(name_str);
        let Ok(semver) = SemVer::parse(ver_str) else {
            continue;
        };
        let ver_path = entry.path();
        if !ver_path.is_dir() || is_dir_world_writable(&ver_path) {
            continue;
        }
        versions.push((semver, ver_path.join("bin")));
    }
    versions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    versions.into_iter().map(|(_, bin)| bin).collect()
}

fn resolve_upgrade_executable_with_roots(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
    system_bin_dirs: &[&Path],
    homebrew_opt_dirs: &[&Path],
) -> Option<PathBuf> {
    let names = channel_executable_names(channel);
    if names.is_empty() {
        return None;
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(raw_path) = path_env {
        for dir in std::env::split_paths(raw_path) {
            if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
                dirs.push(dir);
            }
        }
    }

    #[cfg(unix)]
    {
        if let Some(home) = home_dir {
            let local_bin = home.join(".local/bin");
            if seen.insert(local_bin.clone()) {
                dirs.push(local_bin);
            }
        }
        for sys_dir in system_bin_dirs {
            let p = sys_dir.to_path_buf();
            if seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
        if let Some(home) = home_dir {
            for sub in &UNIX_STANDARD_HOME_BIN_SUBDIRS[1..] {
                let p = home.join(sub);
                if seen.insert(p.clone()) {
                    dirs.push(p);
                }
            }
        }
        if channel == InstallChannel::Npx {
            if let Some(home) = home_dir {
                let fnm_bin = home.join(".fnm/aliases/default/bin");
                if seen.insert(fnm_bin.clone()) {
                    dirs.push(fnm_bin);
                }
            }
            for keg_bin in collect_homebrew_keg_node_bin_dirs(homebrew_opt_dirs) {
                if seen.insert(keg_bin.clone()) {
                    dirs.push(keg_bin);
                }
            }
            if let Some(home) = home_dir {
                for nvm_bin in collect_nvm_node_bin_dirs(home) {
                    if seen.insert(nvm_bin.clone()) {
                        dirs.push(nvm_bin);
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (home_dir, system_bin_dirs, homebrew_opt_dirs);

    for dir in dirs {
        if !dir.is_dir() || is_dir_world_writable(&dir) {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn resolve_upgrade_executable_with_env(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let sys_dirs: Vec<&Path> = UNIX_STANDARD_SYSTEM_BIN_DIRS
            .iter()
            .map(Path::new)
            .collect();
        let opt_dirs: Vec<&Path> = UNIX_HOMEBREW_OPT_DIRS.iter().map(Path::new).collect();
        resolve_upgrade_executable_with_roots(channel, path_env, home_dir, &sys_dirs, &opt_dirs)
    }
    #[cfg(not(unix))]
    {
        resolve_upgrade_executable_with_roots(channel, path_env, home_dir, &[], &[])
    }
}

pub fn resolve_upgrade_executable(channel: InstallChannel) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH");
    let home = fs_safe::default_home_dir();
    resolve_upgrade_executable_with_env(channel, path_env.as_deref(), home.as_deref())
}

#[cfg(test)]
fn resolve_upgrade_plan_with_roots(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
    system_bin_dirs: &[&Path],
    homebrew_opt_dirs: &[&Path],
) -> Option<(InstallChannel, PathBuf)> {
    for &runner in channel.preferred_upgrade_runners() {
        if let Some(exe) = resolve_upgrade_executable_with_roots(
            runner,
            path_env,
            home_dir,
            system_bin_dirs,
            homebrew_opt_dirs,
        ) {
            return Some((runner, exe));
        }
    }
    None
}

pub fn resolve_upgrade_plan_with_env(
    channel: InstallChannel,
    path_env: Option<&OsStr>,
    home_dir: Option<&Path>,
) -> Option<(InstallChannel, PathBuf)> {
    for &runner in channel.preferred_upgrade_runners() {
        if let Some(exe) = resolve_upgrade_executable_with_env(runner, path_env, home_dir) {
            return Some((runner, exe));
        }
    }
    None
}

pub fn resolve_upgrade_plan(channel: InstallChannel) -> Option<(InstallChannel, PathBuf)> {
    let path_env = std::env::var_os("PATH");
    let home = fs_safe::default_home_dir();
    resolve_upgrade_plan_with_env(channel, path_env.as_deref(), home.as_deref())
}

fn missing_upgrade_runners_label(channel: InstallChannel) -> String {
    let runners = channel.preferred_upgrade_runners();
    match runners {
        [] => channel.as_str().to_string(),
        [only] => only.as_str().to_string(),
        many => many
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(" or "),
    }
}

pub fn build_child_path(resolved_exe: &Path, inherited_path: Option<&OsStr>) -> Option<OsString> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(parent) = resolved_exe.parent()
        && !parent.as_os_str().is_empty()
        && seen.insert(parent.to_path_buf())
    {
        dirs.push(parent.to_path_buf());
    }

    #[cfg(unix)]
    {
        for sys_dir in UNIX_STANDARD_SYSTEM_BIN_DIRS {
            let p = PathBuf::from(sys_dir);
            if p.is_dir() && !is_dir_world_writable(&p) && seen.insert(p.clone()) {
                dirs.push(p);
            }
        }
    }

    if let Some(raw) = inherited_path {
        for dir in std::env::split_paths(raw) {
            if !dir.as_os_str().is_empty() && seen.insert(dir.clone()) {
                dirs.push(dir);
            }
        }
    }

    std::env::join_paths(dirs).ok()
}

pub fn build_upgrade_command(
    resolved_exe: &Path,
    channel: InstallChannel,
    config_path: &Path,
    working_dir: &Path,
    inherited_path: Option<&OsStr>,
    current_env: impl IntoIterator<Item = (OsString, OsString)>,
) -> Command {
    let mut cmd = Command::new(resolved_exe);
    // Always pin an explicit live, owned working directory (runtime_data_dir):
    // Antigravity launches sidecars inside the plugin directory, which atomic
    // installs/upgrades unlink while the sidecar stays running — inheriting a
    // deleted cwd causes Node/npx `uv_cwd` ENOENT (exit 7) and could also pick
    // up unrelated workspace `.npmrc` / `pyproject.toml` files.
    cmd.current_dir(working_dir);
    cmd.args(channel_upgrade_args(channel));

    let default_cfg = default_config_path().ok();
    let default_plugins = default_plugins_dir().ok();
    let mut non_default_plugins_dir: Option<OsString> = None;

    for (key, val) in current_env {
        let key_str = key.to_string_lossy();
        if key_str == "AGY_PLUGINS_DIR" {
            let is_default = default_plugins
                .as_ref()
                .is_some_and(|def| Path::new(&val) == def.as_path());
            if !is_default && !val.is_empty() {
                non_default_plugins_dir = Some(val);
            } else {
                cmd.env_remove(&key);
            }
            continue;
        }
        if SCRUBBED_ENV_PREFIXES
            .iter()
            .any(|prefix| key_str.starts_with(prefix))
            || SCRUBBED_EXACT_ENV_VARS
                .iter()
                .any(|exact| key_str == *exact)
        {
            cmd.env_remove(&key);
        }
    }

    for exact in SCRUBBED_EXACT_ENV_VARS {
        cmd.env_remove(exact);
    }

    let is_default_cfg = default_cfg
        .as_ref()
        .is_some_and(|def| def.as_path() == config_path);
    if !is_default_cfg {
        cmd.env(CONFIG_PATH_ENV_VAR, config_path);
    }
    if let Some(plugins_dir) = non_default_plugins_dir {
        cmd.env("AGY_PLUGINS_DIR", plugins_dir);
    }

    if let Some(child_path) = build_child_path(resolved_exe, inherited_path) {
        cmd.env("PATH", child_path);
    }

    if channel == InstallChannel::Npx {
        // Force npm/arborist to revalidate cached packuments against the registry so
        // an up-to-date abbreviated packument (`latest = X.Y.Z`) never collides with
        // a stale locally-cached full packument in `~/.npm/_cacache` (`ETARGET`).
        cmd.env("npm_config_prefer_online", "true");
    }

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

/// Result of a single upstream version check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchVersionOutcome {
    Modified {
        latest_version: String,
        etag: Option<String>,
    },
    NotModified {
        etag: Option<String>,
    },
}

/// Classified error from an upstream version check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchVersionError {
    pub kind: CheckErrorKind,
    pub message: String,
}

pub type FetchVersionFuture<'a> =
    Pin<Box<dyn Future<Output = Result<FetchVersionOutcome, FetchVersionError>> + Send + 'a>>;

/// Injectable upstream version fetcher abstraction (production HTTP client vs. deterministic mock).
pub trait VersionFetcher: Send + Sync {
    fn fetch_latest<'a>(
        &'a self,
        channel: InstallChannel,
        if_none_match: Option<&'a str>,
        wall_now_ms: u64,
    ) -> FetchVersionFuture<'a>;
}

/// Dedicated zero-idle-pool, zero-redirect, S3/S4-compliant HTTP version fetcher.
#[derive(Debug, Clone)]
pub struct HttpVersionFetcher {
    client: reqwest::Client,
    npm_url: String,
    pypi_url: String,
    github_api_url: String,
    github_web_url: String,
}

impl HttpVersionFetcher {
    pub fn new(
        user_agent: &str,
        npm_url: String,
        pypi_url: String,
        github_api_url: String,
        github_web_url: String,
    ) -> Result<Self, String> {
        let builder = reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(REGISTRY_CONNECT_TIMEOUT)
            .timeout(REGISTRY_REQUEST_TIMEOUT)
            .user_agent(user_agent);

        #[cfg(debug_assertions)]
        let builder = if [&npm_url, &pypi_url, &github_api_url, &github_web_url]
            .iter()
            .any(|u| is_loopback_http_url(u))
        {
            builder.no_proxy()
        } else {
            builder
        };

        let client = builder
            .build()
            .map_err(|err| format!("failed to build update HTTP client: {err}"))?;

        Ok(Self {
            client,
            npm_url,
            pypi_url,
            github_api_url,
            github_web_url,
        })
    }

    async fn fetch_npm(
        &self,
        if_none_match: Option<&str>,
        wall_now_ms: u64,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.npm_url, &["registry.npmjs.org"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;
        fetch_json_endpoint(
            &self.client,
            &self.npm_url,
            NPM_ACCEPT_HEADER,
            if_none_match,
            MAX_NPM_RESPONSE_BYTES,
            wall_now_ms,
            parse_npm_version,
        )
        .await
    }

    async fn fetch_pypi(
        &self,
        if_none_match: Option<&str>,
        wall_now_ms: u64,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.pypi_url, &["pypi.org"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;
        fetch_json_endpoint(
            &self.client,
            &self.pypi_url,
            PYPI_SIMPLE_ACCEPT_HEADER,
            if_none_match,
            MAX_PYPI_RESPONSE_BYTES,
            wall_now_ms,
            parse_pypi_version,
        )
        .await
    }

    async fn fetch_github(
        &self,
        if_none_match: Option<&str>,
        wall_now_ms: u64,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.github_api_url, &["api.github.com"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;

        let mut req = self
            .client
            .get(&self.github_api_url)
            .header(http::header::ACCEPT, GITHUB_API_ACCEPT_HEADER);
        if let Some(etag) = if_none_match {
            req = req.header(http::header::IF_NONE_MATCH, etag);
        }

        let resp = req.send().await.map_err(|err| FetchVersionError {
            kind: CheckErrorKind::TransientOffline,
            message: format!("registry request failed: {err}"),
        })?;

        let status = resp.status();
        let etag = extract_response_etag(&resp);

        if status == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(FetchVersionOutcome::NotModified { etag });
        }

        if status == reqwest::StatusCode::FORBIDDEN
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        {
            let primary_err = classify_http_error_response(&resp, wall_now_ms);
            // Mandatory NAT fallback: non-redirect GET github.com/.../releases/latest -> 302 Location.
            if let Ok(fallback) = self.fetch_github_web_redirect_fallback().await {
                return Ok(fallback);
            }
            return Err(primary_err);
        }

        if status != reqwest::StatusCode::OK {
            return Err(classify_http_error_response(&resp, wall_now_ms));
        }

        let body = read_bounded_body(resp, MAX_GITHUB_RESPONSE_BYTES).await?;
        let latest_version =
            parse_github_release_version(&body).map_err(|msg| FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            })?;
        Ok(FetchVersionOutcome::Modified {
            latest_version,
            etag,
        })
    }

    async fn fetch_github_web_redirect_fallback(
        &self,
    ) -> Result<FetchVersionOutcome, FetchVersionError> {
        validate_update_endpoint_url(&self.github_web_url, &["github.com"]).map_err(|msg| {
            FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            }
        })?;

        let resp = self
            .client
            .get(&self.github_web_url)
            .send()
            .await
            .map_err(|err| FetchVersionError {
                kind: CheckErrorKind::TransientOffline,
                message: format!("github web fallback request failed: {err}"),
            })?;

        if resp.status() != reqwest::StatusCode::FOUND {
            return Err(FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: format!("unexpected github web fallback status {}", resp.status()),
            });
        }

        let location = resp
            .headers()
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: "missing Location header in github 302 fallback".to_string(),
            })?;

        let latest_version =
            parse_github_redirect_location(location).map_err(|msg| FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: msg,
            })?;

        Ok(FetchVersionOutcome::Modified {
            latest_version,
            etag: None,
        })
    }
}

impl VersionFetcher for HttpVersionFetcher {
    fn fetch_latest<'a>(
        &'a self,
        channel: InstallChannel,
        if_none_match: Option<&'a str>,
        wall_now_ms: u64,
    ) -> FetchVersionFuture<'a> {
        Box::pin(async move {
            match channel {
                InstallChannel::Npx => self.fetch_npm(if_none_match, wall_now_ms).await,
                InstallChannel::Uvx => self.fetch_pypi(if_none_match, wall_now_ms).await,
                InstallChannel::Direct | InstallChannel::Local => {
                    self.fetch_github(if_none_match, wall_now_ms).await
                }
            }
        })
    }
}

fn is_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("http://127.0.0.1:")
        || trimmed.starts_with("http://127.0.0.1/")
        || trimmed.starts_with("http://localhost:")
        || trimmed.starts_with("http://localhost/")
}

pub fn validate_update_endpoint_url(url: &str, allowed_hosts: &[&str]) -> Result<(), String> {
    validate_upstream_url(url).map_err(|err| format!("invalid update endpoint URL: {err}"))?;
    let parsed =
        reqwest::Url::parse(url).map_err(|err| format!("invalid update endpoint URL: {err}"))?;
    let host = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "update endpoint URL missing host".to_string())?;

    if parsed.scheme() == "https" && allowed_hosts.iter().any(|h| *h == host) {
        return Ok(());
    }

    #[cfg(debug_assertions)]
    if parsed.scheme() == "http" && matches!(host.as_str(), "127.0.0.1" | "localhost") {
        return Ok(());
    }

    Err(format!(
        "update endpoint host '{host}' is not in the S3 allow-list"
    ))
}

fn extract_response_etag(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get(http::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_etag)
}

fn classify_http_error_response(resp: &reqwest::Response, wall_now_ms: u64) -> FetchVersionError {
    let status = resp.status();
    let retry_after_hdr = resp
        .headers()
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok());
    let reset_hdr = resp
        .headers()
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok());
    let remaining_zero = resp
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "0");

    let is_rate_limited = status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || (status == reqwest::StatusCode::FORBIDDEN
            && (remaining_zero || retry_after_hdr.is_some() || reset_hdr.is_some()));

    if is_rate_limited {
        let retry_after = parse_rate_limit_delay(retry_after_hdr, reset_hdr, wall_now_ms);
        return FetchVersionError {
            kind: CheckErrorKind::RateLimited { retry_after },
            message: format!("registry rate limited ({status})"),
        };
    }

    FetchVersionError {
        kind: CheckErrorKind::UpstreamError,
        message: format!("unexpected registry HTTP status {status}"),
    }
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, FetchVersionError> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| FetchVersionError {
        kind: CheckErrorKind::TransientOffline,
        message: format!("failed reading registry response: {err}"),
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(FetchVersionError {
                kind: CheckErrorKind::UpstreamError,
                message: format!("registry response exceeds {max_bytes} byte limit"),
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn fetch_json_endpoint(
    client: &reqwest::Client,
    url: &str,
    accept_header: &str,
    if_none_match: Option<&str>,
    max_bytes: usize,
    wall_now_ms: u64,
    parser: fn(&[u8]) -> Result<String, String>,
) -> Result<FetchVersionOutcome, FetchVersionError> {
    let mut req = client.get(url).header(http::header::ACCEPT, accept_header);
    if let Some(etag) = if_none_match {
        req = req.header(http::header::IF_NONE_MATCH, etag);
    }

    let resp = req.send().await.map_err(|err| FetchVersionError {
        kind: CheckErrorKind::TransientOffline,
        message: format!("registry request failed: {err}"),
    })?;

    let status = resp.status();
    let etag = extract_response_etag(&resp);

    if status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(FetchVersionOutcome::NotModified { etag });
    }
    if status != reqwest::StatusCode::OK {
        return Err(classify_http_error_response(&resp, wall_now_ms));
    }

    let body = read_bounded_body(resp, max_bytes).await?;
    let latest_version = parser(&body).map_err(|msg| FetchVersionError {
        kind: CheckErrorKind::UpstreamError,
        message: msg,
    })?;

    Ok(FetchVersionOutcome::Modified {
        latest_version,
        etag,
    })
}

fn parse_strict_stable_semver(raw: &str) -> Result<SemVer, String> {
    let parsed =
        SemVer::parse(raw).map_err(|err| format!("invalid remote version '{raw}': {err}"))?;
    if parsed.is_prerelease() {
        return Err(format!("ignoring remote prerelease version '{parsed}'"));
    }
    Ok(parsed)
}

pub fn parse_npm_version(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|err| format!("invalid registry JSON: {err}"))?;
    let raw_version = value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing npm .version string".to_string())?;
    Ok(parse_strict_stable_semver(raw_version)?.to_string())
}

fn is_pep691_file_yanked(yanked: Option<&serde_json::Value>) -> bool {
    match yanked {
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::Bool(false)) => false,
        // Per PEP 691, `yanked` may be `true` OR a string carrying the yank reason.
        // Treat any non-false / non-null value as yanked (fail closed).
        Some(_) => true,
    }
}

fn extract_pypi_filename_version(filename: &str) -> Option<SemVer> {
    let lower = filename.to_ascii_lowercase();
    let rest = if lower.starts_with("agy_companion-") {
        &filename["agy_companion-".len()..]
    } else if lower.starts_with("agy-companion-") {
        &filename["agy-companion-".len()..]
    } else {
        return None;
    };

    let lower_rest = rest.to_ascii_lowercase();
    let version_str = if lower_rest.ends_with(".whl") {
        let stem = &rest[..rest.len() - ".whl".len()];
        let parts: Vec<&str> = stem.split('-').collect();
        if parts.len() >= 4 {
            // Standard PEP 427 wheel: `<ver>[-<build>]-<py>-<abi>-<platform>.whl`.
            // Strip the 3 trailing compatibility tags so hyphenated prereleases like
            // `0.2.0-dev.1-py3-none-any.whl` stay intact and get rejected as prereleases.
            let end = stem.len()
                - parts[parts.len() - 1].len()
                - parts[parts.len() - 2].len()
                - parts[parts.len() - 3].len()
                - 3;
            &stem[..end]
        } else {
            stem.split('-').next()?
        }
    } else if lower_rest.ends_with(".tar.gz") {
        &rest[..rest.len() - ".tar.gz".len()]
    } else if lower_rest.ends_with(".zip") {
        &rest[..rest.len() - ".zip".len()]
    } else {
        return None;
    };

    let parsed = SemVer::parse(version_str).ok()?;
    if parsed.is_prerelease() {
        return None;
    }
    Some(parsed)
}

pub fn parse_pypi_version(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|err| format!("invalid registry JSON: {err}"))?;

    // Primary format: PEP 691 Simple API JSON (`{"files": [...]}`).
    if let Some(files) = value.get("files").and_then(serde_json::Value::as_array) {
        let mut best: Option<SemVer> = None;
        for entry in files {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            if is_pep691_file_yanked(obj.get("yanked")) {
                continue;
            }
            let Some(filename) = obj.get("filename").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if let Some(ver) = extract_pypi_filename_version(filename)
                && best.as_ref().is_none_or(|cur| ver > *cur)
            {
                best = Some(ver);
            }
        }
        return best
            .map(|v| v.to_string())
            .ok_or_else(|| "no non-yanked stable PyPI release found".to_string());
    }

    // Legacy fallback: `/pypi/agy-companion/json` `.info.{version,yanked}` shape
    // (preserves compatibility with existing debug mock registries).
    let info = value
        .get("info")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| "missing PyPI .files array or .info object".to_string())?;
    if is_pep691_file_yanked(info.get("yanked")) {
        return Err("PyPI latest release is yanked".to_string());
    }
    let raw_version = info
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing PyPI .info.version string".to_string())?;
    Ok(parse_strict_stable_semver(raw_version)?.to_string())
}

pub fn parse_github_release_version(body: &[u8]) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|err| format!("invalid GitHub release JSON: {err}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "GitHub release response is not a JSON object".to_string())?;
    if obj.get("draft").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("ignoring GitHub draft release".to_string());
    }
    if obj.get("prerelease").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err("ignoring GitHub prerelease".to_string());
    }
    let raw_tag = obj
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing GitHub .tag_name string".to_string())?;
    let stripped = raw_tag.strip_prefix('v').unwrap_or(raw_tag);
    Ok(parse_strict_stable_semver(stripped)?.to_string())
}

pub fn parse_github_redirect_location(location: &str) -> Result<String, String> {
    let trimmed = location.trim();
    let ver_str = trimmed
        .strip_prefix(GITHUB_RELEASE_TAG_PREFIX)
        .ok_or_else(|| {
            "GitHub 302 Location does not match expected release tag prefix".to_string()
        })?;
    Ok(parse_strict_stable_semver(ver_str)?.to_string())
}

pub fn parse_registry_version(channel: InstallChannel, body: &[u8]) -> Result<String, String> {
    match channel {
        InstallChannel::Npx => parse_npm_version(body),
        InstallChannel::Uvx => parse_pypi_version(body),
        InstallChannel::Direct | InstallChannel::Local => parse_github_release_version(body),
    }
}

pub struct UpdateManagerOptions {
    pub current_version: String,
    pub runtime_data_dir: PathBuf,
    pub config_path: PathBuf,
    pub npm_registry_url: String,
    pub pypi_registry_url: String,
    pub github_api_url: String,
    pub github_web_url: String,
    pub startup_delay: Duration,
    pub heartbeat_interval: Duration,
    pub scheduler_config: SchedulerConfig,
    pub jitter_mode: JitterMode,
    pub upgrade_timeout: Duration,
    pub upgrade_hard_wall_timeout: Duration,
    pub window_b_reconcile_interval: Duration,
    pub disabled_by_env: Option<bool>,
    pub executable_override: Option<Option<PathBuf>>,
    pub default_channel_override: Option<InstallChannel>,
    pub clock: Option<Arc<dyn Clock>>,
    pub fetcher: Option<Arc<dyn VersionFetcher>>,
}

impl std::fmt::Debug for UpdateManagerOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateManagerOptions")
            .field("current_version", &self.current_version)
            .field("runtime_data_dir", &self.runtime_data_dir)
            .field("config_path", &self.config_path)
            .field("npm_registry_url", &self.npm_registry_url)
            .field("pypi_registry_url", &self.pypi_registry_url)
            .field("github_api_url", &self.github_api_url)
            .field("github_web_url", &self.github_web_url)
            .field("startup_delay", &self.startup_delay)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("scheduler_config", &self.scheduler_config)
            .field("jitter_mode", &self.jitter_mode)
            .field("upgrade_timeout", &self.upgrade_timeout)
            .field("upgrade_hard_wall_timeout", &self.upgrade_hard_wall_timeout)
            .field("disabled_by_env", &self.disabled_by_env)
            .field("default_channel_override", &self.default_channel_override)
            .finish()
    }
}

impl UpdateManagerOptions {
    pub fn for_paths(config_path: PathBuf, runtime_data_dir: PathBuf) -> Self {
        let npm_registry_url = resolve_registry_url_override(
            #[cfg(debug_assertions)]
            Some(TEST_NPM_REGISTRY_URL_ENV),
            #[cfg(not(debug_assertions))]
            None,
            NPM_REGISTRY_LATEST_URL,
        );
        let pypi_registry_url = resolve_registry_url_override(
            #[cfg(debug_assertions)]
            Some(TEST_PYPI_REGISTRY_URL_ENV),
            #[cfg(not(debug_assertions))]
            None,
            PYPI_SIMPLE_JSON_URL,
        );
        let github_api_url = resolve_registry_url_override(
            #[cfg(debug_assertions)]
            Some(TEST_GITHUB_API_URL_ENV),
            #[cfg(not(debug_assertions))]
            None,
            GITHUB_RELEASES_LATEST_API_URL,
        );
        let github_web_url = resolve_registry_url_override(
            #[cfg(debug_assertions)]
            Some(TEST_GITHUB_WEB_URL_ENV),
            #[cfg(not(debug_assertions))]
            None,
            GITHUB_RELEASES_LATEST_WEB_URL,
        );
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            runtime_data_dir,
            config_path,
            npm_registry_url,
            pypi_registry_url,
            github_api_url,
            github_web_url,
            startup_delay: DEFAULT_STARTUP_DELAY,
            heartbeat_interval: HEARTBEAT_INTERVAL,
            scheduler_config: SchedulerConfig::default(),
            jitter_mode: JitterMode::Random,
            upgrade_timeout: DEFAULT_UPGRADE_TIMEOUT,
            upgrade_hard_wall_timeout: UPGRADE_HARD_WALL_TIMEOUT,
            window_b_reconcile_interval: WINDOW_B_RECONCILE_INTERVAL,
            disabled_by_env: None,
            executable_override: None,
            default_channel_override: None,
            clock: None,
            fetcher: None,
        }
    }
}

fn resolve_registry_url_override(env_var: Option<&str>, default_url: &str) -> String {
    if let Some(var_name) = env_var
        && let Ok(raw) = std::env::var(var_name)
    {
        let trimmed = raw.trim();
        if is_loopback_http_url(trimmed) && validate_upstream_url(trimmed).is_ok() {
            return trimmed.to_string();
        }
    }
    default_url.to_string()
}

fn infer_default_channel(override_ch: Option<InstallChannel>) -> InstallChannel {
    if let Some(ch) = override_ch {
        return ch;
    }
    let env_channel = std::env::var(INSTALL_CHANNEL_ENV_VAR).ok();
    let current_exe = std::env::current_exe().ok();
    let virtual_env = std::env::var("VIRTUAL_ENV").ok();
    let npm_execpath = std::env::var("npm_execpath").ok();
    infer_runtime_install_channel(
        env_channel.as_deref(),
        current_exe.as_deref(),
        virtual_env.as_deref(),
        npm_execpath.as_deref(),
    )
}

enum LoadedDiskState {
    Loaded(UpdateState),
    Absent,
    Recovered { state: UpdateState, reason: String },
    UnsafeFile(String),
}

fn load_disk_state_with_recovery(
    state_path: &Path,
    default_channel: InstallChannel,
) -> LoadedDiskState {
    match load_update_state(state_path) {
        Ok(Some(state)) => LoadedDiskState::Loaded(state),
        Ok(None) => LoadedDiskState::Absent,
        Err(
            err @ CoreError::Fs(FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. }),
        ) => LoadedDiskState::UnsafeFile(err.to_string()),
        Err(err) => {
            let recovered = match extract_install_channel_best_effort(state_path) {
                Ok(Some(ch)) => ch,
                Ok(None) => default_channel,
                Err(
                    fs_err @ CoreError::Fs(
                        FsError::SymlinkRejected { .. } | FsError::NotRegularFile { .. },
                    ),
                ) => return LoadedDiskState::UnsafeFile(fs_err.to_string()),
                Err(_) => default_channel,
            };
            LoadedDiskState::Recovered {
                state: UpdateState::new(recovered),
                reason: err.to_string(),
            }
        }
    }
}

struct CheckingGuard<'a>(&'a AtomicBool);

impl Drop for CheckingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct LocalUpgradeWaiterGuard<'a>(&'a AtomicBool);

impl Drop for LocalUpgradeWaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct ManagerInner {
    state: UpdateState,
    scheduler: UpdateScheduler,
    state_stamp: FileStamp,
    last_stamp_check_mono: Option<Duration>,
    cached_can_one_click: bool,
    reconciled_upgraded: bool,
    last_manual_cooldown_remaining_secs: Option<u64>,
    last_logged_error_key: Option<(u32, Option<CheckBackoffKind>)>,
    logged_corrupt_recovery: bool,
    external_upgrade_lock_missing_since: Option<Duration>,
}

pub struct UpdateManager {
    options: UpdateManagerOptions,
    clock: Arc<dyn Clock>,
    fetcher: Arc<dyn VersionFetcher>,
    inner: RwLock<ManagerInner>,
    check_mutex: tokio::sync::Mutex<()>,
    upgrade_mutex: tokio::sync::Mutex<()>,
    nudge_notify: tokio::sync::Notify,
    pending_trigger: AtomicU8,
    cached_config_auto_check_enabled: AtomicBool,
    checking: AtomicBool,
    local_upgrade_waiter_active: AtomicBool,
}

impl UpdateManager {
    pub fn new(options: UpdateManagerOptions) -> Result<Self, String> {
        let clock: Arc<dyn Clock> = options
            .clock
            .clone()
            .unwrap_or_else(|| Arc::new(SystemClock::new()));

        let fetcher: Arc<dyn VersionFetcher> = match options.fetcher.clone() {
            Some(f) => f,
            None => Arc::new(HttpVersionFetcher::new(
                &format!("agy-companion/{}", options.current_version),
                options.npm_registry_url.clone(),
                options.pypi_registry_url.clone(),
                options.github_api_url.clone(),
                options.github_web_url.clone(),
            )?),
        };

        let default_channel = infer_default_channel(options.default_channel_override);
        let state_path = update_state_path(&options.runtime_data_dir);
        let lock_path = options.runtime_data_dir.join(UPGRADE_LOCK_FILENAME);

        let mut logged_corrupt_recovery = false;
        let mut state = match load_disk_state_with_recovery(&state_path, default_channel) {
            LoadedDiskState::Loaded(s) => s,
            LoadedDiskState::Absent => UpdateState::new(default_channel),
            LoadedDiskState::Recovered { state, reason } => {
                tracing::warn!(
                    path = %state_path.display(),
                    channel = %state.install_channel,
                    reason = %sanitize_error_message(&reason),
                    "update-state.json unreadable or unsupported schema; recovered install_channel and reset cache"
                );
                logged_corrupt_recovery = true;
                state
            }
            LoadedDiskState::UnsafeFile(reason) => {
                return Err(format!("refusing unsafe update-state.json: {reason}"));
            }
        };

        let wall_now_ms = clock.wall_now_ms();
        let mono_now = clock.mono_now();
        let scheduler = UpdateScheduler::with_jitter_mode(
            options.scheduler_config.clone(),
            wall_now_ms,
            mono_now,
            options.jitter_mode,
        );
        scheduler.clamp_future_timestamps(&mut state, wall_now_ms);

        let mut reconciled_upgraded = false;
        let max_wall_age_ms = duration_to_ms_u64(options.upgrade_hard_wall_timeout);

        if let Some(ref mut last) = state.last_upgrade
            && last.outcome == UpgradeOutcome::Upgrading
        {
            if version_reached_target(&options.current_version, &last.target_version) {
                last.outcome = UpgradeOutcome::Succeeded;
                last.finished_at_ms = Some(wall_now_ms);
                last.error = None;
                reconciled_upgraded = true;
                remove_upgrade_lock(&lock_path);
                if let Ok(_state_lock) = UpdateStateLock::acquire(&options.runtime_data_dir) {
                    let _ = save_update_state(&state_path, &state);
                }
            } else {
                let lock_active = read_upgrade_lock(&lock_path).is_some_and(|lock| {
                    is_upgrade_lock_active(&lock, wall_now_ms, max_wall_age_ms, default_inspect_pid)
                });
                if !lock_active {
                    last.outcome = UpgradeOutcome::Failed;
                    last.finished_at_ms = Some(wall_now_ms);
                    last.error = Some(sanitize_error_message("previous upgrade did not complete"));
                    remove_upgrade_lock(&lock_path);
                    if let Ok(_state_lock) = UpdateStateLock::acquire(&options.runtime_data_dir) {
                        let _ = save_update_state(&state_path, &state);
                    }
                }
            }
        }

        let state_stamp = fs_safe::inspect_file_stamp(&state_path);
        let cached_can_one_click =
            compute_can_one_click(state.install_channel, &options.executable_override);
        let initial_config_auto_check = Config::load_or_default(&options.config_path)
            .ok()
            .is_none_or(|c| c.updates_enabled());

        Ok(Self {
            options,
            clock,
            fetcher,
            inner: RwLock::new(ManagerInner {
                state,
                scheduler,
                state_stamp,
                last_stamp_check_mono: Some(mono_now),
                cached_can_one_click,
                reconciled_upgraded,
                last_manual_cooldown_remaining_secs: None,
                last_logged_error_key: None,
                logged_corrupt_recovery,
                external_upgrade_lock_missing_since: None,
            }),
            check_mutex: tokio::sync::Mutex::new(()),
            upgrade_mutex: tokio::sync::Mutex::new(()),
            nudge_notify: tokio::sync::Notify::new(),
            pending_trigger: AtomicU8::new(TRIGGER_NONE),
            cached_config_auto_check_enabled: AtomicBool::new(initial_config_auto_check),
            checking: AtomicBool::new(false),
            local_upgrade_waiter_active: AtomicBool::new(false),
        })
    }

    fn state_path(&self) -> PathBuf {
        update_state_path(&self.options.runtime_data_dir)
    }

    fn lock_path(&self) -> PathBuf {
        self.options.runtime_data_dir.join(UPGRADE_LOCK_FILENAME)
    }

    fn log_path(&self) -> PathBuf {
        self.options.runtime_data_dir.join(UPGRADE_LOG_FILENAME)
    }

    /// Returns `true` when `AGY_COMPANION_NO_UPDATE_CHECK` or `CI` hard kill-switch is active.
    pub fn auto_check_disabled_by_env(&self) -> bool {
        self.options
            .disabled_by_env
            .unwrap_or_else(is_update_check_disabled_by_env)
    }

    /// Returns `true` when automatic background update checks are enabled for `cfg`
    /// (or cached config when `cfg` is `None`), honoring the env kill-switch first.
    pub fn auto_check_enabled_for_config(&self, cfg: Option<&Config>) -> bool {
        if self.auto_check_disabled_by_env() {
            return false;
        }
        match cfg {
            Some(c) => c.updates_enabled(),
            None => self
                .cached_config_auto_check_enabled
                .load(Ordering::Acquire),
        }
    }

    /// Updates cached config opt-out live (called by `save_settings` in PR 3).
    /// Re-enabling nudges an immediate check if due; disabling cancels pending wake/retry timers.
    pub fn notify_config_auto_check_changed(&self, enabled: bool) {
        self.cached_config_auto_check_enabled
            .store(enabled, Ordering::Release);
        if enabled {
            self.nudge_if_due(CheckTrigger::ConfigReenabled);
        } else {
            {
                let mut inner = self
                    .inner
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                inner.scheduler.cancel_pending_timers();
            }
            self.nudge_notify.notify_one();
        }
    }

    pub fn checking(&self) -> bool {
        self.checking.load(Ordering::Acquire)
    }

    pub fn check_error(&self) -> Option<String> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.state.last_check_error.clone()
    }

    pub fn last_attempt_at_ms(&self) -> Option<u64> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.state.last_attempt_at_ms
    }

    pub fn manual_cooldown_remaining_secs(&self) -> Option<u64> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.last_manual_cooldown_remaining_secs
    }

    /// Non-blocking, lock-free O(1) wakeup signal for the background scheduler loop.
    pub fn nudge_if_due(&self, trigger: CheckTrigger) {
        if self.auto_check_disabled_by_env() {
            return;
        }
        let prio = trigger_to_priority(trigger);
        if prio != TRIGGER_NONE {
            self.pending_trigger.fetch_max(prio, Ordering::AcqRel);
            self.nudge_notify.notify_one();
        }
    }

    fn take_pending_trigger(&self) -> Option<CheckTrigger> {
        let raw = self.pending_trigger.swap(TRIGGER_NONE, Ordering::AcqRel);
        priority_to_trigger(raw)
    }

    fn resolve_upgrade_plan_for_channel(
        &self,
        channel: InstallChannel,
    ) -> Option<(InstallChannel, PathBuf)> {
        let default_runner = *channel.preferred_upgrade_runners().first()?;
        match &self.options.executable_override {
            Some(Some(path)) => Some((default_runner, path.clone())),
            Some(None) => None,
            None => resolve_upgrade_plan(channel),
        }
    }

    /// Resolves the upstream registry channel to query for new versions.
    ///
    /// `npx` and `uvx` always check their own registry. `direct` and `local` align
    /// with the package runner that one-click upgrades will actually invoke (`npx`
    /// -> npm, `uvx` -> PyPI), falling back to GitHub Releases only when neither
    /// runner is present on a safe `PATH`. This eliminates false-positive upgrades
    /// during the post-release window where GitHub Releases is live before npm/PyPI.
    fn effective_check_channel(&self, install_channel: InstallChannel) -> InstallChannel {
        match install_channel {
            InstallChannel::Npx | InstallChannel::Uvx => install_channel,
            InstallChannel::Direct | InstallChannel::Local => self
                .resolve_upgrade_plan_for_channel(install_channel)
                .map(|(runner, _)| runner)
                .unwrap_or(install_channel),
        }
    }

    fn build_snapshot_from_inner(
        &self,
        inner: &ManagerInner,
        env_disabled: bool,
        config_auto_check_enabled: bool,
        manual_cooldown_remaining_secs: Option<u64>,
    ) -> UpdateStatusSnapshot {
        let channel = inner.state.install_channel;
        let can_one_click = channel.supports_one_click() && inner.cached_can_one_click;
        let fallback_command = channel.fallback_command().to_string();
        let current_version = self.options.current_version.clone();
        let latest_version = inner.state.latest_version.clone();
        let checked_at_ms = inner.state.checked_at_ms;
        let last_attempt_at_ms = inner.state.last_attempt_at_ms;

        if env_disabled {
            return UpdateStatusSnapshot {
                state: UpdateLifecycleState::Disabled,
                channel,
                current_version,
                latest_version,
                can_one_click_upgrade: can_one_click,
                fallback_command,
                checked_at_ms,
                error: None,
                checking: false,
                check_error: None,
                last_attempt_at_ms,
                manual_cooldown_remaining_secs: None,
                auto_check_enabled: false,
                auto_check_disabled_by_env: true,
            };
        }

        let mut error = None;
        let lifecycle = if let Some(ref last) = inner.state.last_upgrade {
            match last.outcome {
                UpgradeOutcome::Upgrading => UpdateLifecycleState::Upgrading,
                UpgradeOutcome::Succeeded if inner.reconciled_upgraded => {
                    if latest_version.as_deref().is_some_and(|lv| {
                        version_is_newer(lv, &current_version)
                            && version_is_newer(lv, &last.target_version)
                    }) {
                        UpdateLifecycleState::Available
                    } else {
                        UpdateLifecycleState::Upgraded
                    }
                }
                UpgradeOutcome::Failed => {
                    let latest_newer = latest_version
                        .as_deref()
                        .is_some_and(|lv| version_is_newer(lv, &current_version));
                    if latest_newer
                        || !version_reached_target(&current_version, &last.target_version)
                    {
                        error = last.error.as_deref().map(sanitize_error_message);
                        UpdateLifecycleState::Failed
                    } else {
                        UpdateLifecycleState::UpToDate
                    }
                }
                UpgradeOutcome::Succeeded => {
                    if latest_version
                        .as_deref()
                        .is_some_and(|lv| version_is_newer(lv, &current_version))
                    {
                        UpdateLifecycleState::Available
                    } else {
                        UpdateLifecycleState::UpToDate
                    }
                }
            }
        } else if latest_version
            .as_deref()
            .is_some_and(|lv| version_is_newer(lv, &current_version))
        {
            UpdateLifecycleState::Available
        } else {
            UpdateLifecycleState::UpToDate
        };

        UpdateStatusSnapshot {
            state: lifecycle,
            channel,
            current_version,
            latest_version,
            can_one_click_upgrade: can_one_click,
            fallback_command,
            checked_at_ms,
            error,
            checking: self.checking.load(Ordering::Acquire),
            check_error: inner
                .state
                .last_check_error
                .as_deref()
                .map(sanitize_error_message),
            last_attempt_at_ms,
            manual_cooldown_remaining_secs,
            auto_check_enabled: config_auto_check_enabled,
            auto_check_disabled_by_env: false,
        }
    }

    /// Zero-I/O hot-path status snapshot synchronized with `cfg.updates_enabled()`.
    pub fn snapshot_for_config(&self, cfg: &Config) -> UpdateStatusSnapshot {
        let config_auto = cfg.updates_enabled();
        self.cached_config_auto_check_enabled
            .store(config_auto, Ordering::Release);
        let env_disabled = self.auto_check_disabled_by_env();
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.build_snapshot_from_inner(&inner, env_disabled, config_auto, None)
    }

    /// Zero-I/O hot-path status snapshot from in-memory state.
    pub fn get_status(&self) -> UpdateStatusSnapshot {
        let env_disabled = self.auto_check_disabled_by_env();
        let config_auto = self
            .cached_config_auto_check_enabled
            .load(Ordering::Acquire);
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.build_snapshot_from_inner(&inner, env_disabled, config_auto, None)
    }

    /// Preserves `#118` convergence auto-dismiss behavior: clears `Upgraded` once the panel
    /// reloads on a converged binary (`current_version >= target_version`), while preserving
    /// `Upgraded` on unconverged binaries (e.g. Windows prior to quit-and-reopen).
    pub fn acknowledge_panel_loaded(&self) {
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.reconciled_upgraded
            && inner.state.last_upgrade.as_ref().is_none_or(|last| {
                version_reached_target(&self.options.current_version, &last.target_version)
            })
        {
            inner.reconciled_upgraded = false;
        }
    }

    fn needs_external_upgrade_reconcile(&self) -> bool {
        if self.local_upgrade_waiter_active.load(Ordering::Acquire) {
            return false;
        }
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner
            .state
            .last_upgrade
            .as_ref()
            .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading)
    }

    fn next_scheduled_mono(&self) -> Option<Duration> {
        let inner = self
            .inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.scheduler.next_scheduled_mono()
    }

    async fn refresh_cached_runtime_metadata(&self) {
        let config_path = self.options.config_path.clone();
        let channel = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.state.install_channel
        };
        let exe_override = self.options.executable_override.clone();

        if let Ok((cfg_auto, can_one_click)) = tokio::task::spawn_blocking(move || {
            let cfg_auto = Config::load_or_default(&config_path)
                .ok()
                .is_none_or(|c| c.updates_enabled());
            let can_one_click = compute_can_one_click(channel, &exe_override);
            (cfg_auto, can_one_click)
        })
        .await
        {
            self.cached_config_auto_check_enabled
                .store(cfg_auto, Ordering::Release);
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.state.install_channel == channel {
                inner.cached_can_one_click = can_one_click;
            }
        }
    }

    async fn reload_state_from_disk_if_changed(&self, throttle_ui_activity: bool) {
        let mono_now = self.clock.mono_now();
        let (prev_stamp, prev_channel) = {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if throttle_ui_activity
                && inner
                    .last_stamp_check_mono
                    .is_some_and(|last| mono_now.saturating_sub(last) < UI_ACTIVITY_STAMP_THROTTLE)
            {
                return;
            }
            inner.last_stamp_check_mono = Some(mono_now);
            (inner.state_stamp.clone(), inner.state.install_channel)
        };

        let state_path = self.state_path();
        let default_channel = infer_default_channel(self.options.default_channel_override);
        let exe_override = self.options.executable_override.clone();

        let disk_result = tokio::task::spawn_blocking(move || {
            let new_stamp = fs_safe::inspect_file_stamp(&state_path);
            if new_stamp == prev_stamp {
                return None;
            }
            let loaded = load_disk_state_with_recovery(&state_path, default_channel);
            let new_can_one_click = match &loaded {
                LoadedDiskState::Loaded(s) | LoadedDiskState::Recovered { state: s, .. }
                    if s.install_channel != prev_channel =>
                {
                    Some(compute_can_one_click(s.install_channel, &exe_override))
                }
                _ => None,
            };
            Some((new_stamp, loaded, new_can_one_click))
        })
        .await;

        let Ok(Some((new_stamp, loaded, new_can_one_click))) = disk_result else {
            return;
        };

        let wall_now_ms = self.clock.wall_now_ms();
        let mut inner = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.state_stamp = new_stamp;

        match loaded {
            LoadedDiskState::Loaded(mut disk_state) => {
                inner
                    .scheduler
                    .clamp_future_timestamps(&mut disk_state, wall_now_ms);
                apply_reloaded_disk_state(&mut inner, disk_state, new_can_one_click);
                inner.logged_corrupt_recovery = false;
            }
            LoadedDiskState::Absent => {}
            LoadedDiskState::Recovered { mut state, reason } => {
                if !inner.logged_corrupt_recovery {
                    tracing::warn!(
                        channel = %state.install_channel,
                        reason = %sanitize_error_message(&reason),
                        "reloaded unreadable update-state.json; recovered install_channel"
                    );
                    inner.logged_corrupt_recovery = true;
                }
                inner
                    .scheduler
                    .clamp_future_timestamps(&mut state, wall_now_ms);
                apply_reloaded_disk_state(&mut inner, state, new_can_one_click);
            }
            LoadedDiskState::UnsafeFile(reason) => {
                tracing::warn!(
                    reason = %sanitize_error_message(&reason),
                    "refusing to reload unsafe update-state.json"
                );
            }
        }
    }

    async fn reconcile_external_upgrade(&self) {
        if self.local_upgrade_waiter_active.load(Ordering::Acquire) {
            return;
        }

        let state_path = self.state_path();
        let lock_path = self.lock_path();
        let wall_now_ms = self.clock.wall_now_ms();
        let max_wall_age_ms = duration_to_ms_u64(self.options.upgrade_hard_wall_timeout);
        let default_channel = infer_default_channel(self.options.default_channel_override);
        let exe_override = self.options.executable_override.clone();

        let prev_channel = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.state.install_channel
        };

        let probe = tokio::task::spawn_blocking(move || {
            // Read upgrade.lock BEFORE update-state.json so we can never observe a removed
            // lock paired with a pre-commit `Upgrading` state (writer commits terminal state
            // to update-state.json BEFORE removing upgrade.lock).
            let lock_active = read_upgrade_lock(&lock_path).is_some_and(|lock| {
                is_upgrade_lock_active(&lock, wall_now_ms, max_wall_age_ms, default_inspect_pid)
            });
            let stamp = fs_safe::inspect_file_stamp(&state_path);
            let loaded = load_disk_state_with_recovery(&state_path, default_channel);
            let new_can_one_click = match &loaded {
                LoadedDiskState::Loaded(s) | LoadedDiskState::Recovered { state: s, .. }
                    if s.install_channel != prev_channel =>
                {
                    Some(compute_can_one_click(s.install_channel, &exe_override))
                }
                _ => None,
            };
            (stamp, loaded, lock_active, new_can_one_click)
        })
        .await;

        let Ok((stamp, loaded, lock_active, new_can_one_click)) = probe else {
            return;
        };

        let mono_now = self.clock.mono_now();
        let mut persist_patch: Option<(UpdateState, InstallChannel)> = None;
        {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let inner = &mut *guard;
            inner.state_stamp = stamp;

            if let LoadedDiskState::Loaded(mut disk_state) = loaded {
                inner
                    .scheduler
                    .clamp_future_timestamps(&mut disk_state, wall_now_ms);
                apply_reloaded_disk_state(inner, disk_state, new_can_one_click);
            }

            if let Some(ref mut last) = inner.state.last_upgrade
                && last.outcome == UpgradeOutcome::Upgrading
            {
                if version_reached_target(&self.options.current_version, &last.target_version) {
                    last.outcome = UpgradeOutcome::Succeeded;
                    last.finished_at_ms = Some(wall_now_ms);
                    last.error = None;
                    inner.reconciled_upgraded = true;
                    inner.external_upgrade_lock_missing_since = None;
                    persist_patch = Some((inner.state.clone(), inner.state.install_channel));
                } else if lock_active {
                    inner.external_upgrade_lock_missing_since = None;
                } else {
                    let first_missing = *inner
                        .external_upgrade_lock_missing_since
                        .get_or_insert(mono_now);
                    if mono_now.saturating_sub(first_missing) >= EXTERNAL_UPGRADE_DEAD_LOCK_GRACE {
                        last.outcome = UpgradeOutcome::Failed;
                        last.finished_at_ms = Some(wall_now_ms);
                        last.error =
                            Some(sanitize_error_message("previous upgrade did not complete"));
                        inner.reconciled_upgraded = false;
                        inner.external_upgrade_lock_missing_since = None;
                        persist_patch = Some((inner.state.clone(), inner.state.install_channel));
                    }
                }
            } else {
                inner.external_upgrade_lock_missing_since = None;
            }
        }

        if let Some((patch, channel)) = persist_patch {
            let lock_path = self.lock_path();
            let _ = tokio::task::spawn_blocking(move || remove_upgrade_lock(&lock_path)).await;
            self.commit_state_patch_locked(patch, channel, None).await;
        }
    }

    /// Evaluates one trigger against `UpdateScheduler`.
    ///
    /// **CRITICAL:** `check_mutex` is NEVER held while waiting on wake-grace or transient
    /// retry timers — this method returns immediately when `SchedulerAction::Wait` is chosen
    /// so `spawn_background_loop`'s `tokio::select!` owns the sleep and manual checks can
    /// preempt without blocking.
    async fn drive_trigger(&self, trigger: CheckTrigger) {
        if self.auto_check_disabled_by_env() {
            return;
        }

        self.reload_state_from_disk_if_changed(trigger == CheckTrigger::UiActivity)
            .await;

        if !self.auto_check_enabled_for_config(None) {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.scheduler.cancel_pending_timers();
            return;
        }

        let wall_now_ms = self.clock.wall_now_ms();
        let mono_now = self.clock.mono_now();

        let action = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let inner = &mut *guard;
            if inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading)
            {
                return;
            }
            let action = inner
                .scheduler
                .evaluate(trigger, &mut inner.state, wall_now_ms, mono_now);
            let obs = inner.scheduler.last_observation();
            if obs.is_sleep_wake() {
                tracing::info!(
                    observation = ?obs,
                    action = ?action,
                    "detected sleep/wake jump while evaluating update check"
                );
            }
            action
        };

        let SchedulerAction::RunCheck { is_manual: false } = action else {
            return;
        };

        let _check_guard = self.check_mutex.lock().await;
        if self.auto_check_disabled_by_env() || !self.auto_check_enabled_for_config(None) {
            return;
        }

        // Strict lock order: acquire `UpdateCheckLock` FIRST (non-blocking) before any
        // `UpdateStateLock` acquisition or HTTP fetch.
        let runtime_dir = self.options.runtime_data_dir.clone();
        let cross_lock = match tokio::task::spawn_blocking(move || {
            UpdateCheckLock::try_acquire(&runtime_dir)
        })
        .await
        {
            Ok(Ok(Some(lock))) => lock,
            Ok(Ok(None)) => {
                tracing::debug!(
                    "sibling companion process holds update-check.lock; skipping duplicate check"
                );
                return;
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %sanitize_error_message(&err.to_string()),
                    "failed acquiring update-check.lock; skipping automatic update check"
                );
                return;
            }
            Err(_) => return,
        };

        // Reload-before-check: if a sibling window just wrote a fresh check while we raced
        // for the lock, adopt its disk state and make 0 HTTP calls.
        self.reload_state_from_disk_if_changed(false).await;
        let still_due = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now_ms = self.clock.wall_now_ms();
            let upgrading = inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading);
            !upgrading
                && inner.scheduler.is_due(&inner.state, now_ms)
                && !inner.scheduler.is_in_backoff(&inner.state, now_ms)
        };
        if !still_due {
            drop(cross_lock);
            return;
        }

        self.execute_fetch_and_commit(false).await;
        drop(cross_lock);
    }

    pub async fn check_if_due(&self) {
        self.drive_trigger(CheckTrigger::Heartbeat).await;
    }

    /// Manual user-initiated check (`POST /_api/check_update`).
    ///
    /// Remains enabled when `config.check_for_updates == Some(false)` (only blocked by
    /// `AGY_COMPANION_NO_UPDATE_CHECK` / `CI`), bypasses `UpdateCheckLock`, preempts any
    /// pending wake-grace or transient retry wait immediately, and honors manual cooldown.
    pub async fn check_update_manual(&self) -> UpdateStatusSnapshot {
        if self.auto_check_disabled_by_env() {
            return self.get_status();
        }

        let _check_guard = self.check_mutex.lock().await;
        self.reload_state_from_disk_if_changed(false).await;

        let wall_now_ms = self.clock.wall_now_ms();
        let mono_now = self.clock.mono_now();

        let config_auto = self
            .cached_config_auto_check_enabled
            .load(Ordering::Acquire);
        let action = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let inner = &mut *guard;
            if inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading)
            {
                inner.last_manual_cooldown_remaining_secs = None;
                return self.build_snapshot_from_inner(inner, false, config_auto, None);
            }
            let action = inner.scheduler.evaluate(
                CheckTrigger::Manual,
                &mut inner.state,
                wall_now_ms,
                mono_now,
            );
            match action {
                SchedulerAction::ManualCooldown { remaining_secs } => {
                    inner.last_manual_cooldown_remaining_secs = Some(remaining_secs);
                    return self.build_snapshot_from_inner(
                        inner,
                        false,
                        config_auto,
                        Some(remaining_secs),
                    );
                }
                SchedulerAction::RunCheck { is_manual: true } => {
                    inner.last_manual_cooldown_remaining_secs = None;
                    action
                }
                _ => return self.build_snapshot_from_inner(inner, false, config_auto, None),
            }
        };
        debug_assert!(matches!(
            action,
            SchedulerAction::RunCheck { is_manual: true }
        ));

        // Wake the background loop so any cancelled wake-grace/retry sleep drops immediately.
        self.nudge_notify.notify_one();

        self.execute_fetch_and_commit(true).await;
        self.get_status()
    }

    async fn execute_fetch_and_commit(&self, is_manual: bool) {
        let channel = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.state.install_channel
        };
        let check_channel = self.effective_check_channel(channel);
        let if_none_match = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            conditional_etag_for_channel(&inner.state, check_channel).map(str::to_string)
        };

        self.checking.store(true, Ordering::Release);
        let _checking_guard = CheckingGuard(&self.checking);

        let fetch_wall_ms = self.clock.wall_now_ms();
        let fetch_result = self
            .fetcher
            .fetch_latest(check_channel, if_none_match.as_deref(), fetch_wall_ms)
            .await;

        let wall_now_ms = self.clock.wall_now_ms();
        let mono_now = self.clock.mono_now();

        match fetch_result {
            Ok(FetchVersionOutcome::Modified {
                latest_version,
                etag,
            }) => {
                let (state_to_save, discovered_new, cleared_failed_started_at) = {
                    let mut guard = self
                        .inner
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let inner = &mut *guard;
                    if inner.state.install_channel != channel {
                        return;
                    }
                    let prev_latest = inner.state.latest_version.clone();
                    inner.scheduler.record_success_200_for_channel(
                        &mut inner.state,
                        check_channel,
                        latest_version.clone(),
                        etag.as_deref(),
                        wall_now_ms,
                        mono_now,
                        is_manual,
                    );
                    let cleared_failed_started_at = inner
                        .state
                        .last_upgrade
                        .as_ref()
                        .filter(|u| u.outcome == UpgradeOutcome::Failed)
                        .map(|u| u.started_at_ms);
                    if cleared_failed_started_at.is_some() {
                        inner.state.last_upgrade = None;
                    }
                    inner.last_logged_error_key = None;
                    let discovered =
                        version_is_newer(&latest_version, &self.options.current_version)
                            && prev_latest.as_deref() != Some(latest_version.as_str());
                    (inner.state.clone(), discovered, cleared_failed_started_at)
                };

                if discovered_new {
                    tracing::info!(
                        channel = %channel,
                        check_channel = %check_channel,
                        current_version = %self.options.current_version,
                        latest_version = %latest_version,
                        "discovered newer agy-companion release"
                    );
                }
                self.commit_state_patch_locked(state_to_save, channel, cleared_failed_started_at)
                    .await;
            }
            Ok(FetchVersionOutcome::NotModified { etag }) => {
                let state_to_save = {
                    let mut guard = self
                        .inner
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let inner = &mut *guard;
                    if inner.state.install_channel != channel {
                        return;
                    }
                    inner.scheduler.record_success_304_for_channel(
                        &mut inner.state,
                        check_channel,
                        etag.as_deref(),
                        wall_now_ms,
                        mono_now,
                        is_manual,
                    );
                    inner.last_logged_error_key = None;
                    inner.state.clone()
                };
                tracing::info!(
                    channel = %channel,
                    check_channel = %check_channel,
                    "update check returned 304 Not Modified; cache refreshed"
                );
                self.commit_state_patch_locked(state_to_save, channel, None)
                    .await;
            }
            Err(fetch_err) => {
                let (state_to_save, retry_after) = {
                    let mut guard = self
                        .inner
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let inner = &mut *guard;
                    if inner.state.install_channel != channel {
                        return;
                    }
                    let outcome = inner.scheduler.record_failure(
                        &mut inner.state,
                        fetch_err.kind,
                        &fetch_err.message,
                        wall_now_ms,
                        mono_now,
                        is_manual,
                    );
                    let err_key = (inner.state.consecutive_errors, inner.state.backoff_kind);
                    if outcome.should_persist && inner.last_logged_error_key != Some(err_key) {
                        inner.last_logged_error_key = Some(err_key);
                        tracing::warn!(
                            channel = %channel,
                            kind = ?fetch_err.kind,
                            consecutive_errors = inner.state.consecutive_errors,
                            backoff_until_ms = ?outcome.backoff_until_ms,
                            error = %sanitize_error_message(&fetch_err.message),
                            "update check failed; applying persisted backoff"
                        );
                    } else if let Some(delay) = outcome.retry_after {
                        tracing::info!(
                            channel = %channel,
                            retry_in_secs = delay.as_secs(),
                            error = %sanitize_error_message(&fetch_err.message),
                            "transient update check failure; scheduling in-memory retry"
                        );
                    }
                    let patch = if outcome.should_persist {
                        Some(inner.state.clone())
                    } else {
                        None
                    };
                    (patch, outcome.retry_after)
                };

                if let Some(patch) = state_to_save {
                    self.commit_state_patch_locked(patch, channel, None).await;
                }
                if retry_after.is_some() {
                    self.nudge_notify.notify_one();
                }
            }
        }
    }

    async fn commit_state_patch_locked(
        &self,
        local_patch: UpdateState,
        source_channel: InstallChannel,
        cleared_failed_started_at: Option<u64>,
    ) {
        let runtime_dir = self.options.runtime_data_dir.clone();
        let state_path = self.state_path();
        let default_channel = infer_default_channel(self.options.default_channel_override);
        let exe_override = self.options.executable_override.clone();

        let commit = tokio::task::spawn_blocking(
            move || -> Result<(UpdateState, FileStamp, Option<bool>), String> {
                let _state_lock = UpdateStateLock::acquire(&runtime_dir)
                    .map_err(|err| format!("acquire update-state.lock: {err}"))?;
                let disk = match load_disk_state_with_recovery(&state_path, default_channel) {
                    LoadedDiskState::Loaded(s) => Some(s),
                    LoadedDiskState::Absent => None,
                    LoadedDiskState::Recovered { state, .. } => Some(state),
                    LoadedDiskState::UnsafeFile(reason) => {
                        return Err(format!("unsafe update-state.json: {reason}"));
                    }
                };
                let mut merged = merge_update_state(disk, local_patch);
                if let Some(ts) = cleared_failed_started_at
                    && merged.last_upgrade.as_ref().is_some_and(|u| {
                        u.outcome == UpgradeOutcome::Failed && u.started_at_ms == ts
                    })
                {
                    merged.last_upgrade = None;
                }
                save_update_state(&state_path, &merged)
                    .map_err(|err| format!("save update-state.json: {err}"))?;
                let new_stamp = fs_safe::inspect_file_stamp(&state_path);
                let new_can_one_click = if merged.install_channel != source_channel {
                    Some(compute_can_one_click(merged.install_channel, &exe_override))
                } else {
                    None
                };
                Ok((merged, new_stamp, new_can_one_click))
            },
        )
        .await;

        match commit {
            Ok(Ok((mut merged, new_stamp, new_can_one_click))) => {
                let wall_now_ms = self.clock.wall_now_ms();
                let channel_changed = {
                    let mut inner = self
                        .inner
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    inner
                        .scheduler
                        .clamp_future_timestamps(&mut merged, wall_now_ms);
                    let changed = merged.install_channel != source_channel;
                    inner.state = merged;
                    inner.state_stamp = new_stamp;
                    if let Some(can_click) = new_can_one_click {
                        inner.cached_can_one_click = can_click;
                    }
                    changed
                };
                if channel_changed {
                    self.nudge_if_due(CheckTrigger::ConfigReenabled);
                }
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %sanitize_error_message(&err),
                    "failed to persist update-state.json"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %sanitize_error_message(&err.to_string()),
                    "update-state.json commit task failed"
                );
            }
        }
    }

    pub async fn fetch_latest_version(&self, channel: InstallChannel) -> Result<String, String> {
        let wall_now_ms = self.clock.wall_now_ms();
        match self.fetcher.fetch_latest(channel, None, wall_now_ms).await {
            Ok(FetchVersionOutcome::Modified { latest_version, .. }) => Ok(latest_version),
            Ok(FetchVersionOutcome::NotModified { .. }) => {
                Err("unexpected 304 Not Modified without If-None-Match".to_string())
            }
            Err(err) => Err(err.message),
        }
    }

    pub fn spawn_background_loop(
        self: &Arc<Self>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let manager = Arc::clone(self);
        let startup_delay = self.options.startup_delay;
        let heartbeat_interval = self.options.heartbeat_interval;
        let reconcile_interval = self.options.window_b_reconcile_interval;

        tokio::spawn(async move {
            if !startup_delay.is_zero() {
                let stopped_early = tokio::select! {
                    _ = async { let _ = shutdown.wait_for(|&stopped| stopped).await; } => true,
                    _ = tokio::time::sleep(startup_delay) => false,
                };
                if stopped_early {
                    return;
                }
            } else if *shutdown.borrow() {
                return;
            }

            manager.refresh_cached_runtime_metadata().await;
            manager.drive_trigger(CheckTrigger::Startup).await;

            let mut heartbeat = tokio::time::interval(heartbeat_interval);
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Consume the immediate first tick so the next heartbeat fires after `heartbeat_interval`.
            heartbeat.tick().await;

            loop {
                let scheduled_delay = manager
                    .next_scheduled_mono()
                    .map(|target| target.saturating_sub(manager.clock.mono_now()));
                let needs_reconcile = manager.needs_external_upgrade_reconcile();

                enum LoopEvent {
                    Shutdown,
                    Heartbeat,
                    Nudge,
                    ScheduledTimer,
                    ReconcileUpgrade,
                }

                let event = tokio::select! {
                    _ = async { let _ = shutdown.wait_for(|&stopped| stopped).await; } => LoopEvent::Shutdown,
                    _ = heartbeat.tick() => LoopEvent::Heartbeat,
                    _ = manager.nudge_notify.notified() => LoopEvent::Nudge,
                    _ = async {
                        match scheduled_delay {
                            Some(delay) => tokio::time::sleep(delay).await,
                            None => std::future::pending::<()>().await,
                        }
                    }, if scheduled_delay.is_some() => LoopEvent::ScheduledTimer,
                    _ = tokio::time::sleep(reconcile_interval), if needs_reconcile => LoopEvent::ReconcileUpgrade,
                };

                match event {
                    LoopEvent::Shutdown => break,
                    LoopEvent::Heartbeat => {
                        manager.refresh_cached_runtime_metadata().await;
                        if manager.needs_external_upgrade_reconcile() {
                            manager.reconcile_external_upgrade().await;
                        }
                        manager.drive_trigger(CheckTrigger::Heartbeat).await;
                    }
                    LoopEvent::Nudge => {
                        if let Some(trigger) = manager.take_pending_trigger() {
                            manager.drive_trigger(trigger).await;
                        }
                    }
                    LoopEvent::ScheduledTimer => {
                        manager.drive_trigger(CheckTrigger::ScheduledTimer).await;
                    }
                    LoopEvent::ReconcileUpgrade => {
                        manager.reconcile_external_upgrade().await;
                    }
                }
            }
        })
    }

    pub async fn start_upgrade(self: &Arc<Self>) -> UpdateStatusSnapshot {
        let _guard = self.upgrade_mutex.lock().await;

        // Only env kill-switch blocks start_upgrade; config.check_for_updates == Some(false)
        // disables automatic background checks only.
        if self.auto_check_disabled_by_env() {
            return self.get_status();
        }

        self.reload_state_from_disk_if_changed(false).await;

        let now_ms = self.clock.wall_now_ms();
        let max_wall_age_ms = duration_to_ms_u64(self.options.upgrade_hard_wall_timeout);
        let lock_path = self.lock_path();

        // Check cross-process upgrade lock off the async worker thread.
        let lock_probe = {
            let lp = lock_path.clone();
            tokio::task::spawn_blocking(move || {
                let lock = read_upgrade_lock(&lp);
                let active = lock.as_ref().is_some_and(|l| {
                    is_upgrade_lock_active(l, now_ms, max_wall_age_ms, default_inspect_pid)
                });
                if lock.is_some() && !active {
                    remove_upgrade_lock(&lp);
                }
                (lock, active)
            })
            .await
            .unwrap_or((None, false))
        };

        // Idempotency: if already upgrading in-memory OR active cross-process lock exists,
        // return Upgrading and wake the background loop so Window B enters 2s fast-reconcile.
        let config_auto = self
            .cached_config_auto_check_enabled
            .load(Ordering::Acquire);
        {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading)
            {
                let snap = self.build_snapshot_from_inner(&inner, false, config_auto, None);
                drop(inner);
                self.nudge_notify.notify_one();
                return snap;
            }
            if let (Some(lock), true) = lock_probe {
                let target = inner
                    .state
                    .latest_version
                    .clone()
                    .unwrap_or_else(|| self.options.current_version.clone());
                inner.state.last_upgrade = Some(LastUpgradeRecord {
                    target_version: target,
                    started_at_ms: lock.started_at_ms,
                    finished_at_ms: None,
                    outcome: UpgradeOutcome::Upgrading,
                    error: None,
                });
                inner.reconciled_upgraded = false;
                let snap = self.build_snapshot_from_inner(&inner, false, config_auto, None);
                drop(inner);
                self.nudge_notify.notify_one();
                return snap;
            }
        }

        // Guard: Refuse missing/non-newer `latest_version` cleanly WITHOUT writing a
        // bogus `LastUpgradeRecord`.
        let (channel, target_version) = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ch = inner.state.install_channel;
            let Some(latest) = inner
                .state
                .latest_version
                .as_deref()
                .filter(|lv| version_is_newer(lv, &self.options.current_version))
            else {
                let mut snap = self.build_snapshot_from_inner(&inner, false, config_auto, None);
                snap.error = Some(sanitize_error_message(
                    "No newer version available — check for updates first",
                ));
                return snap;
            };
            (ch, latest.to_string())
        };

        let Some((runner_channel, resolved_exe)) = self.resolve_upgrade_plan_for_channel(channel)
        else {
            return self
                .record_upgrade_failure(
                    &target_version,
                    now_ms,
                    format!(
                        "one-click upgrade unavailable: {} not found on PATH",
                        missing_upgrade_runners_label(channel)
                    ),
                )
                .await;
        };

        // Ensure runtime data dir exists securely and open truncated 0600 upgrade.log.
        if let Err(err) = fs_safe::ensure_dir_no_symlink(&self.options.runtime_data_dir, 0o700) {
            return self
                .record_upgrade_failure(
                    &target_version,
                    now_ms,
                    format!("failed to prepare runtime directory: {err}"),
                )
                .await;
        }

        let log_path = self.log_path();
        let (log_stdout, log_stderr) = match open_truncated_upgrade_log(&log_path) {
            Ok(pair) => pair,
            Err(err) => {
                return self
                    .record_upgrade_failure(
                        &target_version,
                        now_ms,
                        format!("failed to open upgrade log: {err}"),
                    )
                    .await;
            }
        };

        let inherited_path = std::env::var_os("PATH");
        let mut cmd = build_upgrade_command(
            &resolved_exe,
            runner_channel,
            &self.options.config_path,
            &self.options.runtime_data_dir,
            inherited_path.as_deref(),
            std::env::vars_os(),
        );
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_stdout))
            .stderr(Stdio::from(log_stderr));

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                return self
                    .record_upgrade_failure(
                        &target_version,
                        now_ms,
                        format!("failed to spawn upgrade command: {err}"),
                    )
                    .await;
            }
        };

        let child_pid = child.id();
        let start_token = crate::process::snapshot_watched_process(child_pid)
            .and_then(|identity| identity.start_token);
        let lock_info = UpgradeLockInfo {
            pid: child_pid,
            started_at_ms: now_ms,
            start_token,
        };
        if let Err(err) = write_upgrade_lock(&lock_path, &lock_info) {
            tracing::warn!(error = %sanitize_error_message(&err), "failed to write upgrade.lock");
        }

        let state_to_save = {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.reconciled_upgraded = false;
            inner.state.last_upgrade = Some(LastUpgradeRecord {
                target_version: target_version.clone(),
                started_at_ms: now_ms,
                finished_at_ms: None,
                outcome: UpgradeOutcome::Upgrading,
                error: None,
            });
            inner.state.clone()
        };
        self.commit_state_patch_locked(state_to_save, channel, None)
            .await;

        self.local_upgrade_waiter_active
            .store(true, Ordering::Release);
        let manager = Arc::clone(self);
        let mono_budget = self.options.upgrade_timeout;
        let wall_ceiling_ms = duration_to_ms_u64(self.options.upgrade_hard_wall_timeout);
        let mono_start = self.clock.mono_now();

        tokio::spawn(async move {
            let _waiter_guard = LocalUpgradeWaiterGuard(&manager.local_upgrade_waiter_active);
            let outcome: Result<(), String> = loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        if status.success() {
                            break Ok(());
                        }
                        let base = match status.code() {
                            Some(code) => format!("upgrade command exited with status {code}"),
                            None => "upgrade command terminated by signal".to_string(),
                        };
                        let detail = match extract_upgrade_log_error_hint(&log_path) {
                            Some(hint) => format!("{base}: {hint}"),
                            None => base,
                        };
                        break Err(detail);
                    }
                    Ok(None) => {
                        let mono_elapsed = manager.clock.mono_now().saturating_sub(mono_start);
                        let wall_elapsed_ms = manager.clock.wall_now_ms().saturating_sub(now_ms);
                        if mono_elapsed >= mono_budget {
                            let _ = child.kill();
                            let _ = child.wait();
                            break Err(format!(
                                "upgrade timed out after {}s",
                                mono_budget.as_secs()
                            ));
                        }
                        if wall_elapsed_ms >= wall_ceiling_ms {
                            let _ = child.kill();
                            let _ = child.wait();
                            break Err("upgrade timed out (exceeded wall-clock limit)".to_string());
                        }
                        tokio::time::sleep(UPGRADE_POLL_INTERVAL).await;
                    }
                    Err(err) => {
                        break Err(format!("failed waiting for upgrade process: {err}"));
                    }
                }
            };

            let finished_ms = manager.clock.wall_now_ms();
            let updated_state = {
                let mut inner = manager
                    .inner
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match &outcome {
                    Ok(()) => {
                        inner.reconciled_upgraded = true;
                        inner.state.last_upgrade = Some(LastUpgradeRecord {
                            target_version: target_version.clone(),
                            started_at_ms: now_ms,
                            finished_at_ms: Some(finished_ms),
                            outcome: UpgradeOutcome::Succeeded,
                            error: None,
                        });
                    }
                    Err(reason) => {
                        inner.reconciled_upgraded = false;
                        inner.state.last_upgrade = Some(LastUpgradeRecord {
                            target_version: target_version.clone(),
                            started_at_ms: now_ms,
                            finished_at_ms: Some(finished_ms),
                            outcome: UpgradeOutcome::Failed,
                            error: Some(sanitize_error_message(reason)),
                        });
                    }
                }
                inner.state.clone()
            };

            match &outcome {
                Ok(()) => tracing::info!(
                    channel = %channel,
                    runner = %runner_channel,
                    target_version = %target_version,
                    "one-click upgrade command completed"
                ),
                Err(reason) => tracing::warn!(
                    channel = %channel,
                    runner = %runner_channel,
                    target_version = %target_version,
                    error = %sanitize_error_message(reason),
                    "one-click upgrade command failed"
                ),
            }

            // Commit terminal Succeeded/Failed state BEFORE removing upgrade.lock so sibling
            // Window B fast-reconcile never observes a missing lock with stale Upgrading state.
            manager
                .commit_state_patch_locked(updated_state, channel, None)
                .await;
            let lp = manager.lock_path();
            let _ = tokio::task::spawn_blocking(move || remove_upgrade_lock(&lp)).await;
        });

        self.get_status()
    }

    async fn record_upgrade_failure(
        &self,
        target_version: &str,
        now_ms: u64,
        reason: String,
    ) -> UpdateStatusSnapshot {
        let sanitized = sanitize_error_message(&reason);
        let (state_to_save, channel) = {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.reconciled_upgraded = false;
            inner.state.last_upgrade = Some(LastUpgradeRecord {
                target_version: target_version.to_string(),
                started_at_ms: now_ms,
                finished_at_ms: Some(now_ms),
                outcome: UpgradeOutcome::Failed,
                error: Some(sanitized),
            });
            (inner.state.clone(), inner.state.install_channel)
        };
        self.commit_state_patch_locked(state_to_save, channel, None)
            .await;
        self.get_status()
    }
}

fn compute_can_one_click(
    channel: InstallChannel,
    executable_override: &Option<Option<PathBuf>>,
) -> bool {
    if !channel.supports_one_click() {
        return false;
    }
    match executable_override {
        Some(override_val) => override_val.is_some(),
        None => resolve_upgrade_plan(channel).is_some(),
    }
}

fn apply_reloaded_disk_state(
    inner: &mut ManagerInner,
    disk_state: UpdateState,
    new_can_one_click: Option<bool>,
) {
    let was_upgrading = inner
        .state
        .last_upgrade
        .as_ref()
        .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading);
    match disk_state.last_upgrade.as_ref().map(|u| u.outcome) {
        Some(UpgradeOutcome::Succeeded) if was_upgrading => {
            inner.reconciled_upgraded = true;
        }
        Some(UpgradeOutcome::Upgrading | UpgradeOutcome::Failed) | None => {
            inner.reconciled_upgraded = false;
        }
        Some(UpgradeOutcome::Succeeded) => {
            // Preserve existing `reconciled_upgraded` flag so `#118` panel-load
            // acknowledgement is never undone by a subsequent disk reload.
        }
    }
    inner.state = disk_state;
    if let Some(can_click) = new_can_one_click {
        inner.cached_can_one_click = can_click;
    }
}

fn open_truncated_upgrade_log(path: &Path) -> Result<(fs::File, fs::File), String> {
    let (file, _) =
        fs_safe::open_verified_regular_file_0600(path, OpenRegularMode::ReadWriteCreate)
            .map_err(|err| err.to_string())?;
    file.set_len(0).map_err(|err| err.to_string())?;
    let stderr_file = file.try_clone().map_err(|err| err.to_string())?;
    Ok((file, stderr_file))
}

const MAX_UPGRADE_LOG_HINT_BYTES: usize = 8 * 1024;

/// Reads a bounded prefix/tail of `upgrade.log` via `fs_safe` (symlink-safe) and
/// extracts a single concise, sanitized diagnostic line for non-zero exit errors.
fn extract_upgrade_log_error_hint(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};

    if !path.exists() {
        return None;
    }
    let (mut file, meta) =
        fs_safe::open_verified_regular_file_0600(path, OpenRegularMode::ReadWriteCreate).ok()?;
    let len = meta.len();
    if len == 0 {
        return None;
    }
    if len > MAX_UPGRADE_LOG_HINT_BYTES as u64 {
        let _ = file.seek(SeekFrom::End(-(MAX_UPGRADE_LOG_HINT_BYTES as i64)));
    }
    let mut buf = Vec::new();
    let _ = file
        .take(MAX_UPGRADE_LOG_HINT_BYTES as u64)
        .read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);

    let is_safe_line = |line: &str| {
        !line.contains("AIza")
            && !line.to_ascii_lowercase().contains("bearer ")
            && !line.to_ascii_lowercase().contains("x-sidecar-token")
    };

    // Prefer an explicit error line (`Error: ...`, `npm error ...`, `error: ...`)
    // before falling back to the last non-stack-frame line.
    let mut chosen: Option<&str> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !is_safe_line(trimmed) {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("error:")
            || lower.starts_with("npm err!")
            || lower.starts_with("npm error")
            || lower.starts_with("fatal:")
        {
            chosen = Some(trimmed);
            break;
        }
    }
    if chosen.is_none() {
        chosen = text.lines().rev().map(str::trim).find(|line| {
            !line.is_empty()
                && is_safe_line(line)
                && !line.starts_with("at ")
                && !line.starts_with("Node.js v")
                && *line != "^"
                && *line != "}"
                && *line != "{"
        });
    }

    let cleaned = sanitize_error_message(chosen?);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use axum::Router;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use companion_core::FakeClock;
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    const T0: u64 = 1_760_000_000_000;

    async fn spawn_mock_registry(router: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;
        (format!("http://{addr}"), handle)
    }

    struct MockFetcher {
        calls: AtomicUsize,
        responses: Mutex<Vec<Result<FetchVersionOutcome, FetchVersionError>>>,
        last_etag: Mutex<Option<String>>,
        recorded: Mutex<Vec<(InstallChannel, Option<String>)>>,
    }

    impl MockFetcher {
        fn new(responses: Vec<Result<FetchVersionOutcome, FetchVersionError>>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                responses: Mutex::new(responses),
                last_etag: Mutex::new(None),
                recorded: Mutex::new(Vec::new()),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn recorded_calls(&self) -> Vec<(InstallChannel, Option<String>)> {
            self.recorded.lock().unwrap().clone()
        }
    }

    impl VersionFetcher for MockFetcher {
        fn fetch_latest<'a>(
            &'a self,
            channel: InstallChannel,
            if_none_match: Option<&'a str>,
            _wall_now_ms: u64,
        ) -> FetchVersionFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_etag.lock().unwrap() = if_none_match.map(str::to_string);
            self.recorded
                .lock()
                .unwrap()
                .push((channel, if_none_match.map(str::to_string)));
            let resp = {
                let mut queue = self.responses.lock().unwrap();
                if queue.is_empty() {
                    Ok(FetchVersionOutcome::Modified {
                        latest_version: "0.2.0".to_string(),
                        etag: Some("\"mock-etag\"".to_string()),
                    })
                } else {
                    queue.remove(0)
                }
            };
            Box::pin(async move { resp })
        }
    }

    fn paused_manager(
        tmp: &TempDir,
        clock: Arc<FakeClock>,
        fetcher: Arc<MockFetcher>,
        initial_state: Option<UpdateState>,
    ) -> Arc<UpdateManager> {
        let data_dir = tmp.path().join("data");
        let cfg_path = tmp.path().join("config.json");
        if let Some(st) = initial_state {
            save_update_state(&update_state_path(&data_dir), &st).unwrap();
        }
        let mut opts = UpdateManagerOptions::for_paths(cfg_path, data_dir);
        opts.current_version = "0.1.0".to_string();
        opts.disabled_by_env = Some(false);
        opts.default_channel_override = Some(InstallChannel::Npx);
        opts.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
        opts.jitter_mode = JitterMode::FixedPermyriad(0);
        opts.clock = Some(clock);
        opts.fetcher = Some(fetcher);
        Arc::new(UpdateManager::new(opts).expect("manager"))
    }

    // -------------------------------------------------------------------------
    // Pure unit tests (< 1ms)
    // -------------------------------------------------------------------------

    #[test]
    fn env_truthy_and_sanitize_error_behave_strictly() {
        for falsy in ["", "   ", "0", "false", "FALSE", " False "] {
            assert!(!is_env_truthy(falsy), "expected falsy for '{falsy}'");
        }
        for truthy in ["1", "true", "yes"] {
            assert!(is_env_truthy(truthy), "expected truthy for '{truthy}'");
        }

        let noisy = format!("line1\n\t\x1b[31merror\x00detail {}", "x".repeat(300));
        let sanitized = sanitize_error_message(&noisy);
        assert!(sanitized.chars().count() <= MAX_SANITIZED_ERROR_CHARS);
        assert!(!sanitized.chars().any(|c| c.is_control()));
        assert!(sanitized.starts_with("line1"));
    }

    #[test]
    fn dev_build_semver_comparison_is_not_suppressed() {
        assert!(version_is_newer("0.1.3", "0.1.3-dev.2"));
        assert!(!version_is_newer("0.1.2", "0.1.3-dev.2"));
        assert!(!version_is_newer("0.1.3", "0.1.3"));
        assert!(version_is_newer("0.1.4", "0.1.3"));
    }

    #[test]
    fn s3_host_allowlist_and_github_redirect_prefix_strictness() {
        assert!(
            validate_update_endpoint_url(NPM_REGISTRY_LATEST_URL, &["registry.npmjs.org"]).is_ok()
        );
        assert!(validate_update_endpoint_url(PYPI_SIMPLE_JSON_URL, &["pypi.org"]).is_ok());
        assert!(
            validate_update_endpoint_url(GITHUB_RELEASES_LATEST_API_URL, &["api.github.com"])
                .is_ok()
        );
        assert!(
            validate_update_endpoint_url(GITHUB_RELEASES_LATEST_WEB_URL, &["github.com"]).is_ok()
        );
        // Wrong host rejected even over HTTPS.
        assert!(
            validate_update_endpoint_url("https://evil.example/latest", &["registry.npmjs.org"])
                .is_err()
        );
        assert!(
            validate_update_endpoint_url("https://api.github.com/repos/x/y", &["pypi.org"])
                .is_err()
        );
        // Plaintext HTTP rejected for remote hosts.
        assert!(
            validate_update_endpoint_url(
                "http://registry.npmjs.org/agy-companion/latest",
                &["registry.npmjs.org"]
            )
            .is_err()
        );

        // GitHub 302 Location strict prefix validation.
        assert_eq!(
            parse_github_redirect_location(
                "https://github.com/Jacksunwei/agy-companion/releases/tag/v0.2.5"
            )
            .unwrap(),
            "0.2.5"
        );
        assert!(
            parse_github_redirect_location(
                "https://github.com/Jacksunwei/agy-companion/releases/tag/v0.2.5-dev.1"
            )
            .is_err()
        );
        assert!(
            parse_github_redirect_location(
                "https://evil.example/Jacksunwei/agy-companion/releases/tag/v0.2.5"
            )
            .is_err()
        );
        assert!(
            parse_github_redirect_location(
                "https://github.com/Jacksunwei/agy-companion/releases/tag/0.2.5"
            )
            .is_err()
        );
    }

    #[test]
    fn upgrade_lock_start_token_defeats_pid_recycling_regardless_of_clock() {
        let lock = UpgradeLockInfo {
            pid: 4242,
            started_at_ms: T0,
            start_token: Some("orig-start-token".to_string()),
        };

        // Matching PID + start_token within 30m wall window -> active.
        assert!(is_upgrade_lock_active(
            &lock,
            T0 + 4 * 60 * 1_000, // 4m sleep mid-upgrade stays active under 30m wall ceiling
            duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
            |pid| Some(crate::process::WatchedProcessIdentity {
                pid,
                start_token: Some("orig-start-token".to_string()),
            })
        ));

        // Recycled PID (different start_token) -> immediately inactive even 1ms later!
        assert!(!is_upgrade_lock_active(
            &lock,
            T0 + 1,
            duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
            |pid| Some(crate::process::WatchedProcessIdentity {
                pid,
                start_token: Some("recycled-new-token".to_string()),
            })
        ));

        // Dead PID -> inactive.
        assert!(!is_upgrade_lock_active(
            &lock,
            T0 + 1,
            duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
            |_| None
        ));

        // Backward NTP jump (-10m) keeps a start_token-verified live installer active!
        assert!(is_upgrade_lock_active(
            &lock,
            T0 - 10 * 60 * 1_000,
            duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
            |pid| Some(crate::process::WatchedProcessIdentity {
                pid,
                start_token: Some("orig-start-token".to_string()),
            })
        ));

        // Backward NTP jump (-10m) WITHOUT start_token verification still rejects as skewed.
        let unverified_lock = UpgradeLockInfo {
            pid: 4242,
            started_at_ms: T0,
            start_token: None,
        };
        assert!(!is_upgrade_lock_active(
            &unverified_lock,
            T0 - 10 * 60 * 1_000,
            duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
            |pid| Some(crate::process::WatchedProcessIdentity {
                pid,
                start_token: None,
            })
        ));

        // Exceeded 30m hard wall ceiling -> inactive even if PID still alive.
        assert!(!is_upgrade_lock_active(
            &lock,
            T0 + 31 * 60 * 1_000,
            duration_to_ms_u64(UPGRADE_HARD_WALL_TIMEOUT),
            |pid| Some(crate::process::WatchedProcessIdentity {
                pid,
                start_token: Some("orig-start-token".to_string()),
            })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn gui_path_resolution_rejects_world_writable_allows_symlinks_and_prepends_parent() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let tmp = TempDir::new().expect("tmp");
        let unsafe_dir = tmp.path().join("world-writable");
        let safe_dir = tmp.path().join("safe-bin");
        let real_bin_dir = tmp.path().join("real-bin");
        fs::create_dir_all(&unsafe_dir).unwrap();
        fs::create_dir_all(&safe_dir).unwrap();
        fs::create_dir_all(&real_bin_dir).unwrap();

        let bad_npx = unsafe_dir.join("npx");
        fs::write(&bad_npx, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&bad_npx, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&unsafe_dir, fs::Permissions::from_mode(0o777)).unwrap();

        let real_npx = real_bin_dir.join("npx-target");
        fs::write(&real_npx, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&real_npx, fs::Permissions::from_mode(0o755)).unwrap();
        let symlink_npx = safe_dir.join("npx");
        symlink(&real_npx, &symlink_npx).unwrap();
        fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o755)).unwrap();

        let path_env = std::env::join_paths([&unsafe_dir, &safe_dir]).unwrap();
        let resolved =
            resolve_upgrade_executable_with_env(InstallChannel::Npx, Some(&path_env), None)
                .expect("should skip world-writable dir and resolve symlinked npx");
        assert_eq!(resolved, symlink_npx);

        // Direct and Local are not standalone runner executables, but their upgrade plan resolves npx.
        assert_eq!(
            resolve_upgrade_executable_with_env(InstallChannel::Direct, Some(&path_env), None),
            None
        );
        assert_eq!(
            resolve_upgrade_executable_with_env(InstallChannel::Local, Some(&path_env), None),
            None
        );
        assert_eq!(
            resolve_upgrade_plan_with_env(InstallChannel::Direct, Some(&path_env), None),
            Some((InstallChannel::Npx, symlink_npx.clone()))
        );
        assert_eq!(
            resolve_upgrade_plan_with_env(InstallChannel::Local, Some(&path_env), None),
            Some((InstallChannel::Npx, symlink_npx.clone()))
        );

        let child_path =
            build_child_path(&resolved, Some(OsStr::new("/usr/bin"))).expect("child PATH");
        let parts: Vec<PathBuf> = std::env::split_paths(&child_path).collect();
        assert_eq!(parts.first(), Some(&safe_dir));
        assert!(parts.contains(&PathBuf::from("/usr/bin")));
    }

    #[test]
    fn resolve_upgrade_plan_respects_channel_runner_matrix() {
        let tmp = TempDir::new().expect("tmp");
        let npx_dir = tmp.path().join("npx-bin");
        let uvx_dir = tmp.path().join("uvx-bin");
        let empty_dir = tmp.path().join("empty-bin");
        fs::create_dir_all(&npx_dir).unwrap();
        fs::create_dir_all(&uvx_dir).unwrap();
        fs::create_dir_all(&empty_dir).unwrap();

        #[cfg(windows)]
        let (npx_name, uvx_name) = ("npx.cmd", "uvx.exe");
        #[cfg(not(windows))]
        let (npx_name, uvx_name) = ("npx", "uvx");

        let fake_npx = npx_dir.join(npx_name);
        let fake_uvx = uvx_dir.join(uvx_name);
        fs::write(&fake_npx, "#!/bin/sh\nexit 0\n").unwrap();
        fs::write(&fake_uvx, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&npx_dir, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&uvx_dir, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&empty_dir, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&fake_npx, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&fake_uvx, fs::Permissions::from_mode(0o755)).unwrap();
        }

        // Deliberately put uvx_dir before npx_dir on PATH to prove Direct/Local prioritize
        // preferred_upgrade_runners order (npx before uvx), not raw PATH order.
        let both_path = std::env::join_paths([&uvx_dir, &npx_dir]).unwrap();
        let npx_only = std::env::join_paths([&npx_dir]).unwrap();
        let uvx_only = std::env::join_paths([&uvx_dir]).unwrap();
        let neither = std::env::join_paths([&empty_dir]).unwrap();

        // Npx -> ONLY npx (never falls back to uvx).
        assert_eq!(
            resolve_upgrade_plan_with_roots(InstallChannel::Npx, Some(&both_path), None, &[], &[],),
            Some((InstallChannel::Npx, fake_npx.clone()))
        );
        assert_eq!(
            resolve_upgrade_plan_with_roots(InstallChannel::Npx, Some(&uvx_only), None, &[], &[],),
            None
        );

        // Uvx -> ONLY uvx (never falls back to npx).
        assert_eq!(
            resolve_upgrade_plan_with_roots(InstallChannel::Uvx, Some(&both_path), None, &[], &[],),
            Some((InstallChannel::Uvx, fake_uvx.clone()))
        );
        assert_eq!(
            resolve_upgrade_plan_with_roots(InstallChannel::Uvx, Some(&npx_only), None, &[], &[],),
            None
        );

        // Direct & Local -> npx first when both exist, uvx fallback when only uvx exists, None when neither exists.
        for ch in [InstallChannel::Direct, InstallChannel::Local] {
            assert_eq!(
                resolve_upgrade_plan_with_roots(ch, Some(&both_path), None, &[], &[]),
                Some((InstallChannel::Npx, fake_npx.clone())),
                "{ch} must prefer npx when both npx and uvx exist"
            );
            assert_eq!(
                resolve_upgrade_plan_with_roots(ch, Some(&uvx_only), None, &[], &[]),
                Some((InstallChannel::Uvx, fake_uvx.clone())),
                "{ch} must fall back to uvx when npx is absent"
            );
            assert_eq!(
                resolve_upgrade_plan_with_roots(ch, Some(&neither), None, &[], &[]),
                None,
                "{ch} must return None when neither npx nor uvx exists"
            );
            // Also verify public `resolve_upgrade_plan_with_env` when found on PATH.
            assert_eq!(
                resolve_upgrade_plan_with_env(ch, Some(&both_path), None),
                Some((InstallChannel::Npx, fake_npx.clone()))
            );
        }

        assert_eq!(missing_upgrade_runners_label(InstallChannel::Npx), "npx");
        assert_eq!(missing_upgrade_runners_label(InstallChannel::Uvx), "uvx");
        assert_eq!(
            missing_upgrade_runners_label(InstallChannel::Direct),
            "npx or uvx"
        );
        assert_eq!(
            missing_upgrade_runners_label(InstallChannel::Local),
            "npx or uvx"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_npx_lookup_scans_fnm_homebrew_kegs_and_nvm_descending_with_world_writable_guard() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let make_npx = |dir: &Path| -> PathBuf {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
            let exe = dir.join("npx");
            fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
            exe
        };

        // 1. Homebrew keg-only node@* sorted descending by numeric major version (26 > 24 > 8),
        //    including symlinked keg dirs like real Homebrew `/opt/homebrew/opt/node@26`.
        let tmp = TempDir::new().expect("tmp");
        let opt_root = tmp.path().join("homebrew-opt");
        let cellar_26 = tmp.path().join("Cellar/node@26/26.1.0");
        fs::create_dir_all(&opt_root).unwrap();
        fs::set_permissions(&opt_root, fs::Permissions::from_mode(0o755)).unwrap();
        let npx_8 = make_npx(&opt_root.join("node@8/bin"));
        let npx_24 = make_npx(&opt_root.join("node@24/bin"));
        let _cellar_npx_26 = make_npx(&cellar_26.join("bin"));
        symlink(&cellar_26, opt_root.join("node@26")).unwrap();
        // Ignored non-node or non-numeric entries.
        let _ignored = make_npx(&opt_root.join("node@beta/bin"));
        let _ignored_other = make_npx(&opt_root.join("python@3.13/bin"));
        assert!(npx_8.exists());

        let resolved_26 = resolve_upgrade_executable_with_roots(
            InstallChannel::Npx,
            None,
            None,
            &[],
            &[opt_root.as_path()],
        )
        .expect("should resolve node@26");
        assert_eq!(resolved_26, opt_root.join("node@26/bin/npx"));

        // Making node@26/bin world-writable must reject it and fall back to node@24/bin/npx.
        fs::set_permissions(cellar_26.join("bin"), fs::Permissions::from_mode(0o777)).unwrap();
        let resolved_24 = resolve_upgrade_executable_with_roots(
            InstallChannel::Npx,
            None,
            None,
            &[],
            &[opt_root.as_path()],
        )
        .expect("should skip world-writable node@26/bin and fall back to node@24");
        assert_eq!(resolved_24, npx_24);

        // Uvx must NOT resolve executables placed in Homebrew node@* kegs.
        let _uvx_in_keg = {
            let p = opt_root.join("node@24/bin/uvx");
            fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        assert_eq!(
            resolve_upgrade_executable_with_roots(
                InstallChannel::Uvx,
                None,
                None,
                &[],
                &[opt_root.as_path()],
            ),
            None
        );

        // 2. ~/.nvm/versions/node/*/bin sorted descending by SemVer (v22.10.0 > v22.2.0 > v20.19.0),
        //    with world-writable rejection.
        let home_nvm = tmp.path().join("home-nvm");
        let nvm_root = home_nvm.join(".nvm/versions/node");
        fs::create_dir_all(&nvm_root).unwrap();
        fs::set_permissions(&nvm_root, fs::Permissions::from_mode(0o755)).unwrap();
        let _nvm_20 = make_npx(&nvm_root.join("v20.19.0/bin"));
        let nvm_22_2 = make_npx(&nvm_root.join("v22.2.0/bin"));
        let nvm_22_10 = make_npx(&nvm_root.join("v22.10.0/bin"));
        let _nvm_invalid = make_npx(&nvm_root.join("current/bin"));

        let resolved_nvm = resolve_upgrade_executable_with_roots(
            InstallChannel::Npx,
            None,
            Some(home_nvm.as_path()),
            &[],
            &[],
        )
        .expect("should resolve highest SemVer nvm version");
        assert_eq!(resolved_nvm, nvm_22_10);

        fs::set_permissions(
            nvm_root.join("v22.10.0/bin"),
            fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        let resolved_nvm_fb = resolve_upgrade_executable_with_roots(
            InstallChannel::Npx,
            None,
            Some(home_nvm.as_path()),
            &[],
            &[],
        )
        .expect("should skip world-writable v22.10.0/bin and fall back to v22.2.0");
        assert_eq!(resolved_nvm_fb, nvm_22_2);

        // 3. ~/.fnm/aliases/default/bin resolved ahead of ~/.nvm.
        let fnm_npx = make_npx(&home_nvm.join(".fnm/aliases/default/bin"));
        let resolved_fnm = resolve_upgrade_executable_with_roots(
            InstallChannel::Npx,
            None,
            Some(home_nvm.as_path()),
            &[],
            &[],
        )
        .expect("should resolve .fnm/aliases/default/bin");
        assert_eq!(resolved_fnm, fnm_npx);

        // World-writable .fnm/aliases/default/bin is rejected and falls back to nvm.
        fs::set_permissions(
            home_nvm.join(".fnm/aliases/default/bin"),
            fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        let resolved_after_fnm_ww = resolve_upgrade_executable_with_roots(
            InstallChannel::Npx,
            None,
            Some(home_nvm.as_path()),
            &[],
            &[],
        )
        .expect("should skip world-writable fnm dir and fall back to nvm");
        assert_eq!(resolved_after_fnm_ww, nvm_22_2);
    }

    #[test]
    fn build_upgrade_command_scrubs_sensitive_env_and_uses_static_argv() {
        let tmp = TempDir::new().expect("tmp");
        let exe = tmp.path().join("bin").join("npx");
        let custom_cfg = tmp.path().join("custom-config.json");
        let custom_plugins = tmp.path().join("custom-plugins");

        let env_pairs = vec![
            (
                OsString::from("ANTIGRAVITY_SIDECAR_WEB_PORT"),
                OsString::from("12345"),
            ),
            (
                OsString::from("ANTIGRAVITY_SIDECAR_UI_TOKEN"),
                OsString::from("secret-tok"),
            ),
            (
                OsString::from("ANTIGRAVITY_LS_ADDRESS"),
                OsString::from("127.0.0.1:9999"),
            ),
            (
                OsString::from("AGY_COMPANION_NO_UPDATE_CHECK"),
                OsString::from("1"),
            ),
            (
                OsString::from("AGY_COMPANION_HOOK_ACTIVE"),
                OsString::from("1"),
            ),
            (
                OsString::from("JETSKI_MCP_ENV_RESTORE_VARS"),
                OsString::from("FOO"),
            ),
            (
                OsString::from("CLOUD_CODE_URL"),
                OsString::from("http://127.0.0.1:24141"),
            ),
            (
                OsString::from("GOOGLE_GEMINI_BASE_URL"),
                OsString::from("http://127.0.0.1:24141"),
            ),
            (
                OsString::from("GEMINI_API_KEY"),
                OsString::from("AIzaFakeTestKeyForScrubCheck123456"),
            ),
            (OsString::from("OPENAI_API_KEY"), OsString::from("sk-test")),
            (
                OsString::from("ANTHROPIC_API_KEY"),
                OsString::from("sk-ant-test"),
            ),
            (
                OsString::from("OLLAMA_API_KEY"),
                OsString::from("ollama-test"),
            ),
            (
                OsString::from("AGY_PLUGINS_DIR"),
                custom_plugins.as_os_str().to_os_string(),
            ),
        ];

        let runtime_dir = tmp.path().join("runtime-data");
        let cmd = build_upgrade_command(
            &exe,
            InstallChannel::Npx,
            &custom_cfg,
            &runtime_dir,
            Some(OsStr::new("/usr/bin")),
            env_pairs,
        );
        assert_eq!(cmd.get_current_dir(), Some(runtime_dir.as_path()));

        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(
            args,
            vec![
                OsStr::new("-y"),
                OsStr::new("agy-companion@latest"),
                OsStr::new("install"),
                OsStr::new("--channel"),
                OsStr::new("npx"),
            ]
        );

        let envs: std::collections::HashMap<&OsStr, Option<&OsStr>> = cmd.get_envs().collect();
        for removed in [
            "ANTIGRAVITY_SIDECAR_WEB_PORT",
            "ANTIGRAVITY_SIDECAR_UI_TOKEN",
            "ANTIGRAVITY_LS_ADDRESS",
            "AGY_COMPANION_NO_UPDATE_CHECK",
            "AGY_COMPANION_HOOK_ACTIVE",
            "JETSKI_MCP_ENV_RESTORE_VARS",
            "CLOUD_CODE_URL",
            "GOOGLE_GEMINI_BASE_URL",
            "GEMINI_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OLLAMA_API_KEY",
        ] {
            assert_eq!(
                envs.get(OsStr::new(removed)),
                Some(&None),
                "{removed} must be scrubbed"
            );
        }
        assert_eq!(
            envs.get(OsStr::new(CONFIG_PATH_ENV_VAR)),
            Some(&Some(custom_cfg.as_os_str()))
        );
        assert_eq!(
            envs.get(OsStr::new("npm_config_prefer_online")),
            Some(&Some(OsStr::new("true"))),
            "npx upgrades must set npm_config_prefer_online=true to prevent cacache packument split-brain"
        );
        assert_eq!(
            envs.get(OsStr::new("AGY_PLUGINS_DIR")),
            Some(&Some(custom_plugins.as_os_str()))
        );
    }

    #[test]
    fn startup_reconciliation_handles_execve_success_stale_lock_corrupt_channel_and_convergence() {
        let tmp = TempDir::new().expect("tmp");
        let data_dir = tmp.path().join("data");
        let cfg_path = tmp.path().join("config.json");
        let state_path = update_state_path(&data_dir);
        let lock_path = data_dir.join(UPGRADE_LOCK_FILENAME);
        let clock = Arc::new(FakeClock::new(T0));

        // 1. Post-execve converged binary -> Succeeded, clears lock, surfaces Upgraded, then
        //    acknowledge_panel_loaded() clears to UpToDate (#118).
        let upgrading_state = UpdateState {
            checked_at_ms: Some(T0),
            latest_version: Some("0.2.0".to_string()),
            last_upgrade: Some(LastUpgradeRecord {
                target_version: "0.2.0".to_string(),
                started_at_ms: T0 - 5_000,
                finished_at_ms: None,
                outcome: UpgradeOutcome::Upgrading,
                error: None,
            }),
            ..UpdateState::new(InstallChannel::Npx)
        };
        save_update_state(&state_path, &upgrading_state).unwrap();
        write_upgrade_lock(
            &lock_path,
            &UpgradeLockInfo {
                pid: 999_999,
                started_at_ms: T0 - 5_000,
                start_token: None,
            },
        )
        .unwrap();

        let mut opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts.current_version = "0.2.0".to_string();
        opts.disabled_by_env = Some(false);
        opts.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
        opts.clock = Some(clock.clone());

        let mgr = UpdateManager::new(opts).expect("manager");
        assert_eq!(mgr.get_status().state, UpdateLifecycleState::Upgraded);
        assert!(!lock_path.exists());
        assert_eq!(
            load_update_state(&state_path)
                .unwrap()
                .unwrap()
                .last_upgrade
                .unwrap()
                .outcome,
            UpgradeOutcome::Succeeded
        );

        // Discovering an even newer release v0.3.0 transitions Upgraded -> Available.
        {
            let mut inner = mgr.inner.write().unwrap();
            inner.state.latest_version = Some("0.3.0".to_string());
        }
        assert_eq!(mgr.get_status().state, UpdateLifecycleState::Available);

        // Reset latest to 0.2.0 and verify #118 convergence auto-dismiss.
        {
            let mut inner = mgr.inner.write().unwrap();
            inner.state.latest_version = Some("0.2.0".to_string());
        }
        assert_eq!(mgr.get_status().state, UpdateLifecycleState::Upgraded);
        mgr.acknowledge_panel_loaded();
        assert_eq!(mgr.get_status().state, UpdateLifecycleState::UpToDate);

        // 2. Unconverged binary (Windows-like current < target) preserves Upgraded after acknowledge.
        {
            let mut opts_win = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
            opts_win.current_version = "0.1.0".to_string();
            opts_win.disabled_by_env = Some(false);
            opts_win.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
            opts_win.clock = Some(clock.clone());
            let win_mgr = UpdateManager::new(opts_win).expect("win mgr");
            {
                let mut inner = win_mgr.inner.write().unwrap();
                inner.reconciled_upgraded = true;
                inner.state.latest_version = Some("0.2.0".to_string());
                inner.state.last_upgrade = Some(LastUpgradeRecord {
                    target_version: "0.2.0".to_string(),
                    started_at_ms: T0 - 5_000,
                    finished_at_ms: Some(T0),
                    outcome: UpgradeOutcome::Succeeded,
                    error: None,
                });
            }
            assert_eq!(win_mgr.get_status().state, UpdateLifecycleState::Upgraded);
            win_mgr.acknowledge_panel_loaded();
            assert_eq!(win_mgr.get_status().state, UpdateLifecycleState::Upgraded);
        }

        // 3. Stale lock on old version -> Failed and removes lock.
        save_update_state(&state_path, &upgrading_state).unwrap();
        write_upgrade_lock(
            &lock_path,
            &UpgradeLockInfo {
                pid: 999_999,
                started_at_ms: T0 - 300_000,
                start_token: None,
            },
        )
        .unwrap();
        let mut opts2 = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts2.current_version = "0.1.0".to_string();
        opts2.disabled_by_env = Some(false);
        opts2.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
        opts2.clock = Some(clock.clone());

        let mgr2 = UpdateManager::new(opts2).expect("manager2");
        let snap2 = mgr2.get_status();
        assert_eq!(snap2.state, UpdateLifecycleState::Failed);
        assert!(snap2.error.is_some());
        assert!(!lock_path.exists());

        // 4. Corrupt / future schema v99 recovers install_channel via extract_install_channel_best_effort.
        fs::write(
            &state_path,
            r#"{"schema_version":99,"install_channel":"uvx","future_field":true}"#,
        )
        .unwrap();
        let mut opts3 = UpdateManagerOptions::for_paths(cfg_path, data_dir);
        opts3.current_version = "0.1.0".to_string();
        opts3.disabled_by_env = Some(false);
        opts3.default_channel_override = Some(InstallChannel::Direct);
        opts3.clock = Some(clock);
        let mgr3 = UpdateManager::new(opts3).expect("manager3");
        assert_eq!(mgr3.get_status().channel, InstallChannel::Uvx);
    }

    // -------------------------------------------------------------------------
    // Split Layer 2c Part 1: Deterministic Scheduler & Timing Tests
    // `#[tokio::test(start_paused = true)]` (`current_thread`, zero sockets, <5ms)
    // -------------------------------------------------------------------------

    async fn wait_paused_until(mut pred: impl FnMut() -> bool) {
        for _ in 0..200 {
            tokio::task::yield_now().await;
            if pred() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    async fn settle_paused_blocking() {
        for _ in 0..15 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn wake_grace_never_holds_check_mutex_and_manual_check_preempts_immediately() {
        let tmp = TempDir::new().expect("tmp");
        let clock = Arc::new(FakeClock::new(T0));
        let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
            latest_version: "0.2.5".to_string(),
            etag: Some("\"e-preempt\"".to_string()),
        })]));
        let fresh_state = UpdateState {
            checked_at_ms: Some(T0),
            next_due_at_ms: Some(T0 + 3_600 * 1_000),
            latest_version: Some("0.1.0".to_string()),
            ..UpdateState::new(InstallChannel::Npx)
        };
        let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), Some(fresh_state));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let bg = mgr.spawn_background_loop(rx);
        tokio::task::yield_now().await;

        // Advance past 5s startup delay -> cache is fresh -> 0 fetches.
        clock.advance_awake(Duration::from_secs(5));
        tokio::time::advance(Duration::from_secs(5)).await;
        settle_paused_blocking().await;
        assert_eq!(fetcher.call_count(), 0);

        // Simulate 8h Unix sleep + 60s heartbeat -> arms 5s wake-grace (check_mutex NOT held).
        clock.sleep_unix(Duration::from_secs(8 * 3_600));
        clock.advance_awake(Duration::from_secs(60));
        tokio::time::advance(Duration::from_secs(60)).await;
        wait_paused_until(|| mgr.next_scheduled_mono().is_some()).await;
        assert_eq!(
            fetcher.call_count(),
            0,
            "wake-grace must hold back background fetch for 5s"
        );
        assert!(
            mgr.next_scheduled_mono().is_some(),
            "wake-grace timer must be armed"
        );

        // Immediately run manual check while wake-grace is pending -> MUST preempt with 0 wait!
        let snap = mgr.check_update_manual().await;
        assert_eq!(snap.state, UpdateLifecycleState::Available);
        assert_eq!(snap.latest_version.as_deref(), Some("0.2.5"));
        assert_eq!(fetcher.call_count(), 1);
        assert!(
            mgr.next_scheduled_mono().is_none(),
            "manual check must cancel pending wake-grace"
        );

        // Advancing 10s past the old wake-grace deadline must NOT fire a duplicate fetch.
        clock.advance_awake(Duration::from_secs(10));
        tokio::time::advance(Duration::from_secs(10)).await;
        settle_paused_blocking().await;
        assert_eq!(fetcher.call_count(), 1);

        let _ = tx.send(true);
        let _ = bg.await;
    }

    #[tokio::test(start_paused = true)]
    async fn missed_tick_delay_collapses_8h_s0ix_jump_and_short_10m_lid_close_makes_zero_fetches() {
        let tmp = TempDir::new().expect("tmp");
        let clock = Arc::new(FakeClock::new(T0));
        let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
            latest_version: "0.3.0".to_string(),
            etag: Some("\"e-s0ix\"".to_string()),
        })]));
        let fresh_state = UpdateState {
            checked_at_ms: Some(T0),
            next_due_at_ms: Some(T0 + 3_600 * 1_000),
            latest_version: Some("0.1.0".to_string()),
            ..UpdateState::new(InstallChannel::Npx)
        };
        let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), Some(fresh_state));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let bg = mgr.spawn_background_loop(rx);
        tokio::task::yield_now().await;

        // Startup delay (5s): fresh cache -> 0 fetches.
        clock.advance_awake(Duration::from_secs(5));
        tokio::time::advance(Duration::from_secs(5)).await;
        settle_paused_blocking().await;
        assert_eq!(fetcher.call_count(), 0);

        // Short 10m lid close with fresh 1h cache -> is_due gate makes 0 fetches!
        clock.sleep_unix(Duration::from_secs(10 * 60));
        clock.advance_awake(Duration::from_secs(60));
        tokio::time::advance(Duration::from_secs(60)).await;
        settle_paused_blocking().await;
        assert_eq!(fetcher.call_count(), 0);
        assert!(
            mgr.next_scheduled_mono().is_none(),
            "short 10m lid close with fresh cache must not even arm wake-grace"
        );

        // Windows S0ix 8h jump: MissedTickBehavior::Delay collapses 480 ticks into 1 single wake!
        clock.sleep_windows_s0ix(Duration::from_secs(8 * 3_600));
        tokio::time::advance(Duration::from_secs(8 * 3_600)).await;
        wait_paused_until(|| mgr.next_scheduled_mono().is_some()).await;
        // Wake-grace (5s) armed, still 0 fetches until grace elapses.
        assert_eq!(fetcher.call_count(), 0);

        clock.advance_awake(Duration::from_secs(5));
        tokio::time::advance(Duration::from_secs(5)).await;
        wait_paused_until(|| fetcher.call_count() >= 1).await;
        assert_eq!(
            fetcher.call_count(),
            1,
            "8h S0ix jump must collapse to exactly 1 check after wake-grace"
        );
        wait_paused_until(|| mgr.get_status().latest_version.as_deref() == Some("0.3.0")).await;
        assert_eq!(mgr.get_status().latest_version.as_deref(), Some("0.3.0"));

        let _ = tx.send(true);
        let _ = bg.await;
    }

    #[tokio::test(start_paused = true)]
    async fn transient_retry_ladder_5_15_45_and_120s_ntp_flap_guard() {
        let tmp = TempDir::new().expect("tmp");
        let clock = Arc::new(FakeClock::new(T0));
        let transient = || {
            Err(FetchVersionError {
                kind: CheckErrorKind::TransientOffline,
                message: "dns lookup failed".to_string(),
            })
        };
        // 4 failures: initial attempt + 3 retries (5s -> 15s -> 45s) -> then persisted 15m cooldown.
        let fetcher = Arc::new(MockFetcher::new(vec![
            transient(),
            transient(),
            transient(),
            transient(),
        ]));
        let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), None);
        let (tx, rx) = tokio::sync::watch::channel(false);
        let bg = mgr.spawn_background_loop(rx);
        tokio::task::yield_now().await;

        // Initial startup attempt at t=5s -> fails transiently -> schedules 1st retry in 4s (5s - 20% at FixedPermyriad(0)).
        clock.advance_awake(Duration::from_secs(5));
        tokio::time::advance(Duration::from_secs(5)).await;
        wait_paused_until(|| fetcher.call_count() >= 1 && mgr.next_scheduled_mono().is_some())
            .await;
        assert_eq!(fetcher.call_count(), 1);
        assert!(
            mgr.check_error().is_none(),
            "rapid in-memory retries must not persist error before episode exhausts"
        );

        // Retry 1 (5s * 0.8 = 4s):
        clock.advance_awake(Duration::from_secs(4));
        tokio::time::advance(Duration::from_secs(4)).await;
        wait_paused_until(|| fetcher.call_count() >= 2).await;
        assert_eq!(fetcher.call_count(), 2);

        // NTP forward flap (+24h) during active retry episode must NOT reset retry ladder!
        clock.jump_wall(24 * 3_600 * 1_000);
        mgr.nudge_if_due(CheckTrigger::UiWake);
        settle_paused_blocking().await;
        assert_eq!(fetcher.call_count(), 2);

        // Retry 2 (15s * 0.8 = 12s):
        clock.advance_awake(Duration::from_secs(12));
        tokio::time::advance(Duration::from_secs(12)).await;
        wait_paused_until(|| fetcher.call_count() >= 3).await;
        assert_eq!(fetcher.call_count(), 3);

        // Retry 3 (45s * 0.8 = 36s) -> exhausts episode -> persists 15m TransientOffline cooldown.
        clock.advance_awake(Duration::from_secs(36));
        tokio::time::advance(Duration::from_secs(36)).await;
        wait_paused_until(|| fetcher.call_count() >= 4 && mgr.check_error().is_some()).await;
        assert_eq!(fetcher.call_count(), 4);
        assert!(
            mgr.check_error().is_some(),
            "exhausted episode must persist check_error"
        );
        wait_paused_until(|| {
            load_update_state(&mgr.state_path())
                .ok()
                .flatten()
                .is_some()
        })
        .await;
        let persisted = load_update_state(&mgr.state_path())
            .unwrap()
            .expect("persisted offline backoff");
        assert_eq!(
            persisted.backoff_kind,
            Some(CheckBackoffKind::TransientOffline)
        );
        assert!(persisted.backoff_until_ms.is_some());

        // Another NTP +24h flap only 30s after episode started (< 120s wake-episode cooldown)
        // must NOT clear TransientOffline backoff or storm upstream!
        clock.jump_wall(24 * 3_600 * 1_000);
        clock.advance_awake(Duration::from_secs(30));
        tokio::time::advance(Duration::from_secs(30)).await;
        settle_paused_blocking().await;
        assert_eq!(
            fetcher.call_count(),
            4,
            "120s wake-episode cooldown must block NTP-flap retry storm"
        );

        let _ = tx.send(true);
        let _ = bg.await;
    }

    #[tokio::test(start_paused = true)]
    async fn single_flight_coalescing_deduplicates_rapid_ui_wake_nudges() {
        let tmp = TempDir::new().expect("tmp");
        let clock = Arc::new(FakeClock::new(T0));
        let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
            latest_version: "0.4.0".to_string(),
            etag: Some("\"e-coal\"".to_string()),
        })]));
        let fresh_state = UpdateState {
            checked_at_ms: Some(T0),
            next_due_at_ms: Some(T0 + 3_600 * 1_000),
            latest_version: Some("0.1.0".to_string()),
            ..UpdateState::new(InstallChannel::Npx)
        };
        let mgr = paused_manager(&tmp, clock.clone(), fetcher.clone(), Some(fresh_state));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let bg = mgr.spawn_background_loop(rx);
        tokio::task::yield_now().await;

        // Pass startup delay (fresh -> 0 calls).
        clock.advance_awake(Duration::from_secs(5));
        tokio::time::advance(Duration::from_secs(5)).await;
        settle_paused_blocking().await;
        assert_eq!(fetcher.call_count(), 0);

        // Advance past TTL and burst 5 UiWake nudges -> must coalesce into a single 5s wake-grace and 1 fetch.
        clock.sleep_unix(Duration::from_secs(2 * 3_600));
        for _ in 0..5 {
            mgr.nudge_if_due(CheckTrigger::UiWake);
            tokio::task::yield_now().await;
        }
        wait_paused_until(|| mgr.next_scheduled_mono().is_some()).await;
        assert_eq!(fetcher.call_count(), 0);

        clock.advance_awake(Duration::from_secs(5));
        tokio::time::advance(Duration::from_secs(5)).await;
        wait_paused_until(|| fetcher.call_count() >= 1).await;
        assert_eq!(fetcher.call_count(), 1);

        let _ = tx.send(true);
        let _ = bg.await;
    }

    // -------------------------------------------------------------------------
    // Split Layer 2c Part 2: Real-Time Loopback HTTP Wire & Multi-Process Tests
    // `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]`
    // -------------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_wire_npm_etag_304_pypi_pep691_and_github_429_302_fallback() {
        let npm_hits = Arc::new(AtomicUsize::new(0));
        let npm_hits_c = Arc::clone(&npm_hits);
        let gh_api_hits = Arc::new(AtomicUsize::new(0));
        let gh_api_hits_c = Arc::clone(&gh_api_hits);

        let router = Router::new()
            .route(
                "/npm/latest",
                get(move |headers: HeaderMap| {
                    let hits = Arc::clone(&npm_hits_c);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if headers
                            .get(http::header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some("\"npm-e1\"")
                        {
                            return (
                                StatusCode::NOT_MODIFIED,
                                [(http::header::ETAG, "\"npm-e2\"")],
                            )
                                .into_response();
                        }
                        (
                            StatusCode::OK,
                            [(http::header::ETAG, "\"npm-e1\"")],
                            r#"{"version":"0.2.0"}"#,
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/npm/prerelease",
                get(|| async { r#"{"version":"0.2.0-dev.1"}"# }),
            )
            .route(
                "/npm/huge",
                get(|| async { " ".repeat(MAX_NPM_RESPONSE_BYTES + 16) }),
            )
            .route(
                "/simple/agy-companion/",
                get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get(http::header::ACCEPT)
                            .and_then(|v| v.to_str().ok()),
                        Some(PYPI_SIMPLE_ACCEPT_HEADER)
                    );
                    (
                        StatusCode::OK,
                        [(http::header::ETAG, "\"pypi-e1\"")],
                        r#"{
                            "meta": {"api-version": "1.1"},
                            "name": "agy-companion",
                            "files": [
                                {"filename": "agy_companion-0.2.1-py3-none-manylinux_2_17_x86_64.whl", "yanked": false},
                                {"filename": "agy_companion-0.2.5-py3-none-any.whl", "yanked": true},
                                {"filename": "agy_companion-0.2.6-py3-none-any.whl", "yanked": "regression in parser"},
                                {"filename": "agy_companion-0.2.7-py3-none-any.whl", "yanked": ""},
                                {"filename": "agy-companion-0.2.3.tar.gz", "yanked": null},
                                {"filename": "agy_companion-0.3.0-dev.1-py3-none-any.whl", "yanked": false},
                                {"filename": "agy_companion-0.3.0.dev1-py3-none-any.whl", "yanked": false},
                                {"filename": "other_pkg-9.9.9-py3-none-any.whl", "yanked": false}
                            ]
                        }"#,
                    )
                        .into_response()
                }),
            )
            .route(
                "/simple/agy-companion",
                get(|| async {
                    (
                        StatusCode::MOVED_PERMANENTLY,
                        [(http::header::LOCATION, "/simple/agy-companion/")],
                    )
                        .into_response()
                }),
            )
            .route(
                "/pypi/legacy",
                get(|| async { r#"{"info":{"version":"0.2.4","yanked":false}}"# }),
            )
            .route(
                "/pypi/legacy-yanked-str",
                get(|| async { r#"{"info":{"version":"0.2.4","yanked":"bad build"}}"# }),
            )
            .route(
                "/gh/api/ok",
                get(move |headers: HeaderMap| {
                    let hits = Arc::clone(&gh_api_hits_c);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(
                            headers
                                .get(http::header::ACCEPT)
                                .and_then(|v| v.to_str().ok()),
                            Some(GITHUB_API_ACCEPT_HEADER)
                        );
                        if headers
                            .get(http::header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some("W/\"gh-e1\"")
                        {
                            return StatusCode::NOT_MODIFIED.into_response();
                        }
                        (
                            StatusCode::OK,
                            [(http::header::ETAG, "W/\"gh-e1\"")],
                            r#"{"tag_name":"v0.2.8","draft":false,"prerelease":false}"#,
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/gh/api/rate-limited",
                get(|| async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(http::header::RETRY_AFTER, "120")],
                        r#"{"message":"API rate limit exceeded"}"#,
                    )
                        .into_response()
                }),
            )
            .route(
                "/gh/web/latest",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [(
                            http::header::LOCATION,
                            "https://github.com/Jacksunwei/agy-companion/releases/tag/v0.2.9",
                        )],
                    )
                        .into_response()
                }),
            )
            .route(
                "/gh/web/bad-redirect",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [(
                            http::header::LOCATION,
                            "https://evil.example/releases/tag/v9.9.9",
                        )],
                    )
                        .into_response()
                }),
            );

        let (base, server) = spawn_mock_registry(router).await;

        // 1. npm 200 + ETag -> conditional 304 Not Modified updating ETag.
        let fetcher = HttpVersionFetcher::new(
            "agy-companion/0.1.0",
            format!("{base}/npm/latest"),
            format!("{base}/simple/agy-companion/"),
            format!("{base}/gh/api/ok"),
            format!("{base}/gh/web/latest"),
        )
        .expect("fetcher");

        let first = fetcher
            .fetch_latest(InstallChannel::Npx, None, T0)
            .await
            .expect("npm 200");
        assert_eq!(
            first,
            FetchVersionOutcome::Modified {
                latest_version: "0.2.0".to_string(),
                etag: Some("\"npm-e1\"".to_string()),
            }
        );
        let second = fetcher
            .fetch_latest(InstallChannel::Npx, Some("\"npm-e1\""), T0 + 1000)
            .await
            .expect("npm 304");
        assert_eq!(
            second,
            FetchVersionOutcome::NotModified {
                etag: Some("\"npm-e2\"".to_string()),
            }
        );
        assert_eq!(npm_hits.load(Ordering::SeqCst), 2);

        // 2. PyPI PEP 691 Simple JSON: skips bool-yanked, string-yanked, prereleases, wrong pkg;
        //    picks max stable `0.2.3` (`agy-companion-0.2.3.tar.gz` > `agy_companion-0.2.1-...whl`).
        let pypi = fetcher
            .fetch_latest(InstallChannel::Uvx, None, T0)
            .await
            .expect("pypi pep691");
        assert_eq!(
            pypi,
            FetchVersionOutcome::Modified {
                latest_version: "0.2.3".to_string(),
                etag: Some("\"pypi-e1\"".to_string()),
            }
        );

        // 3. PyPI omitting trailing `/` returns 301 -> rejected under S3 Policy::none().
        let pypi_no_slash = HttpVersionFetcher::new(
            "agy-companion/0.1.0",
            format!("{base}/npm/prerelease"),
            format!("{base}/simple/agy-companion"),
            format!("{base}/gh/api/rate-limited"),
            format!("{base}/gh/web/latest"),
        )
        .expect("fetcher2");
        assert!(
            pypi_no_slash
                .fetch_latest(InstallChannel::Uvx, None, T0)
                .await
                .is_err(),
            "301 without trailing slash must be rejected"
        );
        assert!(
            pypi_no_slash
                .fetch_latest(InstallChannel::Npx, None, T0)
                .await
                .is_err(),
            "npm prerelease must be rejected"
        );

        // 4. Legacy PyPI `/json` compatibility + string-yanked rejection.
        let pypi_legacy = HttpVersionFetcher::new(
            "agy-companion/0.1.0",
            format!("{base}/npm/huge"),
            format!("{base}/pypi/legacy"),
            format!("{base}/gh/api/rate-limited"),
            format!("{base}/gh/web/bad-redirect"),
        )
        .expect("fetcher3");
        assert_eq!(
            pypi_legacy
                .fetch_latest(InstallChannel::Uvx, None, T0)
                .await
                .expect("legacy pypi"),
            FetchVersionOutcome::Modified {
                latest_version: "0.2.4".to_string(),
                etag: None,
            }
        );
        assert!(
            pypi_legacy
                .fetch_latest(InstallChannel::Npx, None, T0)
                .await
                .is_err(),
            "oversized npm response must be rejected"
        );

        let pypi_legacy_yanked = HttpVersionFetcher::new(
            "agy-companion/0.1.0",
            format!("{base}/npm/latest"),
            format!("{base}/pypi/legacy-yanked-str"),
            format!("{base}/gh/api/ok"),
            format!("{base}/gh/web/latest"),
        )
        .expect("fetcher4");
        assert!(
            pypi_legacy_yanked
                .fetch_latest(InstallChannel::Uvx, None, T0)
                .await
                .is_err()
        );

        // 5. GitHub API ETag + 304 Not Modified on Direct/Local.
        let gh_first = fetcher
            .fetch_latest(InstallChannel::Direct, None, T0)
            .await
            .expect("gh 200");
        assert_eq!(
            gh_first,
            FetchVersionOutcome::Modified {
                latest_version: "0.2.8".to_string(),
                etag: Some("W/\"gh-e1\"".to_string()),
            }
        );
        let gh_304 = fetcher
            .fetch_latest(InstallChannel::Local, Some("W/\"gh-e1\""), T0 + 1000)
            .await
            .expect("gh 304");
        assert_eq!(gh_304, FetchVersionOutcome::NotModified { etag: None });
        assert_eq!(gh_api_hits.load(Ordering::SeqCst), 2);

        // 6. GitHub API 429 -> mandatory 302 NAT fallback succeeds when Location matches prefix!
        let gh_fallback = pypi_no_slash
            .fetch_latest(InstallChannel::Direct, None, T0)
            .await
            .expect("gh 429->302 fallback");
        assert_eq!(
            gh_fallback,
            FetchVersionOutcome::Modified {
                latest_version: "0.2.9".to_string(),
                etag: None,
            }
        );

        // 7. GitHub API 429 with bad fallback Location -> preserves RateLimited { retry_after: 120s }!
        let gh_bad_fb = pypi_legacy
            .fetch_latest(InstallChannel::Direct, None, T0)
            .await
            .expect_err("bad fallback must preserve RateLimited");
        assert_eq!(
            gh_bad_fb.kind,
            CheckErrorKind::RateLimited {
                retry_after: Some(Duration::from_secs(120))
            }
        );

        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn update_check_lock_deduplicates_background_checks_across_windows() {
        let tmp = TempDir::new().expect("tmp");
        let data_dir = tmp.path().join("data");
        let cfg_path = tmp.path().join("config.json");
        let clock = Arc::new(FakeClock::new(T0));
        let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
            latest_version: "0.2.0".to_string(),
            etag: Some("\"e-win\"".to_string()),
        })]));

        let mut opts = UpdateManagerOptions::for_paths(cfg_path, data_dir.clone());
        opts.current_version = "0.1.0".to_string();
        opts.disabled_by_env = Some(false);
        opts.default_channel_override = Some(InstallChannel::Npx);
        opts.clock = Some(clock.clone());
        opts.fetcher = Some(fetcher.clone());
        let mgr = UpdateManager::new(opts).expect("mgr");

        // Hold UpdateCheckLock externally (simulating sibling Window A checking).
        let held_lock = UpdateCheckLock::try_acquire(&data_dir)
            .expect("try_acquire")
            .expect("lock acquired");

        // Background auto-check skips when UpdateCheckLock is held -> 0 fetches!
        mgr.check_if_due().await;
        assert_eq!(fetcher.call_count(), 0);

        // Manual check bypasses UpdateCheckLock -> succeeds immediately!
        let manual = mgr.check_update_manual().await;
        assert_eq!(manual.state, UpdateLifecycleState::Available);
        assert_eq!(manual.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(fetcher.call_count(), 1);

        drop(held_lock);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn successful_200_check_clears_persisted_failed_upgrade_on_disk_and_in_memory() {
        let tmp = TempDir::new().expect("tmp");
        let data_dir = tmp.path().join("data");
        let cfg_path = tmp.path().join("config.json");
        let state_path = update_state_path(&data_dir);
        let clock = Arc::new(FakeClock::new(T0));

        // Seed a persisted Failed upgrade on disk.
        save_update_state(
            &state_path,
            &UpdateState {
                checked_at_ms: Some(T0 - 60_000),
                latest_version: Some("0.2.0".to_string()),
                last_upgrade: Some(LastUpgradeRecord {
                    target_version: "0.2.0".to_string(),
                    started_at_ms: T0 - 30_000,
                    finished_at_ms: Some(T0 - 20_000),
                    outcome: UpgradeOutcome::Failed,
                    error: Some("previous upgrade failed".to_string()),
                }),
                ..UpdateState::new(InstallChannel::Npx)
            },
        )
        .unwrap();

        let fetcher = Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
            latest_version: "0.2.0".to_string(),
            etag: Some("\"e-clear-fail\"".to_string()),
        })]));
        let mut opts = UpdateManagerOptions::for_paths(cfg_path, data_dir);
        opts.current_version = "0.1.0".to_string();
        opts.disabled_by_env = Some(false);
        opts.executable_override = Some(Some(PathBuf::from("/usr/local/bin/npx")));
        opts.clock = Some(clock);
        opts.fetcher = Some(fetcher);
        let mgr = UpdateManager::new(opts).expect("mgr");

        assert_eq!(mgr.get_status().state, UpdateLifecycleState::Failed);

        let after = mgr.check_update_manual().await;
        assert_eq!(
            after.state,
            UpdateLifecycleState::Available,
            "200 OK check must clear stale Failed upgrade in memory"
        );
        assert_eq!(after.error, None);

        let persisted = load_update_state(&state_path)
            .expect("load state")
            .expect("state exists");
        assert_eq!(
            persisted.last_upgrade, None,
            "200 OK check must clear stale Failed upgrade on disk too (not restore via merge)"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_axis_config_opt_out_vs_env_kill_switch_and_error_preserves_cache() {
        let tmp = TempDir::new().expect("tmp");
        let data_dir = tmp.path().join("data");
        let cfg_path = tmp.path().join("config.json");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);

        let router = Router::new().route(
            "/npm/latest",
            get(move || {
                let h = Arc::clone(&hits_c);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        [(http::header::ETAG, "\"e-opt\"")],
                        r#"{"version":"0.2.0"}"#,
                    )
                }
            }),
        );
        let (base, server) = spawn_mock_registry(router).await;

        // Axis 1: config.check_for_updates == Some(false) (env unset):
        // - auto checks disabled (0 HTTP)
        // - snapshot.state is normal (NOT Disabled)
        // - manual check_update_manual() STILL WORKS!
        let cfg = Config {
            check_for_updates: Some(false),
            ..Default::default()
        };
        cfg.save_secure(&cfg_path).unwrap();

        let mut opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts.current_version = "0.1.0".to_string();
        opts.disabled_by_env = Some(false);
        opts.default_channel_override = Some(InstallChannel::Npx);
        opts.npm_registry_url = format!("{base}/npm/latest");
        let mgr = UpdateManager::new(opts).expect("mgr");

        assert!(!mgr.auto_check_enabled_for_config(Some(&cfg)));
        assert!(!mgr.auto_check_disabled_by_env());
        assert_eq!(
            mgr.snapshot_for_config(&cfg).state,
            UpdateLifecycleState::UpToDate,
            "config opt-out must NOT force UpdateLifecycleState::Disabled"
        );

        mgr.check_if_due().await;
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "config opt-out must make 0 automatic background HTTP calls"
        );

        let manual = mgr.check_update_manual().await;
        assert_eq!(manual.state, UpdateLifecycleState::Available);
        assert_eq!(manual.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(mgr.manual_cooldown_remaining_secs(), None);
        assert!(mgr.last_attempt_at_ms().is_some());
        assert!(!mgr.checking());
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "manual check must remain enabled when only config.check_for_updates == false"
        );

        // Immediate repeat manual check hits 60s cooldown and exposes remaining seconds for PR 3.
        let throttled = mgr.check_update_manual().await;
        assert_eq!(throttled.state, UpdateLifecycleState::Available);
        assert!(
            mgr.manual_cooldown_remaining_secs().is_some_and(|s| s > 0),
            "repeat manual check must expose manual_cooldown_remaining_secs"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // notify_config_auto_check_changed updates lock-free atomic flag immediately.
        mgr.notify_config_auto_check_changed(true);
        assert!(mgr.auto_check_enabled_for_config(None));
        mgr.notify_config_auto_check_changed(false);
        assert!(!mgr.auto_check_enabled_for_config(None));

        // Axis 2: env kill-switch -> Disabled, blocks auto + manual + upgrade, 0 HTTP!
        let mut env_opts = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        env_opts.current_version = "0.1.0".to_string();
        env_opts.disabled_by_env = Some(true);
        env_opts.default_channel_override = Some(InstallChannel::Npx);
        env_opts.npm_registry_url = format!("{base}/npm/latest");
        let env_mgr = Arc::new(UpdateManager::new(env_opts).expect("env mgr"));

        assert!(env_mgr.auto_check_disabled_by_env());
        assert!(!env_mgr.auto_check_enabled_for_config(None));
        assert_eq!(env_mgr.get_status().state, UpdateLifecycleState::Disabled);
        env_mgr.check_if_due().await;
        assert_eq!(
            env_mgr.check_update_manual().await.state,
            UpdateLifecycleState::Disabled
        );
        assert_eq!(
            env_mgr.start_upgrade().await.state,
            UpdateLifecycleState::Disabled
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "env kill-switch must make 0 outbound HTTP calls"
        );

        // Error preserves cached latest_version and checked_at_ms.
        let enabled_cfg = Config {
            check_for_updates: Some(true),
            ..Default::default()
        };
        enabled_cfg.save_secure(&cfg_path).unwrap();
        let state_path = update_state_path(&data_dir);
        save_update_state(
            &state_path,
            &UpdateState {
                checked_at_ms: Some(1_000),
                latest_version: Some("0.2.0".to_string()),
                ..UpdateState::new(InstallChannel::Npx)
            },
        )
        .unwrap();
        let mut err_opts = UpdateManagerOptions::for_paths(cfg_path, data_dir);
        err_opts.current_version = "0.1.0".to_string();
        err_opts.disabled_by_env = Some(false);
        err_opts.default_channel_override = Some(InstallChannel::Npx);
        err_opts.npm_registry_url = "http://127.0.0.1:1/unreachable".to_string();
        let err_mgr = UpdateManager::new(err_opts).expect("err mgr");
        err_mgr.check_if_due().await;
        let after = err_mgr.get_status();
        assert_eq!(after.state, UpdateLifecycleState::Available);
        assert_eq!(after.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(after.checked_at_ms, Some(1_000));

        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_upgrade_guards_idempotency_0600_log_window_b_reconcile_and_dual_clock_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("tmp");
        let data_dir = tmp.path().join("data");
        let cfg_path = tmp.path().join("config.json");
        let fake_npx = tmp.path().join("fake-npx");
        let marker = tmp.path().join("argv.txt");

        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nsleep 0.25\necho 'upgrade ok'\nexit 0\n",
            marker.display()
        );
        fs::write(&fake_npx, script).unwrap();
        fs::set_permissions(&fake_npx, fs::Permissions::from_mode(0o755)).unwrap();

        // 1. Refuse cleanly when latest_version == None (no bogus LastUpgradeRecord written).
        let mut opts_none = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts_none.current_version = "0.1.0".to_string();
        opts_none.disabled_by_env = Some(false);
        opts_none.default_channel_override = Some(InstallChannel::Npx);
        opts_none.executable_override = Some(Some(fake_npx.clone()));
        let mgr_none = Arc::new(UpdateManager::new(opts_none).expect("mgr_none"));
        let refused_none = mgr_none.start_upgrade().await;
        assert_eq!(refused_none.state, UpdateLifecycleState::UpToDate);
        assert!(refused_none.error.is_some());
        assert!(
            load_update_state(&update_state_path(&data_dir))
                .unwrap()
                .is_none(),
            "refusing latest_version==None must not persist bogus LastUpgradeRecord"
        );

        // 2. Direct / Local channels support one-click upgrade when a runner is available,
        //    spawning static npx argv, and fail cleanly without spawning when no runner exists.
        for channel in [InstallChannel::Direct, InstallChannel::Local] {
            let ch_dir = tmp.path().join(format!("data-{}-ok", channel.as_str()));
            let ch_marker = tmp.path().join(format!("argv-{}.txt", channel.as_str()));
            let ch_npx = tmp.path().join(format!("fake-npx-{}", channel.as_str()));
            let ch_script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
                ch_marker.display()
            );
            fs::write(&ch_npx, ch_script).unwrap();
            fs::set_permissions(&ch_npx, fs::Permissions::from_mode(0o755)).unwrap();

            let mut opts_ch = UpdateManagerOptions::for_paths(cfg_path.clone(), ch_dir.clone());
            opts_ch.current_version = "0.1.0".to_string();
            opts_ch.disabled_by_env = Some(false);
            opts_ch.default_channel_override = Some(channel);
            opts_ch.executable_override = Some(Some(ch_npx));
            let mgr_ch = Arc::new(UpdateManager::new(opts_ch).expect("mgr_ch"));
            {
                let mut inner = mgr_ch.inner.write().unwrap();
                inner.state.latest_version = Some("0.2.0".to_string());
            }
            let before = mgr_ch.get_status();
            assert!(
                before.can_one_click_upgrade,
                "{channel} with resolved runner must advertise can_one_click_upgrade=true"
            );
            assert_eq!(
                before.fallback_command,
                "npx -y agy-companion@latest install"
            );

            let started = mgr_ch.start_upgrade().await;
            assert!(
                matches!(
                    started.state,
                    UpdateLifecycleState::Upgrading | UpdateLifecycleState::Upgraded
                ),
                "expected Upgrading or already-reaped Upgraded, got {:?}",
                started.state
            );
            assert!(
                started.error.is_none(),
                "unexpected error: {:?}",
                started.error
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if mgr_ch.get_status().state == UpdateLifecycleState::Upgraded {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            assert_eq!(mgr_ch.get_status().state, UpdateLifecycleState::Upgraded);
            assert_eq!(
                fs::read_to_string(&ch_marker).unwrap(),
                "-y\nagy-companion@latest\ninstall\n--channel\nnpx\n",
                "{channel} one-click upgrade must pass static npx runner argv"
            );

            // Without any runner on PATH: can_one_click_upgrade == false and fails cleanly without spawning.
            let miss_dir = tmp
                .path()
                .join(format!("data-{}-missing", channel.as_str()));
            let mut opts_miss = UpdateManagerOptions::for_paths(cfg_path.clone(), miss_dir);
            opts_miss.current_version = "0.1.0".to_string();
            opts_miss.disabled_by_env = Some(false);
            opts_miss.default_channel_override = Some(channel);
            opts_miss.executable_override = Some(None);
            let mgr_miss = Arc::new(UpdateManager::new(opts_miss).expect("mgr_miss"));
            {
                let mut inner = mgr_miss.inner.write().unwrap();
                inner.state.latest_version = Some("0.2.0".to_string());
            }
            assert!(
                !mgr_miss.get_status().can_one_click_upgrade,
                "{channel} with no runner must advertise can_one_click_upgrade=false"
            );
            let failed = mgr_miss.start_upgrade().await;
            assert!(!failed.can_one_click_upgrade);
            assert_eq!(failed.state, UpdateLifecycleState::Failed);
            assert!(
                failed
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("npx or uvx not found on PATH")),
                "unexpected missing-runner error for {channel}: {:?}",
                failed.error
            );
        }

        // 3. Valid upgrade with newer latest_version: idempotent, writes 0600 log + start_token lock,
        //    and Window B fast-reconciles from Upgrading -> Upgraded!
        let now_ms = SystemClock::new().wall_now_ms();
        save_update_state(
            &update_state_path(&data_dir),
            &UpdateState {
                checked_at_ms: Some(now_ms),
                next_due_at_ms: Some(now_ms + 3_600 * 1_000),
                latest_version: Some("0.2.0".to_string()),
                ..UpdateState::new(InstallChannel::Npx)
            },
        )
        .unwrap();

        let hermetic_fetcher = Arc::new(MockFetcher::new(vec![]));
        let mut opts_a = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts_a.current_version = "0.1.0".to_string();
        opts_a.disabled_by_env = Some(false);
        opts_a.executable_override = Some(Some(fake_npx.clone()));
        opts_a.upgrade_timeout = Duration::from_secs(10);
        opts_a.fetcher = Some(hermetic_fetcher.clone());
        let mgr_a = Arc::new(UpdateManager::new(opts_a).expect("mgr_a"));

        let mut opts_b = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts_b.current_version = "0.1.0".to_string();
        opts_b.disabled_by_env = Some(false);
        opts_b.executable_override = Some(Some(fake_npx.clone()));
        opts_b.startup_delay = Duration::ZERO;
        opts_b.window_b_reconcile_interval = Duration::from_millis(40);
        opts_b.fetcher = Some(hermetic_fetcher.clone());
        let mgr_b = Arc::new(UpdateManager::new(opts_b).expect("mgr_b"));
        let (tx_b, rx_b) = tokio::sync::watch::channel(false);
        let bg_b = mgr_b.spawn_background_loop(rx_b);

        let first = mgr_a.start_upgrade().await;
        assert_eq!(first.state, UpdateLifecycleState::Upgrading);

        // Lock must record OS start_token on Unix.
        if let Some(lock) = read_upgrade_lock(&data_dir.join(UPGRADE_LOCK_FILENAME)) {
            assert!(
                lock.start_token.is_some(),
                "upgrade.lock must populate start_token on Unix"
            );
        }

        // Second call on Window A is idempotent.
        assert_eq!(
            mgr_a.start_upgrade().await.state,
            UpdateLifecycleState::Upgrading
        );

        // Window B clicks start_upgrade while Window A is running -> sees active lock -> Upgrading,
        // then fast-reconciles to Upgraded once Window A finishes (never wedges!).
        assert_eq!(
            mgr_b.start_upgrade().await.state,
            UpdateLifecycleState::Upgrading
        );

        for _ in 0..120 {
            if mgr_a.get_status().state == UpdateLifecycleState::Upgraded
                && mgr_b.get_status().state == UpdateLifecycleState::Upgraded
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            hermetic_fetcher.call_count(),
            0,
            "fresh cache must make 0 background fetches during upgrade test"
        );
        assert_eq!(mgr_a.get_status().state, UpdateLifecycleState::Upgraded);
        assert_eq!(
            mgr_b.get_status().state,
            UpdateLifecycleState::Upgraded,
            "Window B must fast-reconcile out of Upgrading once Window A completes"
        );
        assert!(!data_dir.join(UPGRADE_LOCK_FILENAME).exists());

        let log_path = data_dir.join(UPGRADE_LOG_FILENAME);
        let log_mode = fs::metadata(&log_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(log_mode, 0o600);
        assert!(
            fs::read_to_string(&log_path)
                .unwrap()
                .contains("upgrade ok")
        );
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            "-y\nagy-companion@latest\ninstall\n--channel\nnpx\n"
        );

        let _ = tx_b.send(true);
        let _ = bg_b.await;

        // 4. Dual-clock upgrade waiter wall-clock ceiling (30m simulated via FakeClock):
        //    even while mono budget (180s) has not elapsed, jumping wall clock past ceiling reaps child!
        let sleep_npx = tmp.path().join("sleep-npx");
        fs::write(&sleep_npx, "#!/bin/sh\nsleep 30\n").unwrap();
        fs::set_permissions(&sleep_npx, fs::Permissions::from_mode(0o755)).unwrap();

        let data_dir2 = tmp.path().join("data-timeout");
        save_update_state(
            &update_state_path(&data_dir2),
            &UpdateState {
                checked_at_ms: Some(T0),
                latest_version: Some("0.2.0".to_string()),
                ..UpdateState::new(InstallChannel::Npx)
            },
        )
        .unwrap();
        let clock = Arc::new(FakeClock::new(T0));
        let mut opts_t = UpdateManagerOptions::for_paths(cfg_path, data_dir2);
        opts_t.current_version = "0.1.0".to_string();
        opts_t.disabled_by_env = Some(false);
        opts_t.executable_override = Some(Some(sleep_npx));
        opts_t.upgrade_timeout = Duration::from_secs(180);
        opts_t.upgrade_hard_wall_timeout = Duration::from_secs(30 * 60);
        opts_t.clock = Some(clock.clone());
        let mgr_t = Arc::new(UpdateManager::new(opts_t).expect("mgr_t"));

        assert_eq!(
            mgr_t.start_upgrade().await.state,
            UpdateLifecycleState::Upgrading
        );
        // Simulate overnight Unix sleep (+31m wall, 0s mono) -> dual-clock waiter reaps child!
        clock.sleep_unix(Duration::from_secs(31 * 60));

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if mgr_t.get_status().state == UpdateLifecycleState::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let timed_out = mgr_t.get_status();
        assert_eq!(timed_out.state, UpdateLifecycleState::Failed);
        assert!(
            timed_out
                .error
                .as_deref()
                .is_some_and(|e| e.contains("wall-clock")),
            "expected wall-clock timeout error, got {:?}",
            timed_out.error
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_upgrade_uses_runtime_data_dir_cwd_and_surfaces_sanitized_log_hint() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("tmp");
        let cfg_path = tmp.path().join("config.json");
        let data_dir = tmp.path().join("runtime-data");
        let cwd_marker = tmp.path().join("child-cwd.txt");

        // 1. Child runs with current_dir == runtime_data_dir (verified via `pwd -P`),
        //    never inheriting the parent's cwd.
        let ok_stub = tmp.path().join("fake-npx-cwd");
        fs::write(
            &ok_stub,
            format!("#!/bin/sh\npwd -P > '{}'\nexit 0\n", cwd_marker.display()),
        )
        .unwrap();
        fs::set_permissions(&ok_stub, fs::Permissions::from_mode(0o755)).unwrap();

        let mut opts_ok = UpdateManagerOptions::for_paths(cfg_path.clone(), data_dir.clone());
        opts_ok.current_version = "0.1.0".to_string();
        opts_ok.disabled_by_env = Some(false);
        opts_ok.default_channel_override = Some(InstallChannel::Local);
        opts_ok.executable_override = Some(Some(ok_stub));
        let mgr_ok = Arc::new(UpdateManager::new(opts_ok).expect("mgr_ok"));
        {
            let mut inner = mgr_ok.inner.write().unwrap();
            inner.state.latest_version = Some("0.2.0".to_string());
        }
        let _ = mgr_ok.start_upgrade().await;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if mgr_ok.get_status().state == UpdateLifecycleState::Upgraded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(mgr_ok.get_status().state, UpdateLifecycleState::Upgraded);
        let observed_cwd = fs::read_to_string(&cwd_marker).unwrap();
        let expected_cwd = fs::canonicalize(&data_dir).unwrap();
        assert_eq!(
            Path::new(observed_cwd.trim()),
            expected_cwd.as_path(),
            "upgrade child must execute inside runtime_data_dir"
        );

        // 2. Non-zero exit surfaces a sanitized error line from upgrade.log (skipping
        //    stack frames and secret-bearing lines).
        let fail_dir = tmp.path().join("runtime-fail");
        let fail_stub = tmp.path().join("fake-npx-fail");
        fs::write(
            &fail_stub,
            "#!/bin/sh\necho 'Authorization: Bearer secret-tok' >&2\necho 'Error: ENOENT: simulated registry failure' >&2\necho '    at Object.<anonymous> (cli.js:1:1)' >&2\necho 'Node.js v24.16.0' >&2\nexit 7\n",
        )
        .unwrap();
        fs::set_permissions(&fail_stub, fs::Permissions::from_mode(0o755)).unwrap();

        let mut opts_fail = UpdateManagerOptions::for_paths(cfg_path, fail_dir);
        opts_fail.current_version = "0.1.0".to_string();
        opts_fail.disabled_by_env = Some(false);
        opts_fail.default_channel_override = Some(InstallChannel::Npx);
        opts_fail.executable_override = Some(Some(fail_stub));
        let mgr_fail = Arc::new(UpdateManager::new(opts_fail).expect("mgr_fail"));
        {
            let mut inner = mgr_fail.inner.write().unwrap();
            inner.state.latest_version = Some("0.2.0".to_string());
        }
        let _ = mgr_fail.start_upgrade().await;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if mgr_fail.get_status().state == UpdateLifecycleState::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let failed = mgr_fail.get_status();
        assert_eq!(failed.state, UpdateLifecycleState::Failed);
        let err_msg = failed.error.as_deref().unwrap_or("");
        assert!(
            err_msg.contains("status 7") && err_msg.contains("simulated registry failure"),
            "expected status + sanitized upgrade.log hint, got: {err_msg:?}"
        );
        assert!(
            !err_msg.contains("secret-tok"),
            "must never leak Bearer tokens from upgrade.log: {err_msg:?}"
        );
    }

    #[tokio::test]
    async fn local_and_direct_checks_align_with_resolved_upgrade_runner_and_scope_etag() {
        let tmp = TempDir::new().expect("tmp");
        let cfg_path = tmp.path().join("config.json");
        let fake_npx = tmp.path().join("fake-npx");

        // 1. Local install with npx runner available checks npm (InstallChannel::Npx),
        //    scopes etag_channel = Some(Npx), and preserves install_channel = Local.
        let dir_with_runner = tmp.path().join("data-local-runner");
        let fetcher_runner = Arc::new(MockFetcher::new(vec![
            Ok(FetchVersionOutcome::Modified {
                latest_version: "0.2.0".to_string(),
                etag: Some("\"npm-etag-1\"".to_string()),
            }),
            Ok(FetchVersionOutcome::NotModified { etag: None }),
        ]));
        let mut opts_runner =
            UpdateManagerOptions::for_paths(cfg_path.clone(), dir_with_runner.clone());
        opts_runner.current_version = "0.1.0".to_string();
        opts_runner.disabled_by_env = Some(false);
        opts_runner.default_channel_override = Some(InstallChannel::Local);
        opts_runner.executable_override = Some(Some(fake_npx));
        opts_runner.clock = Some(Arc::new(FakeClock::new(1_700_000_000_000)));
        opts_runner.fetcher = Some(fetcher_runner.clone());
        let mgr_runner = UpdateManager::new(opts_runner).expect("mgr_runner");

        let snap1 = mgr_runner.check_update_manual().await;
        assert_eq!(snap1.channel, InstallChannel::Local);
        assert_eq!(snap1.latest_version.as_deref(), Some("0.2.0"));
        assert!(snap1.can_one_click_upgrade);

        let disk_state = load_update_state(&update_state_path(&dir_with_runner))
            .unwrap()
            .expect("persisted state");
        assert_eq!(disk_state.install_channel, InstallChannel::Local);
        assert_eq!(disk_state.etag_channel, Some(InstallChannel::Npx));
        assert_eq!(disk_state.etag.as_deref(), Some("\"npm-etag-1\""));

        let calls_1 = fetcher_runner.recorded_calls();
        assert_eq!(calls_1.len(), 1);
        assert_eq!(calls_1[0].0, InstallChannel::Npx);
        assert_eq!(calls_1[0].1, None);

        // 2. Local install with NO runner on PATH falls back to GitHub Releases (Local)
        //    and does NOT send an npm-scoped ETag to GitHub.
        let fetcher_no_runner =
            Arc::new(MockFetcher::new(vec![Ok(FetchVersionOutcome::Modified {
                latest_version: "0.2.1".to_string(),
                etag: Some("W/\"gh-etag-1\"".to_string()),
            })]));
        let mut opts_none = UpdateManagerOptions::for_paths(cfg_path, dir_with_runner.clone());
        opts_none.current_version = "0.1.0".to_string();
        opts_none.disabled_by_env = Some(false);
        opts_none.default_channel_override = Some(InstallChannel::Local);
        opts_none.executable_override = Some(None);
        opts_none.clock = Some(Arc::new(FakeClock::new(1_700_000_100_000)));
        opts_none.fetcher = Some(fetcher_no_runner.clone());
        let mgr_none = UpdateManager::new(opts_none).expect("mgr_none");

        let snap2 = mgr_none.check_update_manual().await;
        assert_eq!(snap2.channel, InstallChannel::Local);
        assert_eq!(snap2.latest_version.as_deref(), Some("0.2.1"));
        assert!(!snap2.can_one_click_upgrade);

        let calls_2 = fetcher_no_runner.recorded_calls();
        assert_eq!(calls_2.len(), 1);
        assert_eq!(calls_2[0].0, InstallChannel::Local);
        assert_eq!(
            calls_2[0].1, None,
            "npm-scoped ETag must never be sent when falling back to GitHub Releases"
        );
    }
}
