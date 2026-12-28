use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use companion_core::fs_safe::{self, FsError, OpenRegularMode, SymlinkPolicy};
pub use companion_core::token::RedactedControlToken;
use companion_core::{Config, CoreError, HealthResponse};
use companion_providers::LoopbackProxyClient;
use companion_providers::probe_client::{
    ProbeError, WatchClientKind, WatchPidRequest, WatchedProcessIdentity,
};
use serde::{Deserialize, Serialize};

use crate::CliError;

#[cfg(test)]
mod tests;

pub const PROXY_PID_FILENAME: &str = "proxy.pid";
pub const PROXY_LOG_FILENAME: &str = "proxy.log";
pub const PROXY_LOG_ROTATED_FILENAME: &str = "proxy.log.1";
pub const PROXY_STARTUP_LOCK_PREFIX: &str = "proxy.";
pub const PROXY_STARTUP_LOCK_SUFFIX: &str = ".lock";
pub const MAX_PROXY_LOG_BYTES: u64 = 5 * 1024 * 1024;
pub const DEFAULT_IDLE_SHUTDOWN_SECS: u64 = 1800;
pub const WATCH_PID_RETRY_WINDOW: Duration = Duration::from_millis(2000);
const WATCH_PID_RETRY_INITIAL_BACKOFF: Duration = Duration::from_millis(50);
const WATCH_PID_RETRY_MAX_BACKOFF: Duration = Duration::from_millis(100);
const MAX_PID_FILE_BYTES: u64 = 64 * 1024;
const PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES: usize = 3;
pub(crate) const STARTUP_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);
pub(crate) const STARTUP_LOCK_TIMEOUT: Duration = Duration::from_secs(6);

/// Generates a fresh 256-bit CSPRNG `RedactedControlToken` for `0600` `proxy.pid` (`S2`).
pub fn generate_control_token() -> Result<RedactedControlToken, CliError> {
    let token = companion_core::generate_bearer_token().map_err(|err| {
        CliError::Io(io::Error::other(format!(
            "failed to generate proxy control token: {err}"
        )))
    })?;
    Ok(RedactedControlToken::new(token))
}

pub fn port_startup_lock_path(runtime_data_dir: &Path, port: u16) -> PathBuf {
    runtime_data_dir.join(format!(
        "{PROXY_STARTUP_LOCK_PREFIX}{port}{PROXY_STARTUP_LOCK_SUFFIX}"
    ))
}

/// Derives the runtime directory for `proxy.pid` and `proxy.log`.
///
/// When `config.usage_dir` is explicitly configured (for example in isolated tests
/// setting `<tmp>/usage`), runtime files stay isolated alongside `usage_dir` rather
/// than touching the user's real `$XDG_DATA_HOME/agy-companion` directory.
pub fn resolve_runtime_data_dir(config: &Config) -> Result<PathBuf, CoreError> {
    resolve_runtime_data_dir_with_default(config, companion_core::default_data_dir)
}

