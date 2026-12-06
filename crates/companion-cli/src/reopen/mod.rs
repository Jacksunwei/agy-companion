//! Windows "Reopen with Companion".
//!
//! Antigravity only routes through the proxy when `agy-companion launch` started it. When the
//! user opened it from the taskbar instead, the Aux Panel offers a one-click fix: the sidecar
//! spawns a helper (`agy-companion launch --after-exit <antigravity-pid>`) that waits for the
//! user to quit Antigravity — it never kills Antigravity — and then runs the normal launch flow.
//!
//! The helper must outlive Antigravity, but the sidecar runs inside a `KILL_ON_JOB_CLOSE` job
//! that denies breakaway, so a plain detached child would die with Antigravity. The Windows
//! platform therefore creates the helper through WMI `Win32_Process.Create` (see
//! `docs/design/dock-launcher-and-install.md`). `reopen.lock` records the helper's pid and OS
//! start token so a dead or recycled pid (cancel, crash, reboot) never shows "Waiting" forever.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use companion_core::fs_safe::{self, SymlinkPolicy};
use companion_core::write_atomic_secure;
use serde::{Deserialize, Serialize};

use crate::CliError;

#[cfg(windows)]
mod windows;

pub const REOPEN_LOCK_FILENAME: &str = "reopen.lock";
pub const REOPEN_UNSUPPORTED_MESSAGE: &str = "Reopen with Companion is only available on Windows.";
const MAX_REOPEN_LOCK_BYTES: u64 = 4096;
/// How often the helper checks whether Antigravity has exited.
const AFTER_EXIT_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Pause between the main process exiting and relaunching, so Electron's single-instance lock
/// and the old window's child processes are gone before the new instance starts.
const AFTER_EXIT_SETTLE: Duration = Duration::from_millis(1500);
/// Hops from the sidecar up to the Antigravity main process (sidecar -> language_server -> main).
#[cfg(any(windows, test))]
const MAX_ANCESTOR_HOPS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReopenLockInfo {
    pub pid: u32,
    pub start_token: String,
    pub antigravity_pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AntigravityMain {
    pub pid: u32,
    pub exe: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpawnedHelper {
    pub pid: u32,
    pub start_token: Option<String>,
}

/// OS boundary for the reopen flow; faked in tests so nothing touches the real Antigravity.
pub(crate) trait ReopenPlatform: Send + Sync {
    fn find_antigravity_main(&self) -> Result<AntigravityMain, String>;
    /// Starts `command_line` outside Antigravity's job, hidden, in `cwd`, with a fresh user env.
    fn spawn_helper(&self, command_line: &str, cwd: &Path) -> Result<SpawnedHelper, String>;
    /// Opaque OS creation-time token for `pid`, or `None` when no such process is running.
    fn process_start_token(&self, pid: u32) -> Option<String>;
    fn kill_process(&self, pid: u32, start_token: &str);
}

/// Non-Windows hosts: Dock/Launcher hooks already cover relaunching, so the action is refused.
#[cfg(not(windows))]
struct UnsupportedReopenPlatform;

#[cfg(not(windows))]
impl ReopenPlatform for UnsupportedReopenPlatform {
    fn find_antigravity_main(&self) -> Result<AntigravityMain, String> {
        Err(REOPEN_UNSUPPORTED_MESSAGE.to_string())
    }
    fn spawn_helper(&self, _command_line: &str, _cwd: &Path) -> Result<SpawnedHelper, String> {
        Err(REOPEN_UNSUPPORTED_MESSAGE.to_string())
    }
    fn process_start_token(&self, _pid: u32) -> Option<String> {
        None
    }
    fn kill_process(&self, _pid: u32, _start_token: &str) {}
}

fn default_platform() -> Arc<dyn ReopenPlatform> {
    #[cfg(windows)]
    {
        Arc::new(windows::WindowsReopenPlatform)
    }
    #[cfg(not(windows))]
    {
        Arc::new(UnsupportedReopenPlatform)
    }
}

/// One row of the OS process table, as reported by `Win32_Process`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ProcessRow {
    #[serde(rename = "ProcessId")]
    pub pid: u32,
    #[serde(rename = "ParentProcessId")]
    pub parent_pid: u32,
    #[serde(rename = "Name", default)]
    pub name: Option<String>,
    #[serde(rename = "ExecutablePath", default)]
    pub exe: Option<String>,
    #[serde(rename = "CommandLine", default)]
    pub command_line: Option<String>,
}

/// Electron's main process is `Antigravity.exe` without a `--type=` (renderer/gpu/utility)
/// or Electron-as-Node script-runner flag (`--ms-enable-electron-run-as-node`, `--import`,
/// `--require`, `-e`, `--eval`), while preserving `-r` (`--reuse-window`).
#[cfg(any(windows, test))]
fn is_antigravity_main_row(row: &ProcessRow) -> bool {
    let is_antigravity = row
        .name
        .as_deref()
        .is_some_and(|name| name.eq_ignore_ascii_case("Antigravity.exe"));
    let is_child_or_script_runner = row.command_line.as_deref().is_some_and(|cmd| {
        cmd.split_whitespace().any(|raw| {
            let arg = raw.trim_matches('"');
            arg.starts_with("--type=")
                || arg == "--ms-enable-electron-run-as-node"
                || arg == "--import"
                || arg.starts_with("--import=")
                || arg == "--require"
                || arg.starts_with("--require=")
                || arg == "-e"
                || arg == "--eval"
                || arg.starts_with("--eval=")
        })
    });
    is_antigravity && !is_child_or_script_runner
}

fn is_windows_absolute_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let is_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let is_unc = raw.strip_prefix(r"\\").is_some_and(|rest| {
        let mut parts = rest.split('\\');
        matches!((parts.next(), parts.next()), (Some(s), Some(sh)) if !s.is_empty() && !sh.is_empty())
    });
    is_drive || is_unc
}

