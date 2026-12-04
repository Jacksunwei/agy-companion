use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use companion_core::fs_safe::{self, FsError, OpenRegularMode, SymlinkPolicy};
use companion_core::{Config, CoreError, HealthResponse};
use companion_providers::LoopbackProxyClient;
use serde::{Deserialize, Serialize};

use crate::CliError;

pub const PROXY_PID_FILENAME: &str = "proxy.pid";
pub const PROXY_LOG_FILENAME: &str = "proxy.log";
pub const PROXY_LOG_ROTATED_FILENAME: &str = "proxy.log.1";
pub const PROXY_STARTUP_LOCK_PREFIX: &str = "proxy.";
pub const PROXY_STARTUP_LOCK_SUFFIX: &str = ".lock";
pub const MAX_PROXY_LOG_BYTES: u64 = 5 * 1024 * 1024;
pub const DEFAULT_IDLE_SHUTDOWN_SECS: u64 = 1800;
const MAX_PID_FILE_BYTES: u64 = 64 * 1024;
const PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES: usize = 3;
pub(crate) const STARTUP_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(10);
pub(crate) const STARTUP_LOCK_TIMEOUT: Duration = Duration::from_secs(6);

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
        }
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
    let mut cmd = std::process::Command::new(exe);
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

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    use tempfile::TempDir;

    #[test]
    fn resolve_runtime_data_dir_isolates_explicit_usage_dir_and_falls_back_to_default() {
        let temp = TempDir::new().expect("tempdir");

        // <tmp>/usage -> <tmp>
        let mut cfg = Config {
            usage_dir: Some(temp.path().join("usage")),
            ..Default::default()
        };
        assert_eq!(
            resolve_runtime_data_dir(&cfg).expect("usage parent"),
            temp.path()
        );

        // <tmp>/explicit_usage -> <tmp>/explicit_usage
        let explicit = temp.path().join("explicit_usage");
        cfg.usage_dir = Some(explicit.clone());
        assert_eq!(
            resolve_runtime_data_dir(&cfg).expect("explicit usage"),
            explicit
        );

        // Single-component relative "usage" has empty parent -> stays "usage"
        cfg.usage_dir = Some(PathBuf::from("usage"));
        assert_eq!(
            resolve_runtime_data_dir(&cfg).expect("relative usage"),
            PathBuf::from("usage")
        );

        // Root-level "/usage" has parent "/" (file_name() == None) -> stays "/usage"
        #[cfg(unix)]
        {
            cfg.usage_dir = Some(PathBuf::from("/usage"));
            assert_eq!(
                resolve_runtime_data_dir(&cfg).expect("root usage"),
                PathBuf::from("/usage")
            );
        }

        // Traversal rejected fail-closed
        cfg.usage_dir = Some(PathBuf::from("../escape/usage"));
        assert!(matches!(
            resolve_runtime_data_dir(&cfg),
            Err(CoreError::Fs(companion_core::FsError::ParentDirTraversal))
        ));

        // None -> delegates to default_dir provider without touching ambient XDG/HOME
        cfg.usage_dir = None;
        let fake_default = temp.path().join("fake-default-data");
        assert_eq!(
            resolve_runtime_data_dir_with_default(&cfg, || Ok(fake_default.clone()))
                .expect("default data dir"),
            fake_default
        );
        assert!(matches!(
            resolve_runtime_data_dir_with_default(&cfg, || Err(CoreError::HomeDirUnavailable)),
            Err(CoreError::HomeDirUnavailable)
        ));
    }

    #[test]
    fn proxy_pid_writes_atomic_0600_json_and_guard_deletes_only_matching_pid() {
        let temp = TempDir::new().expect("tempdir");
        let runtime_dir = temp.path().join("runtime");
        let pid_path = runtime_dir.join(PROXY_PID_FILENAME);

        let info = ProxyPidInfo::for_current_process(4141);
        assert_eq!(info.pid, std::process::id());
        assert_eq!(info.port, 4141);
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert!(info.started_at_ms > 0);
        assert!(!info.binary_path.is_empty());

        let guard = write_proxy_pid(&pid_path, &info).expect("write proxy.pid");
        assert!(pid_path.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&runtime_dir)
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(&pid_path)
                .expect("file meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        let loaded = read_proxy_pid(&pid_path)
            .expect("read pid")
            .expect("pid present");
        assert_eq!(loaded, info);

        // Dropping guard with matching PID removes the file.
        drop(guard);
        assert!(!pid_path.exists());

        // Guard MUST NOT delete proxy.pid if another daemon overwrote it with a different PID.
        let guard_old = write_proxy_pid(&pid_path, &info).expect("write old pid");
        let replacement = ProxyPidInfo {
            pid: info.pid.saturating_add(1),
            port: 4141,
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at_ms: info.started_at_ms + 10,
            binary_path: info.binary_path.clone(),
        };
        let guard_new = write_proxy_pid(&pid_path, &replacement).expect("write new pid");
        drop(guard_old);
        assert!(
            pid_path.is_file(),
            "old guard must not unlink proxy.pid owned by replacement PID"
        );
        assert_eq!(
            read_proxy_pid(&pid_path).expect("read").expect("some").pid,
            replacement.pid
        );
        drop(guard_new);
        assert!(!pid_path.exists());
    }

    #[test]
    fn proxy_pid_guard_drop_preserves_version_skew_replacement_when_dropped_out_of_order() {
        let temp = TempDir::new().expect("tempdir");
        let pid_path = temp.path().join("proxy.pid");

        let stale = ProxyPidInfo {
            pid: 40_001,
            port: 31_415,
            version: "0.0.1-stale".to_string(),
            started_at_ms: 1_000,
            binary_path: "/old/agy-companion".to_string(),
        };
        let replacement = ProxyPidInfo {
            pid: 40_002,
            port: 31_415,
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at_ms: 2_000,
            binary_path: "/new/agy-companion".to_string(),
        };

        let stale_guard = write_proxy_pid(&pid_path, &stale).expect("write stale pid");
        let replacement_guard =
            write_proxy_pid(&pid_path, &replacement).expect("overwrite with replacement pid");

        // Old daemon finishes draining SSE and drops its guard AFTER new daemon wrote proxy.pid.
        drop(stale_guard);
        let after_stale_drop = read_proxy_pid(&pid_path)
            .expect("read proxy.pid")
            .expect("replacement proxy.pid must remain intact");
        assert_eq!(after_stale_drop, replacement);

        // New daemon's guard still cleans up its own proxy.pid on exit.
        drop(replacement_guard);
        assert!(!pid_path.exists());
    }

    #[test]
    fn proxy_pid_guard_drop_waits_for_port_startup_lock_and_preserves_replacement() {
        let temp = TempDir::new().expect("tempdir");
        let pid_path = temp.path().join(PROXY_PID_FILENAME);
        let port = 31_415;

        let lock_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
            .expect("acquire startup lock")
            .expect("lock must be available");

        let stale = ProxyPidInfo {
            pid: 40_001,
            port,
            version: "0.0.1-stale".to_string(),
            started_at_ms: 1_000,
            binary_path: "/old/agy-companion".to_string(),
        };
        let replacement = ProxyPidInfo {
            pid: 40_002,
            port,
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at_ms: 2_000,
            binary_path: "/new/agy-companion".to_string(),
        };

        let stale_guard = write_proxy_pid(&pid_path, &stale).expect("write stale pid");

        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let dropper = std::thread::spawn(move || {
            ready_tx.send(()).expect("signal ready");
            drop(stale_guard);
        });
        ready_rx.recv().expect("wait dropper start");
        std::thread::sleep(Duration::from_millis(40));

        assert_eq!(
            read_proxy_pid(&pid_path).expect("read while lock held"),
            Some(stale),
            "ProxyPidGuard::drop must block on proxy.<port>.lock instead of unlinking unlocked"
        );

        let replacement_guard =
            write_proxy_pid(&pid_path, &replacement).expect("write replacement pid");
        drop(lock_guard);
        dropper.join().expect("join dropper thread");

        assert_eq!(
            read_proxy_pid(&pid_path).expect("read after dropper completes"),
            Some(replacement),
            "replacement proxy.pid written under startup lock must be preserved"
        );
        drop(replacement_guard);
        assert!(!pid_path.exists());
    }

    #[test]
    fn detached_daemon_command_builds_flags_and_scrubs_sidecar_and_ls_env() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let cfg_path = tmp.path().join("cfg.json");
        let cmd = build_detached_proxy_daemon_command(
            Path::new("/usr/local/bin/agy-companion"),
            &cfg_path,
            DetachedDaemonOptions {
                port: 31_415,
                idle_shutdown_secs: 1800,
                watch_pid: Some(4242),
                replace_stale: true,
            },
        );
        assert_eq!(
            cmd.get_current_dir(),
            Some(tmp.path()),
            "detached daemon must pin a live current_dir instead of inheriting sidecar plugin cwd"
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let cfg_str = cfg_path.to_string_lossy().into_owned();
        assert_eq!(
            args,
            vec![
                "serve",
                "--idle-shutdown-secs",
                "1800",
                "--port",
                "31415",
                "--config",
                &cfg_str,
                "--watch-pid",
                "4242",
                "--replace-stale",
            ]
        );

        let removed_envs: Vec<String> = cmd
            .get_envs()
            .filter(|&(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        for key in [
            crate::sidecar_ui::SIDECAR_WEB_PORT_ENV,
            crate::sidecar_ui::SIDECAR_UI_TOKEN_ENV,
            companion_providers::ANTIGRAVITY_LS_ADDRESS_ENV_VAR,
            companion_providers::ANTIGRAVITY_CSRF_TOKEN_ENV_VAR,
            crate::plugin_upgrade::PLUGIN_DIR_ENV,
            "CLOUD_CODE_URL",
            "GOOGLE_GEMINI_BASE_URL",
            "AGY_COMPANION_HOOK_ACTIVE",
            companion_core::integration::PARENT_HYBRID_ACTIVE_ENV,
        ] {
            assert!(
                removed_envs.iter().any(|k| k == key),
                "expected detached daemon command to scrub {key}, got {removed_envs:?}"
            );
        }
        #[cfg(debug_assertions)]
        for key in [
            crate::serve::TEST_HEALTH_VERSION_ENV,
            crate::plugin_upgrade::TEST_PLUGIN_POLL_MS_ENV,
            crate::update_manager::TEST_NPM_REGISTRY_URL_ENV,
            crate::update_manager::TEST_PYPI_REGISTRY_URL_ENV,
            crate::update_manager::TEST_GITHUB_API_URL_ENV,
            crate::update_manager::TEST_GITHUB_WEB_URL_ENV,
        ] {
            assert!(
                removed_envs.iter().any(|k| k == key),
                "expected detached daemon command to scrub {key}, got {removed_envs:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn proxy_pid_rejects_symlink_and_fifo_fail_closed() {
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let temp = TempDir::new().expect("tempdir");
        let real_target = temp.path().join("victim.txt");
        fs::write(&real_target, "do-not-overwrite").expect("write victim");

        let link_pid = temp.path().join("symlink.pid");
        symlink(&real_target, &link_pid).expect("symlink pid");

        let info = ProxyPidInfo::for_current_process(4141);
        assert!(write_proxy_pid(&link_pid, &info).is_err());
        assert!(read_proxy_pid(&link_pid).is_err());
        assert_eq!(
            fs::read_to_string(&real_target).expect("read victim"),
            "do-not-overwrite"
        );

        let fifo_pid = temp.path().join("fifo.pid");
        let status = Command::new("mkfifo")
            .arg(&fifo_pid)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        assert!(write_proxy_pid(&fifo_pid, &info).is_err());
        assert!(read_proxy_pid(&fifo_pid).is_err());
    }

    #[test]
    fn rotating_file_writer_rotates_at_threshold_enforces_0600_and_rejects_symlink_or_fifo() {
        let temp = TempDir::new().expect("tempdir");
        let log_dir = temp.path().join("logs");
        let log_path = log_dir.join(PROXY_LOG_FILENAME);
        let rotated_path = log_dir.join(PROXY_LOG_ROTATED_FILENAME);

        let writer = RotatingFileWriter::open(log_path.clone(), 100).expect("open rotating log");
        writer.write_bytes(&[b'a'; 60]).expect("write 1");
        writer
            .write_bytes(&[b'b'; 60])
            .expect("write 2 triggers rotation");
        writer.flush().expect("flush");

        assert!(log_path.is_file());
        assert!(rotated_path.is_file());
        assert_eq!(fs::read(&rotated_path).expect("read .1"), vec![b'a'; 60]);
        assert_eq!(fs::read(&log_path).expect("read log"), vec![b'b'; 60]);

        // Single oversized line (> max_bytes) rotates previous contents once and writes cleanly.
        writer
            .write_bytes(&[b'c'; 250])
            .expect("write oversized single line");
        writer.flush().expect("flush oversized");
        assert_eq!(fs::read(&rotated_path).expect("read .1"), vec![b'b'; 60]);
        assert_eq!(fs::read(&log_path).expect("read log"), vec![b'c'; 250]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            use std::process::Command;

            assert_eq!(
                fs::metadata(&log_dir).expect("dir").permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(&log_path).expect("log").permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&rotated_path)
                    .expect("rot")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );

            // Symlink at proxy.log rejected
            let sym_log = temp.path().join("sym.log");
            let victim = temp.path().join("victim.log");
            fs::write(&victim, "keep").expect("write victim");
            symlink(&victim, &sym_log).expect("symlink log");
            assert!(RotatingFileWriter::open(sym_log, 100).is_err());
            assert_eq!(fs::read_to_string(&victim).expect("read victim"), "keep");

            // Symlink at proxy.log.1 rejected
            let rot_dir = temp.path().join("rot_sym");
            fs::create_dir(&rot_dir).expect("mkdir");
            symlink(&victim, rot_dir.join(PROXY_LOG_ROTATED_FILENAME)).expect("symlink .1");
            assert!(RotatingFileWriter::open(rot_dir.join(PROXY_LOG_FILENAME), 100).is_err());

            // FIFO at proxy.log rejected without hanging
            let fifo_log = temp.path().join("fifo.log");
            let status = Command::new("mkfifo")
                .arg(&fifo_log)
                .status()
                .expect("mkfifo");
            assert!(status.success());
            assert!(RotatingFileWriter::open(fifo_log, 100).is_err());
        }
    }

    #[test]
    fn read_proxy_pid_accepts_minimal_json_with_defaults() {
        let temp = TempDir::new().expect("tempdir");
        let pid_path = temp.path().join(PROXY_PID_FILENAME);
        fs::write(
            &pid_path,
            r#"{"pid": 12345, "port": 4141, "version": "0.1.0"}"#,
        )
        .expect("write minimal pid");

        let info = read_proxy_pid(&pid_path)
            .expect("read pid")
            .expect("pid info present");
        assert_eq!(info.pid, 12345);
        assert_eq!(info.port, 4141);
        assert_eq!(info.version, "0.1.0");
        assert_eq!(info.started_at_ms, 0);
        assert!(info.binary_path.is_empty());
    }

    struct KillOnDrop(std::process::Child);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn_fast_exiting_child() -> std::process::Child {
        std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .arg("--exact")
            .arg("__nonexistent_daemon_test_case__")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn fast-exiting child")
    }

    fn spawn_long_lived_child() -> KillOnDrop {
        #[cfg(unix)]
        let child = std::process::Command::new("sleep")
            .arg("10")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleep child");
        #[cfg(windows)]
        let child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 11 127.0.0.1 >nul"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn ping child");
        KillOnDrop(child)
    }

    #[tokio::test]
    async fn wait_for_daemon_healthy_returns_exited_early_immediately_on_child_crash() {
        let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let closed_port = closed.local_addr().expect("addr").port();
        drop(closed);

        let mut child = spawn_fast_exiting_child();
        let started = Instant::now();
        let outcome = wait_for_daemon_healthy(
            &probe,
            &mut child,
            WaitHealthyOptions {
                port: closed_port,
                total_timeout: Duration::from_secs(5),
                poll_interval: Duration::from_millis(50),
                probe_timeout: Duration::from_millis(250),
                expected_version: None,
            },
        )
        .await;

        assert!(
            matches!(
                outcome,
                WaitHealthyOutcome::ExitedEarly {
                    last_observed_version: None,
                    ..
                }
            ),
            "expected ExitedEarly, got {outcome:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "early child exit must return promptly instead of waiting 5s: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wait_for_daemon_healthy_succeeds_via_final_probe_when_child_exits_after_winner_binds()
    {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::routing::get;

        let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let router = axum::Router::new().route(
            "/health",
            get(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    let count = hits.fetch_add(1, Ordering::SeqCst);
                    if count == 0 {
                        // Poll #1 fails so wait_for_daemon_healthy enters the child.try_wait()
                        // early-exit branch and MUST issue the post-exit final bind-race probe.
                        (StatusCode::SERVICE_UNAVAILABLE, "starting").into_response()
                    } else {
                        (StatusCode::OK, axum::Json(HealthResponse::ok("0.1.0"))).into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        let mut child = std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .arg("--exact")
            .arg("__nonexistent_daemon_test_case__")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn fast-exiting child");
        // Drain piped stdout to EOF so the child has definitely exited before poll #1 runs,
        // without calling wait()/try_wait() prematurely.
        if let Some(mut stdout) = child.stdout.take() {
            let mut sink = Vec::new();
            let _ = stdout.read_to_end(&mut sink);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        let started = Instant::now();
        let outcome = wait_for_daemon_healthy(
            &probe,
            &mut child,
            WaitHealthyOptions {
                port,
                total_timeout: Duration::from_secs(2),
                // Deliberately longer than total_timeout so a second probe can ONLY happen via
                // the post-exit final bind-race probe inside the child.try_wait() branch.
                poll_interval: Duration::from_secs(5),
                probe_timeout: Duration::from_millis(1000),
                expected_version: None,
            },
        )
        .await;
        handle.abort();

        assert_eq!(
            outcome,
            WaitHealthyOutcome::Ready(HealthResponse::ok("0.1.0"))
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "expected poll #1 (503) followed by post-exit final bind-race probe #2 (200)"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "post-exit final probe must complete immediately without sleeping poll_interval: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wait_for_daemon_healthy_requires_exact_version_match_and_tracks_stale_version() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use axum::routing::get;

        let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");

        // 1. Stale version stays bound while child runs -> TimedOut with last_observed_version
        let stale_router = axum::Router::new().route(
            "/health",
            get(|| async { axum::Json(HealthResponse::ok("0.0.9")) }),
        );
        let stale_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stale");
        let stale_port = stale_listener.local_addr().expect("addr").port();
        let stale_handle = tokio::spawn(async move {
            let _ = axum::serve(stale_listener, stale_router).await;
        });
        tokio::task::yield_now().await;

        let mut running_child = spawn_long_lived_child();
        let stale_outcome = wait_for_daemon_healthy(
            &probe,
            &mut running_child.0,
            WaitHealthyOptions {
                port: stale_port,
                total_timeout: Duration::from_millis(300),
                poll_interval: Duration::from_millis(25),
                probe_timeout: Duration::from_millis(1000),
                expected_version: Some("0.1.0"),
            },
        )
        .await;
        assert_eq!(
            stale_outcome,
            WaitHealthyOutcome::TimedOut {
                last_observed_version: Some("0.0.9".to_string()),
            }
        );
        stale_handle.abort();

        // 2. Transitions from stale "0.0.9" on poll 1 to expected "0.1.0" on poll 2 -> Ready!
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let upgrade_router = axum::Router::new().route(
            "/health",
            get(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    let count = hits.fetch_add(1, Ordering::SeqCst);
                    let ver = if count == 0 { "0.0.9" } else { "0.1.0" };
                    axum::Json(HealthResponse::ok(ver))
                }
            }),
        );
        let upgrade_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upgrade");
        let upgrade_port = upgrade_listener.local_addr().expect("addr").port();
        let upgrade_handle = tokio::spawn(async move {
            let _ = axum::serve(upgrade_listener, upgrade_router).await;
        });
        tokio::task::yield_now().await;

        let upgrade_outcome = wait_for_daemon_healthy(
            &probe,
            &mut running_child.0,
            WaitHealthyOptions {
                port: upgrade_port,
                total_timeout: Duration::from_secs(2),
                poll_interval: Duration::from_millis(20),
                probe_timeout: Duration::from_millis(1000),
                expected_version: Some("0.1.0"),
            },
        )
        .await;
        assert_eq!(
            upgrade_outcome,
            WaitHealthyOutcome::Ready(HealthResponse::ok("0.1.0"))
        );
        assert!(
            hits.load(Ordering::SeqCst) >= 2,
            "must poll past initial stale response until version matches"
        );
        upgrade_handle.abort();
    }

    #[tokio::test]
    async fn wait_for_daemon_healthy_times_out_cleanly_while_child_running() {
        let probe = LoopbackProxyClient::with_default_timeouts().expect("probe client");
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let closed_port = closed.local_addr().expect("addr").port();
        drop(closed);

        let mut running_child = spawn_long_lived_child();
        let outcome = wait_for_daemon_healthy(
            &probe,
            &mut running_child.0,
            WaitHealthyOptions {
                port: closed_port,
                total_timeout: Duration::from_millis(150),
                poll_interval: Duration::from_millis(25),
                probe_timeout: Duration::from_millis(100),
                expected_version: None,
            },
        )
        .await;
        assert_eq!(
            outcome,
            WaitHealthyOutcome::TimedOut {
                last_observed_version: None,
            }
        );
    }

    #[test]
    fn port_startup_lock_enforces_mutual_exclusion_persists_zero_bytes_and_never_unlinks_on_drop() {
        let temp = TempDir::new().expect("tempdir");
        let runtime_dir = temp.path().join("runtime");
        let expected_path = port_startup_lock_path(&runtime_dir, 4141);
        assert_eq!(expected_path, runtime_dir.join("proxy.4141.lock"));

        let guard1 = PortStartupLockGuard::try_acquire(&runtime_dir, 4141)
            .expect("first try_acquire")
            .expect("lock must be acquired when free");
        assert_eq!(guard1.path(), expected_path);
        assert!(expected_path.is_file());
        assert_eq!(fs::metadata(&expected_path).expect("meta").len(), 0);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&runtime_dir)
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(&expected_path)
                .expect("lock meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }

        // Contention while guard1 is held returns None / WouldBlock.
        assert!(
            PortStartupLockGuard::try_acquire(&runtime_dir, 4141)
                .expect("contended try_acquire")
                .is_none()
        );
        let pending = PendingPortStartupLock::open(&runtime_dir, 4141).expect("open pending");
        assert_eq!(pending.path(), expected_path);
        let pending = match pending.try_lock().expect("pending try_lock") {
            PortStartupLockAttempt::WouldBlock(p) => p,
            PortStartupLockAttempt::Acquired(_) => {
                panic!("lock must not be acquired while guard1 is held")
            }
        };

        // Dropping guard1 unlocks without unlinking or mutating the 0-byte lockfile.
        drop(guard1);
        assert!(
            expected_path.is_file(),
            "proxy.<port>.lock must never be unlinked on drop"
        );
        assert_eq!(
            fs::metadata(&expected_path).expect("meta after drop").len(),
            0
        );

        // Existing pending handle can now acquire the lock cleanly.
        let guard2 = match pending.try_lock().expect("retry pending try_lock") {
            PortStartupLockAttempt::Acquired(g) => g,
            PortStartupLockAttempt::WouldBlock(_) => {
                panic!("pending lock must acquire after guard1 drops")
            }
        };
        drop(guard2);
        assert!(expected_path.is_file());
    }

    #[test]
    fn port_startup_lock_is_independent_per_port() {
        let temp = TempDir::new().expect("tempdir");
        let runtime_dir = temp.path().join("runtime");

        let guard_a = PortStartupLockGuard::try_acquire(&runtime_dir, 4141)
            .expect("acquire 4141")
            .expect("4141 acquired");
        let guard_b = PortStartupLockGuard::try_acquire(&runtime_dir, 4142)
            .expect("acquire 4142")
            .expect("4142 must be independent of 4141");

        assert_ne!(guard_a.path(), guard_b.path());
        drop(guard_b);
        drop(guard_a);
    }

    #[test]
    fn port_startup_lock_rejects_symlinks_fifo_dir_and_traversal_fail_closed() {
        let temp = TempDir::new().expect("tempdir");

        // Path traversal / NUL rejected fail-closed.
        assert!(matches!(
            PendingPortStartupLock::open(Path::new("../escape"), 4141),
            Err(CliError::Core(CoreError::Fs(
                companion_core::FsError::ParentDirTraversal
            )))
        ));
        assert!(matches!(
            PendingPortStartupLock::open(Path::new("bad\0dir"), 4141),
            Err(CliError::Core(CoreError::Fs(
                companion_core::FsError::ContainsNul
            )))
        ));

        // Directory at proxy.<port>.lock rejected fail-closed.
        let dir_conflict_root = temp.path().join("dir_conflict");
        fs::create_dir_all(port_startup_lock_path(&dir_conflict_root, 4141)).expect("mkdir lock");
        assert!(matches!(
            PendingPortStartupLock::open(&dir_conflict_root, 4141),
            Err(CliError::InvalidDataDir { .. })
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            use std::process::Command;

            // Symlinked runtime_data_dir rejected fail-closed.
            let real_dir = temp.path().join("real_dir");
            fs::create_dir(&real_dir).expect("mkdir real");
            let sym_dir = temp.path().join("sym_dir");
            symlink(&real_dir, &sym_dir).expect("symlink dir");
            assert!(matches!(
                PendingPortStartupLock::open(&sym_dir, 4141),
                Err(CliError::InvalidDataDir { .. })
            ));

            // Symlinked lockfile pointing to victim file rejected without touching victim.
            let lock_dir = temp.path().join("lock_sym");
            fs::create_dir(&lock_dir).expect("mkdir lock_sym");
            let victim = temp.path().join("victim.txt");
            fs::write(&victim, "keep-intact").expect("write victim");
            fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).expect("chmod victim");
            symlink(&victim, port_startup_lock_path(&lock_dir, 4141)).expect("symlink lock");
            assert!(matches!(
                PendingPortStartupLock::open(&lock_dir, 4141),
                Err(CliError::InvalidDataDir { .. })
            ));
            assert_eq!(fs::read_to_string(&victim).expect("victim"), "keep-intact");
            assert_eq!(
                fs::metadata(&victim)
                    .expect("victim meta")
                    .permissions()
                    .mode()
                    & 0o777,
                0o644
            );

            // FIFO at lockfile path rejected immediately without hanging on open.
            let fifo_dir = temp.path().join("lock_fifo");
            fs::create_dir(&fifo_dir).expect("mkdir fifo_dir");
            let fifo_path = port_startup_lock_path(&fifo_dir, 4141);
            let status = Command::new("mkfifo")
                .arg(&fifo_path)
                .status()
                .expect("mkfifo");
            assert!(status.success());
            assert!(matches!(
                PendingPortStartupLock::open(&fifo_dir, 4141),
                Err(CliError::InvalidDataDir { .. })
            ));
        }
    }

    #[test]
    fn port_startup_lock_retries_only_concurrent_modification_up_to_limit() {
        let temp = TempDir::new().expect("tempdir");
        let lock_path = temp.path().join("proxy.4141.lock");
        let open_dummy = || {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .expect("open dummy");
            let meta = file.metadata().expect("meta");
            (file, meta)
        };

        // 3 ConcurrentModification errors followed by Ok succeeds on attempt 4.
        let mut attempts = 0usize;
        let ok = open_verified_port_startup_lock_with(&lock_path, |p| {
            attempts += 1;
            if attempts <= PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES {
                Err(FsError::ConcurrentModification {
                    path: p.to_path_buf(),
                })
            } else {
                Ok(open_dummy())
            }
        });
        assert!(ok.is_ok(), "expected retry recovery on 4th attempt");
        assert_eq!(attempts, PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES + 1);

        // 4 consecutive ConcurrentModification errors fail closed.
        let mut attempts = 0usize;
        let exhausted = open_verified_port_startup_lock_with(&lock_path, |p| {
            attempts += 1;
            Err(FsError::ConcurrentModification {
                path: p.to_path_buf(),
            })
        });
        assert!(matches!(exhausted, Err(CliError::InvalidDataDir { .. })));
        assert_eq!(attempts, PORT_STARTUP_LOCK_MAX_CONCURRENT_OPEN_RETRIES + 1);

        // SymlinkRejected, NotRegularFile, and Io fail closed immediately on attempt 1 (zero retries).
        for (make_err, expected_is_invalid_dir) in [
            (
                Box::new(|p: &Path| FsError::SymlinkRejected {
                    path: p.to_path_buf(),
                }) as Box<dyn Fn(&Path) -> FsError>,
                true,
            ),
            (
                Box::new(|p: &Path| FsError::NotRegularFile {
                    path: p.to_path_buf(),
                }),
                true,
            ),
            (
                Box::new(|p: &Path| FsError::Io {
                    path: p.to_path_buf(),
                    source: io::Error::new(ErrorKind::PermissionDenied, "denied"),
                }),
                false,
            ),
        ] {
            let mut attempts = 0usize;
            let err = open_verified_port_startup_lock_with(&lock_path, |p| {
                attempts += 1;
                Err(make_err(p))
            })
            .expect_err("must fail closed");
            assert_eq!(attempts, 1, "non-race error must not retry");
            if expected_is_invalid_dir {
                assert!(matches!(err, CliError::InvalidDataDir { .. }));
            } else {
                assert!(matches!(err, CliError::Io(_)));
            }
        }
    }
}