fn resolve_runtime_data_dir_with_default<F>(
    config: &Config,
    default_dir: F,
) -> Result<PathBuf, CoreError>
where
    F: FnOnce() -> Result<PathBuf, CoreError>,
{
    if let Some(ref usage_dir) = config.usage_dir {
        companion_core::validate_path(usage_dir)?;
        let normalized: PathBuf = usage_dir.components().collect();
        if normalized.file_name().and_then(|n| n.to_str()) == Some("usage")
            && let Some(parent) = normalized.parent()
            && parent.file_name().is_some()
        {
            return Ok(parent.to_path_buf());
        }
        return Ok(normalized);
    }
    default_dir()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyPidInfo {
    pub pid: u32,
    pub port: u16,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub started_at_ms: u64,
    #[serde(default)]
    pub binary_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_token: Option<RedactedControlToken>,
}

impl ProxyPidInfo {
    pub fn for_current_process(port: u16) -> Self {
        Self::for_current_process_with_version(port, env!("CARGO_PKG_VERSION").to_string())
    }

    pub fn for_current_process_with_version(port: u16, version: String) -> Self {
        let started_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let binary_path = std::env::current_exe()
            .and_then(|p| fs::canonicalize(&p).or(Ok(p)))
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        Self {
            pid: std::process::id(),
            port,
            version,
            started_at_ms,
            binary_path,
            control_token: None,
        }
    }

    pub fn with_control_token(mut self, token: RedactedControlToken) -> Self {
        self.control_token = Some(token);
        self
    }
}

/// RAII guard that removes `proxy.pid` on drop only if the file still belongs to `expected_pid`,
/// serialized on `proxy.<port>.lock`.
pub struct ProxyPidGuard {
    path: PathBuf,
    expected_pid: u32,
    port: u16,
}

impl ProxyPidGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ProxyPidGuard {
    fn drop(&mut self) {
        crate::process::remove_pid_file_if_matches_locked(&self.path, self.expected_pid, self.port);
    }
}

fn ensure_secure_dir(dir: &Path) -> Result<(), CliError> {
    match fs_safe::ensure_dir_no_symlink(dir, 0o700) {
        Ok(()) => Ok(()),
        Err(FsError::SymlinkRejected { path }) => Err(CliError::InvalidDataDir {
            path,
            reason: "symbolic links are not allowed for data directories".to_string(),
        }),
        Err(FsError::NotDirectory { path }) => Err(CliError::InvalidDataDir {
            path,
            reason: "data directory path must be a directory".to_string(),
        }),
        Err(FsError::Io { source, .. }) => Err(CliError::Io(source)),
        Err(err) => Err(CliError::from(err)),
    }
}

/// Exclusive per-port OS advisory startup lock over `<runtime_data_dir>/proxy.<port>.lock` (`0600`).
///
/// Serializes port startup (`bind`, `--replace-stale` signal/handoff, `proxy.log`, `proxy.pid`)
/// across concurrent `serve` processes and is dropped before entering `serve_on_listener`.
/// The 0-byte lockfile is intentionally never unlinked, written, read, or truncated so Unix avoids
/// flock-unlink inode splits and Windows avoids mandatory `LockFileEx` `ERROR_LOCK_VIOLATION`.
#[derive(Debug)]
pub struct PortStartupLockGuard {
    file: File,
    path: PathBuf,
}

impl PortStartupLockGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn try_acquire(runtime_data_dir: &Path, port: u16) -> Result<Option<Self>, CliError> {
        match PendingPortStartupLock::open(runtime_data_dir, port)?.try_lock()? {
            PortStartupLockAttempt::Acquired(guard) => Ok(Some(guard)),
            PortStartupLockAttempt::WouldBlock(_) => Ok(None),
        }
    }
}

impl Drop for PortStartupLockGuard {
    fn drop(&mut self) {
        // Explicitly unlock the open file description before closing the fd so
        // fork/exec children cannot keep flock(2) held past Drop.
        // Never unlink, write, read, or truncate `self.path`.
        let _ = self.file.unlock();
    }
}

#[derive(Debug)]
pub struct PendingPortStartupLock {
    file: File,
    path: PathBuf,
}

#[derive(Debug)]
pub enum PortStartupLockAttempt {
    Acquired(PortStartupLockGuard),
    WouldBlock(PendingPortStartupLock),
}