/// Walks parents from `self_pid` to the first Antigravity main process.
#[cfg(any(windows, test))]
pub(crate) fn find_antigravity_main_in(
    rows: &[ProcessRow],
    self_pid: u32,
) -> Option<AntigravityMain> {
    let by_pid: std::collections::HashMap<u32, &ProcessRow> =
        rows.iter().map(|row| (row.pid, row)).collect();
    let mut visited = std::collections::HashSet::new();
    visited.insert(self_pid);
    let mut current = by_pid.get(&self_pid)?.parent_pid;
    for _ in 0..MAX_ANCESTOR_HOPS {
        if current <= 4 || !visited.insert(current) {
            return None;
        }
        let row = by_pid.get(&current)?;
        if is_antigravity_main_row(row) {
            let exe_raw = row.exe.as_deref().filter(|e| !e.trim().is_empty())?;
            let exe = PathBuf::from(exe_raw);
            return (exe.is_absolute() || is_windows_absolute_path(exe_raw))
                .then_some(AntigravityMain { pid: row.pid, exe });
        }
        current = row.parent_pid;
    }
    None
}

fn quote_windows_path_arg(path: &Path) -> Result<String, String> {
    let raw = path
        .to_str()
        .ok_or_else(|| format!("path is not valid UTF-8: {}", path.display()))?;
    // Quoting is only unambiguous for absolute paths without quotes, control characters, or a
    // trailing backslash (which would escape the closing quote under CommandLineToArgvW rules).
    if raw.is_empty()
        || !(path.is_absolute() || is_windows_absolute_path(raw))
        || raw.ends_with('\\')
        || raw.chars().any(|c| c == '"' || c.is_control())
    {
        return Err(format!("refusing to quote unsafe path: {}", path.display()));
    }
    Ok(format!("\"{raw}\""))
}

/// Fixed helper command line; only validated, quoted paths and integers are interpolated.
pub(crate) fn build_helper_command_line(
    helper_exe: &Path,
    antigravity: &AntigravityMain,
    config_path: &Path,
) -> Result<String, String> {
    Ok(format!(
        "{} launch --after-exit {} --config {} --app {}",
        quote_windows_path_arg(helper_exe)?,
        antigravity.pid,
        quote_windows_path_arg(config_path)?,
        quote_windows_path_arg(&antigravity.exe)?,
    ))
}