impl PendingPortStartupLock {
    pub fn open(runtime_data_dir: &Path, port: u16) -> Result<Self, CliError> {
        companion_core::validate_path(runtime_data_dir)?;
        ensure_secure_dir(runtime_data_dir)?;
        let lock_path = port_startup_lock_path(runtime_data_dir, port);
        let file = open_verified_port_startup_lock_with(&lock_path, |path| {
            fs_safe::open_verified_regular_file_0600(path, OpenRegularMode::ReadWriteCreate)
        })?;
        Ok(Self {
            file,
            path: lock_path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn try_lock(self) -> Result<PortStartupLockAttempt, CliError> {
        match self.file.try_lock() {
            Ok(()) => Ok(PortStartupLockAttempt::Acquired(PortStartupLockGuard {
                file: self.file,
                path: self.path,
            })),
            Err(TryLockError::WouldBlock) => Ok(PortStartupLockAttempt::WouldBlock(self)),
            Err(TryLockError::Error(err)) => Err(CliError::Io(err)),
        }
    }
}

pub(crate) fn acquire_port_startup_lock_sync_with_timeout(
    runtime_data_dir: &Path,
    port: u16,
    lock_timeout: Duration,
    poll_interval: Duration,
) -> Option<PortStartupLockGuard> {
    let mut pending = PendingPortStartupLock::open(runtime_data_dir, port).ok()?;
    let deadline = Instant::now() + lock_timeout;
    loop {
        match pending.try_lock() {
            Ok(PortStartupLockAttempt::Acquired(guard)) => return Some(guard),
            Ok(PortStartupLockAttempt::WouldBlock(still_pending)) => {
                pending = still_pending;
            }
            Err(_) => return None,
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        std::thread::sleep(poll_interval.min(remaining));
    }
}

fn open_verified_port_startup_lock_with<F>(
    lock_path: &Path,
    mut open_fn: F,
) -> Result<File, CliError>
where
    F: FnMut(&Path) -> Result<(File, fs::Metadata), FsError>,
{
    for retry in 0..=PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES {
        match open_fn(lock_path) {
            Ok((file, _meta)) => return Ok(file),
            Err(FsError::ConcurrentModification { .. })
                if retry < PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES =>
            {
                continue;
            }
            Err(FsError::ConcurrentModification { .. }) => {
                return Err(CliError::InvalidDataDir {
                    path: lock_path.to_path_buf(),
                    reason: "proxy startup lock file changed concurrently during open".to_string(),
                });
            }
            Err(FsError::SymlinkRejected { .. }) => {
                return Err(CliError::InvalidDataDir {
                    path: lock_path.to_path_buf(),
                    reason: "symbolic links are not allowed for proxy startup lock files"
                        .to_string(),
                });
            }
            Err(FsError::NotRegularFile { .. }) => {
                return Err(CliError::InvalidDataDir {
                    path: lock_path.to_path_buf(),
                    reason: "proxy startup lock path must be a regular file".to_string(),
                });
            }
            Err(FsError::Io { source, .. }) => return Err(CliError::Io(source)),
            Err(err) => return Err(CliError::from(err)),
        }
    }
    unreachable!("loop always returns on max retry")
}

pub(crate) fn reject_non_regular_target(path: &Path, label: &str) -> Result<(), CliError> {
    match fs_safe::inspect_regular_file_if_exists(path, None) {
        Ok(_) => Ok(()),
        Err(FsError::SymlinkRejected { .. }) => Err(CliError::InvalidDataDir {
            path: path.to_path_buf(),
            reason: format!("symbolic links are not allowed for {label}"),
        }),
        Err(FsError::NotRegularFile { .. }) => Err(CliError::InvalidDataDir {
            path: path.to_path_buf(),
            reason: format!("{label} path must be a regular file"),
        }),
        Err(FsError::Io { source, .. }) => Err(CliError::Io(source)),
        Err(err) => Err(CliError::from(err)),
    }
}

fn check_regular_or_missing_io(path: &Path, label: &str) -> io::Result<Option<fs::Metadata>> {
    match fs_safe::inspect_regular_file_if_exists(path, None) {
        Ok(meta) => Ok(meta),
        Err(FsError::SymlinkRejected { .. }) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("symbolic links are not allowed for {label}"),
        )),
        Err(FsError::NotRegularFile { .. }) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("{label} path must be a regular file"),
        )),
        Err(FsError::Io { source, .. }) => Err(source),
        Err(err) => Err(io::Error::new(ErrorKind::InvalidInput, err.to_string())),
    }
}

pub fn write_proxy_pid(pid_path: &Path, info: &ProxyPidInfo) -> Result<ProxyPidGuard, CliError> {
    companion_core::validate_path(pid_path)?;
    let parent = pid_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_secure_dir(parent)?;
    reject_non_regular_target(pid_path, "proxy PID files")?;

    let mut payload =
        serde_json::to_string_pretty(info).map_err(|e| CliError::Serialization(e.to_string()))?;
    payload.push('\n');

    companion_core::write_atomic_secure(pid_path, payload.as_bytes())?;
    Ok(ProxyPidGuard {
        path: pid_path.to_path_buf(),
        expected_pid: info.pid,
        port: info.port,
    })
}