fn read_reopen_lock(path: &Path) -> Option<ReopenLockInfo> {
    match fs_safe::read_regular_file_utf8_bounded(
        path,
        MAX_REOPEN_LOCK_BYTES,
        SymlinkPolicy::Reject,
    ) {
        Ok(Some((raw, _))) => serde_json::from_str(&raw).ok(),
        _ => None,
    }
}

fn write_reopen_lock(path: &Path, info: &ReopenLockInfo) -> Result<(), String> {
    let mut payload = serde_json::to_string_pretty(info)
        .map_err(|err| format!("serialize reopen.lock: {err}"))?;
    payload.push('\n');
    write_atomic_secure(path, payload.as_bytes()).map_err(|err| format!("write reopen.lock: {err}"))
}

/// Removes `reopen.lock` only when it still names `own_pid` (the helper releasing itself).
pub(crate) fn release_reopen_lock_if_owned(lock_path: &Path, own_pid: u32) {
    if read_reopen_lock(lock_path).is_some_and(|lock| lock.pid == own_pid) {
        let _ = std::fs::remove_file(lock_path);
    }
}

fn helper_working_dir(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(PathBuf::from)
        .or_else(|| fs_safe::default_home_dir().filter(|p| p.is_dir()))
        .unwrap_or_else(std::env::temp_dir)
}

pub struct ReopenManager {
    lock_path: PathBuf,
    config_path: PathBuf,
    helper_exe: PathBuf,
    platform: Arc<dyn ReopenPlatform>,
    op_lock: Mutex<()>,
}

impl ReopenManager {
    pub(crate) fn with_platform(
        runtime_data_dir: &Path,
        config_path: PathBuf,
        helper_exe: PathBuf,
        platform: Arc<dyn ReopenPlatform>,
    ) -> Self {
        Self {
            lock_path: runtime_data_dir.join(REOPEN_LOCK_FILENAME),
            config_path,
            helper_exe,
            platform,
            op_lock: Mutex::new(()),
        }
    }

    /// Manager for the running sidecar: helpers re-exec this binary with this config.
    pub fn for_current_process(runtime_data_dir: &Path, config_path: PathBuf) -> Option<Self> {
        let helper_exe = std::env::current_exe().ok()?;
        let config_path = std::path::absolute(&config_path).ok()?;
        Some(Self::with_platform(
            runtime_data_dir,
            config_path,
            helper_exe,
            default_platform(),
        ))
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.op_lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn live_lock(&self) -> Option<ReopenLockInfo> {
        let lock = read_reopen_lock(&self.lock_path)?;
        let live = lock.pid > 4
            && self.platform.process_start_token(lock.pid).as_deref()
                == Some(lock.start_token.as_str());
        if live {
            Some(lock)
        } else {
            let _ = std::fs::remove_file(&self.lock_path);
            None
        }
    }

    /// True while the recorded helper is still the same live process. Blocking.
    pub fn is_pending(&self) -> bool {
        let _guard = self.guard();
        self.live_lock().is_some()
    }

    /// Spawns the waiting helper unless one is already live. Blocking.
    pub fn start(&self) -> Result<(), String> {
        let _guard = self.guard();
        if self.live_lock().is_some() {
            return Ok(());
        }
        let antigravity = self.platform.find_antigravity_main()?;
        let command_line =
            build_helper_command_line(&self.helper_exe, &antigravity, &self.config_path)?;
        let helper = self
            .platform
            .spawn_helper(&command_line, &helper_working_dir(&self.config_path))?;
        let Some(start_token) = helper.start_token else {
            if self.platform.process_start_token(antigravity.pid).is_none() {
                return Ok(());
            }
            return Err("helper process exited immediately".to_string());
        };
        let info = ReopenLockInfo {
            pid: helper.pid,
            start_token: start_token.clone(),
            antigravity_pid: antigravity.pid,
        };
        if let Err(err) = write_reopen_lock(&self.lock_path, &info) {
            // Without the lock the panel could neither show nor cancel the helper.
            self.platform.kill_process(info.pid, &start_token);
            return Err(err);
        }
        Ok(())
    }

    /// Stops the helper (never Antigravity) and clears the pending state. Blocking.
    pub fn cancel(&self) -> Result<(), String> {
        let _guard = self.guard();
        if let Some(lock) = self.live_lock() {
            self.platform.kill_process(lock.pid, &lock.start_token);
            let _ = std::fs::remove_file(&self.lock_path);
        }
        Ok(())
    }
}

/// Cancels any live reopen helper recorded in `dir/reopen.lock` and removes the lockfile.
///
/// Safe to call during uninstall without constructing a `ReopenManager`: returns immediately with
/// zero PowerShell spawn when `reopen.lock` is missing, symlinked, or unparseable.
pub(crate) fn cancel_pending_reopen_in_dir(dir: &Path) {
    cancel_pending_reopen_in_dir_with_platform(dir, default_platform().as_ref());
}

pub(super) fn cancel_pending_reopen_in_dir_with_platform(
    dir: &Path,
    platform: &dyn ReopenPlatform,
) {
    let lock_path = dir.join(REOPEN_LOCK_FILENAME);
    let Some(lock) = read_reopen_lock(&lock_path) else {
        return;
    };
    if lock.pid > 4
        && platform.process_start_token(lock.pid).as_deref() == Some(lock.start_token.as_str())
    {
        platform.kill_process(lock.pid, &lock.start_token);
    }
    let _ = std::fs::remove_file(&lock_path);
}

/// Polls until `is_same_process(pid)` turns false.
pub(crate) async fn wait_for_process_exit<F, Fut>(
    pid: u32,
    poll_interval: Duration,
    mut is_same_process: F,
) where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    while is_same_process(pid).await {
        tokio::time::sleep(poll_interval).await;
    }
}