pub fn read_proxy_pid(pid_path: &Path) -> Result<Option<ProxyPidInfo>, CliError> {
    let read = match fs_safe::read_regular_file_bounded(
        pid_path,
        MAX_PID_FILE_BYTES,
        SymlinkPolicy::Reject,
    ) {
        Ok(Some(read)) => read,
        Ok(None) => return Ok(None),
        Err(FsError::SymlinkRejected { .. }) => {
            return Err(CliError::InvalidDataDir {
                path: pid_path.to_path_buf(),
                reason: "symbolic links are not allowed for proxy PID files".to_string(),
            });
        }
        Err(FsError::NotRegularFile { .. }) => {
            return Err(CliError::InvalidDataDir {
                path: pid_path.to_path_buf(),
                reason: "proxy PID file path must be a regular file".to_string(),
            });
        }
        Err(FsError::SizeLimitExceeded { max_bytes, .. }) => {
            return Err(CliError::InvalidDataDir {
                path: pid_path.to_path_buf(),
                reason: format!("proxy PID file exceeds maximum allowed size of {max_bytes} bytes"),
            });
        }
        Err(FsError::ConcurrentModification { .. }) => {
            return Err(CliError::InvalidDataDir {
                path: pid_path.to_path_buf(),
                reason: "proxy PID file changed concurrently during open".to_string(),
            });
        }
        Err(FsError::Io { source, .. }) => return Err(CliError::Io(source)),
        Err(err) => return Err(CliError::from(err)),
    };

    let info: ProxyPidInfo =
        serde_json::from_slice(&read.bytes).map_err(|e| CliError::Serialization(e.to_string()))?;
    Ok(Some(info))
}

fn open_verified_append_file(path: &Path) -> io::Result<(File, u64)> {
    match fs_safe::open_verified_regular_file_0600(path, OpenRegularMode::AppendCreate) {
        Ok((file, meta)) => Ok((file, meta.len())),
        Err(FsError::SymlinkRejected { .. }) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "symbolic links are not allowed for proxy log files",
        )),
        Err(FsError::NotRegularFile { .. }) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "proxy log file path must be a regular file",
        )),
        Err(FsError::ConcurrentModification { .. }) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "proxy log file changed concurrently during open",
        )),
        Err(FsError::Io { source, .. }) => Err(source),
        Err(err) => Err(io::Error::new(ErrorKind::InvalidInput, err.to_string())),
    }
}

struct RotatingFileInner {
    path: PathBuf,
    rotated_path: PathBuf,
    max_bytes: u64,
    current_size: u64,
    file: Option<File>,
}

#[derive(Clone)]
pub struct RotatingFileWriter {
    inner: Arc<Mutex<RotatingFileInner>>,
}

impl RotatingFileWriter {
    pub fn open(path: PathBuf, max_bytes: u64) -> Result<Self, CliError> {
        companion_core::validate_path(&path)?;
        let file_name =
            path.file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| CliError::InvalidDataDir {
                    path: path.clone(),
                    reason: "proxy log path must include a valid UTF-8 file name".to_string(),
                })?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        ensure_secure_dir(parent)?;

        let rotated_path = parent.join(format!("{file_name}.1"));
        reject_non_regular_target(&path, "proxy log files")?;
        reject_non_regular_target(&rotated_path, "rotated proxy log files")?;

        let (file, current_size) = open_verified_append_file(&path)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingFileInner {
                path,
                rotated_path,
                max_bytes: max_bytes.max(1),
                current_size,
                file: Some(file),
            })),
        })
    }

    pub fn write_bytes(&self, buf: &[u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Guard with `current_size > 0` so a single line larger than `max_bytes` does not loop rotations.
        if inner.current_size > 0
            && inner.current_size.saturating_add(buf.len() as u64) > inner.max_bytes
        {
            if let Some(mut existing) = inner.file.take() {
                let _ = existing.flush();
                drop(existing);
            }
            let _ = check_regular_or_missing_io(&inner.path, "proxy log files")?;
            let _ = check_regular_or_missing_io(&inner.rotated_path, "rotated proxy log files")?;

            match fs_safe::rename_with_retry(&inner.path, &inner.rotated_path) {
                Ok(()) => {}
                Err(FsError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {}
                Err(FsError::Io { source, .. }) => return Err(source),
                Err(err) => return Err(io::Error::new(ErrorKind::InvalidInput, err.to_string())),
            }

            let (fresh_file, fresh_size) = open_verified_append_file(&inner.path)?;
            inner.file = Some(fresh_file);
            inner.current_size = fresh_size;
        }

        if inner.file.is_none() {
            let (fresh_file, fresh_size) = open_verified_append_file(&inner.path)?;
            inner.file = Some(fresh_file);
            inner.current_size = fresh_size;
        }

        if let Some(ref mut file) = inner.file {
            file.write_all(buf)?;
            inner.current_size = inner.current_size.saturating_add(buf.len() as u64);
        }
        Ok(())
    }

    pub fn flush(&self) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(ref mut file) = inner.file {
            file.flush()?;
        }
        Ok(())
    }
}

/// Late-binding `MakeWriter` target for `agy-companion serve`.
///
/// Writes to `stderr` immediately and tees to `proxy.log` only after the proxy
/// binds its listener, so config validation errors and `--adopt-running` standbys
/// never contend on or pollute `proxy.log`.
#[derive(Clone, Default)]
pub struct ServeLogTarget {
    writer: Arc<Mutex<Option<RotatingFileWriter>>>,
}

impl ServeLogTarget {
    pub fn attach(&self, writer: RotatingFileWriter) -> ServeLogAttachGuard {
        let mut guard = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(writer);
        ServeLogAttachGuard {
            writer: Arc::clone(&self.writer),
        }
    }
}

pub struct ServeLogAttachGuard {
    writer: Arc<Mutex<Option<RotatingFileWriter>>>,
}

impl Drop for ServeLogAttachGuard {
    fn drop(&mut self) {
        let detached = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(writer) = detached {
            let _ = writer.flush();
        }
    }
}

pub struct ServeLogWriter {
    file: Option<RotatingFileWriter>,
}

impl Write for ServeLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Ignore stderr errors (e.g. EPIPE in detached daemons) so file logging still succeeds.
        let _ = io::stderr().write_all(buf);
        if let Some(ref file) = self.file {
            let _ = file.write_bytes(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        if let Some(ref file) = self.file {
            let _ = file.flush();
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ServeLogTarget {
    type Writer = ServeLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        let file = self
            .writer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        ServeLogWriter { file }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetachedDaemonOptions {
    pub port: u16,
    pub idle_shutdown_secs: u64,
    pub watch_pid: Option<u32>,
    pub replace_stale: bool,
}

/// Spawns a detached Managed On-Demand `agy-companion serve` daemon.
///
/// The child runs in its own process group (`process_group(0)` on Unix;
/// `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` on Windows) with `stdin/stdout/stderr`
/// redirected to `Stdio::null()`. `serve` itself opens and rotates `0600` `proxy.log`
/// (5 MiB cap) and writes `0600` `proxy.pid` inside `resolve_runtime_data_dir(&config)`
/// immediately upon binding its listener.
pub fn spawn_detached_proxy_daemon(
    port: u16,
    config_path: &Path,
    idle_shutdown_secs: u64,
) -> Result<std::process::Child, CliError> {
    spawn_detached_proxy_daemon_configured(
        config_path,
        DetachedDaemonOptions {
            port,
            idle_shutdown_secs,
            watch_pid: None,
            replace_stale: false,
        },
    )
}

pub fn spawn_detached_proxy_daemon_configured(
    config_path: &Path,
    opts: DetachedDaemonOptions,
) -> Result<std::process::Child, CliError> {
    let exe = std::env::current_exe()?;
    spawn_detached_proxy_daemon_with_exe_configured(&exe, config_path, opts)
}

pub(crate) fn spawn_detached_proxy_daemon_with_exe(
    exe: &Path,
    port: u16,
    config_path: &Path,
    idle_shutdown_secs: u64,
) -> Result<std::process::Child, CliError> {
    spawn_detached_proxy_daemon_with_exe_configured(
        exe,
        config_path,
        DetachedDaemonOptions {
            port,
            idle_shutdown_secs,
            watch_pid: None,
            replace_stale: false,
        },
    )
}

pub(crate) fn build_detached_proxy_daemon_command(
    exe: &Path,
    config_path: &Path,
    opts: DetachedDaemonOptions,
) -> std::process::Command {
    let resolved_exe = crate::launch::resolve_companion_daemon_binary(exe);
    let mut cmd = std::process::Command::new(&resolved_exe);
    // Detached daemons intentionally omit `--adopt-running` so bind-race losers exit
    // immediately on AddrInUse instead of parking as unsupervised standbys (`--adopt-running`
    // is reserved for SidecarManager-supervised sidecar processes).
    cmd.arg("serve")
        .arg("--idle-shutdown-secs")
        .arg(opts.idle_shutdown_secs.to_string())
        .arg("--port")
        .arg(opts.port.to_string())
        .arg("--config")
        .arg(config_path);
    if let Some(watch_pid) = opts.watch_pid {
        cmd.arg("--watch-pid").arg(watch_pid.to_string());
    }
    if opts.replace_stale {
        cmd.arg("--replace-stale");
    }
    // Ensure symlinked (`agyc -> agy-companion`) or Windows NTFS hardlinked (`agyc.exe`)
    // daemons always enter `Commands::Serve` rather than `argv[0]` `agyc` passthrough.
    cmd.env(crate::launch::AGY_COMPANION_FORCE_SUBCOMMAND_ENV, "1");
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    // Pin a live working directory so detached daemons never retain an open handle
    // on an atomically replaced plugin directory or deleted git worktree.
    let working_dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(PathBuf::from)
        .or_else(|| companion_core::fs_safe::default_home_dir().filter(|p| p.is_dir()))
        .unwrap_or_else(std::env::temp_dir);
    cmd.current_dir(working_dir);

    // Defensively scrub injected proxy routing vars, sidecar UI vars, LS collector vars,
    // and debug test-version overrides so detached daemons never bind the Aux Panel UI port,
    // contend for LS collector locks, or inherit stale test versions.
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
    #[cfg(debug_assertions)]
    {
        cmd.env_remove(crate::serve::TEST_HEALTH_VERSION_ENV)
            .env_remove(crate::plugin_upgrade::TEST_PLUGIN_POLL_MS_ENV)
            .env_remove(crate::update_manager::TEST_NPM_REGISTRY_URL_ENV)
            .env_remove(crate::update_manager::TEST_PYPI_REGISTRY_URL_ENV)
            .env_remove(crate::update_manager::TEST_GITHUB_API_URL_ENV)
            .env_remove(crate::update_manager::TEST_GITHUB_WEB_URL_ENV);
    }
    if std::env::var("GEMINI_API_KEY")
        .ok()
        .is_some_and(|v| companion_core::is_placeholder_api_key(&v))
    {
        cmd.env_remove("GEMINI_API_KEY");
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

pub(crate) fn spawn_detached_proxy_daemon_with_exe_configured(
    exe: &Path,
    config_path: &Path,
    opts: DetachedDaemonOptions,
) -> Result<std::process::Child, CliError> {
    let mut cmd = build_detached_proxy_daemon_command(exe, config_path, opts);
    Ok(cmd.spawn()?)
}

#[derive(Debug, Clone, Copy)]
pub struct WaitHealthyOptions<'a> {
    pub port: u16,
    pub total_timeout: Duration,
    pub poll_interval: Duration,
    pub probe_timeout: Duration,
    pub expected_version: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitHealthyOutcome {
    Ready(HealthResponse),
    ExitedEarly {
        status: std::process::ExitStatus,
        last_observed_version: Option<String>,
    },
    TimedOut {
        last_observed_version: Option<String>,
    },
}

/// Polls loopback `/health` via a shared `LoopbackProxyClient` until the spawned daemon
/// reports healthy (matching `expected_version` when provided), exits early, or times out.
///
/// Checks `child.try_wait()` on every iteration so crashed daemons fail fast instead of
/// hanging until `total_timeout`, and performs one final probe on early exit in case a
/// concurrent daemon won the bind race.
pub async fn wait_for_daemon_healthy(
    probe: &LoopbackProxyClient,
    child: &mut std::process::Child,
    opts: WaitHealthyOptions<'_>,
) -> WaitHealthyOutcome {
    let deadline = Instant::now() + opts.total_timeout;
    let mut last_observed_version: Option<String> = None;
    let matches_expected = |health: &HealthResponse| {
        opts.expected_version
            .is_none_or(|exp| health.version == exp)
    };

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return WaitHealthyOutcome::TimedOut {
                last_observed_version,
            };
        }

        let probe_budget = opts.probe_timeout.min(remaining);
        if let Some(health) = probe
            .probe_healthy_companion(opts.port, Some(probe_budget))
            .await
        {
            if matches_expected(&health) {
                return WaitHealthyOutcome::Ready(health);
            }
            last_observed_version = Some(health.version);
        }

        if let Ok(Some(status)) = child.try_wait() {
            // One final check in case a concurrent companion daemon won the bind race.
            let final_budget = opts
                .probe_timeout
                .min(deadline.saturating_duration_since(Instant::now()));
            if !final_budget.is_zero()
                && let Some(health) = probe
                    .probe_healthy_companion(opts.port, Some(final_budget))
                    .await
            {
                if matches_expected(&health) {
                    return WaitHealthyOutcome::Ready(health);
                }
                last_observed_version = Some(health.version);
            }
            return WaitHealthyOutcome::ExitedEarly {
                status,
                last_observed_version,
            };
        }

        let sleep_remaining = deadline.saturating_duration_since(Instant::now());
        if sleep_remaining.is_zero() {
            return WaitHealthyOutcome::TimedOut {
                last_observed_version,
            };
        }
        tokio::time::sleep(opts.poll_interval.min(sleep_remaining)).await;
    }
}

pub async fn register_watch_pid_with_retry(
    probe: &LoopbackProxyClient,
    runtime_pid_path: &Path,
    port: u16,
    pid: u32,
    kind: WatchClientKind,
) -> bool {
    register_watch_pid_with_retry_window(
        probe,
        runtime_pid_path,
        port,
        pid,
        kind,
        WATCH_PID_RETRY_WINDOW,
    )
    .await
}

pub async fn register_watch_pid_identity_with_retry(
    probe: &LoopbackProxyClient,
    runtime_pid_path: &Path,
    port: u16,
    identity: &WatchedProcessIdentity,
    kind: WatchClientKind,
) -> bool {
    register_watch_pid_identity_with_retry_window(
        probe,
        runtime_pid_path,
        port,
        identity,
        kind,
        WATCH_PID_RETRY_WINDOW,
    )
    .await
}

pub(crate) async fn register_watch_pid_with_retry_window(
    probe: &LoopbackProxyClient,
    runtime_pid_path: &Path,
    port: u16,
    pid: u32,
    kind: WatchClientKind,
    window: Duration,
) -> bool {
    let Ok(Some(snapshot)) =
        tokio::task::spawn_blocking(move || crate::process::snapshot_watched_process(pid)).await
    else {
        return false;
    };
    let identity = WatchedProcessIdentity {
        pid: snapshot.pid,
        start_token: snapshot.start_token,
    };
    register_watch_pid_identity_loop(probe, runtime_pid_path, port, &identity, kind, window).await
}

pub(crate) async fn register_watch_pid_identity_with_retry_window(
    probe: &LoopbackProxyClient,
    runtime_pid_path: &Path,
    port: u16,
    identity: &WatchedProcessIdentity,
    kind: WatchClientKind,
    window: Duration,
) -> bool {
    let check_id = crate::process::WatchedProcessIdentity {
        pid: identity.pid,
        start_token: identity.start_token.clone(),
    };
    let Ok(true) =
        tokio::task::spawn_blocking(move || crate::process::is_watched_process_alive(&check_id))
            .await
    else {
        return false;
    };
    register_watch_pid_identity_loop(probe, runtime_pid_path, port, identity, kind, window).await
}

async fn register_watch_pid_identity_loop(
    probe: &LoopbackProxyClient,
    runtime_pid_path: &Path,
    port: u16,
    identity: &WatchedProcessIdentity,
    kind: WatchClientKind,
    window: Duration,
) -> bool {
    let pid = identity.pid;
    let deadline = Instant::now() + window;
    let mut backoff = WATCH_PID_RETRY_INITIAL_BACKOFF;

    loop {
        match read_proxy_pid(runtime_pid_path) {
            Ok(Some(info)) if info.port == port => {
                if let Some(ref tok) = info.control_token {
                    let req = WatchPidRequest {
                        pid,
                        kind: Some(kind),
                        start_token: identity.start_token.clone(),
                    };
                    match probe.watch_pid(port, tok.expose(), &req, None).await {
                        Ok(_) => return true,
                        Err(ProbeError::UnexpectedStatus { status, .. })
                            if matches!(status, 400 | 409 | 410 | 415 | 429) =>
                        {
                            tracing::debug!(
                                port,
                                pid,
                                status,
                                "watch-pid registration rejected permanently; failing without retry"
                            );
                            return false;
                        }
                        Err(err) => {
                            tracing::debug!(
                                port,
                                pid,
                                error = %err,
                                "watch-pid registration transient error; retrying within window"
                            );
                        }
                    }
                }
            }
            Ok(Some(_)) | Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    path = %runtime_pid_path.display(),
                    error = %err,
                    "failed closed reading proxy.pid for watch-pid registration"
                );
                return false;
            }
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::debug!(
                port,
                pid,
                "watch-pid registration retry window exhausted; failing open"
            );
            return false;
        }

        tokio::time::sleep(backoff.min(remaining)).await;
        backoff = WATCH_PID_RETRY_MAX_BACKOFF;
    }
}