/// `agy-companion launch --after-exit <pid>`: wait for Antigravity to quit, then launch it.
pub async fn run_launch_after_exit<W: Write>(
    after_exit_pid: u32,
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    app_override: Option<PathBuf>,
    out: &mut W,
) -> Result<(), CliError> {
    #[cfg(windows)]
    {
        let platform = default_platform();
        let initial_token = {
            let platform = Arc::clone(&platform);
            tokio::task::spawn_blocking(move || platform.process_start_token(after_exit_pid))
                .await
                .unwrap_or(None)
        };
        if let Some(expected_token) = initial_token {
            wait_for_process_exit(after_exit_pid, AFTER_EXIT_POLL_INTERVAL, move |pid| {
                let platform = Arc::clone(&platform);
                let expected = expected_token.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        platform.process_start_token(pid).as_deref() == Some(expected.as_str())
                    })
                    .await
                    .unwrap_or(false)
                }
            })
            .await;
        }
    }
    #[cfg(not(windows))]
    {
        let initial_identity = tokio::task::spawn_blocking(move || {
            crate::process::snapshot_watched_process(after_exit_pid)
        })
        .await
        .unwrap_or(None);
        if let Some(identity) = initial_identity {
            wait_for_process_exit(after_exit_pid, AFTER_EXIT_POLL_INTERVAL, move |_| {
                let expected = identity.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        crate::process::is_watched_process_alive(&expected)
                    })
                    .await
                    .unwrap_or(false)
                }
            })
            .await;
        }
    }
    tokio::time::sleep(AFTER_EXIT_SETTLE).await;
    // Past the wait, Cancel is moot: release the pending state before launching.
    if let Ok(config_path) = crate::resolve_cli_config_path(config_override.as_deref())
        && let Ok(config) = crate::load_config_checked(&config_path)
        && let Ok(runtime_dir) = crate::daemon::resolve_runtime_data_dir(&config)
    {
        release_reopen_lock_if_owned(&runtime_dir.join(REOPEN_LOCK_FILENAME), std::process::id());
    }
    crate::launch::run_launch(port_override, config_override, app_override, false, out).await
}

#[cfg(test)]
mod tests;
