use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use companion_core::fs_safe::{self, FsError, SymlinkPolicy};
use serde::{Deserialize, Serialize};

use crate::CliError;
use crate::daemon::reject_non_regular_target;

const MAX_MCP_PID_FILE_BYTES: u64 = 16 * 1024;

pub fn mcp_pid_filename(pid: u32) -> String {
    format!("mcp-{pid}.pid")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpPidInfo {
    pub pid: u32,
    pub started_at_ms: u64,
    pub version: String,
}

impl McpPidInfo {
    pub fn for_current_process() -> Self {
        let started_at_ms = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        Self {
            pid: std::process::id(),
            started_at_ms,
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// RAII guard that removes `<runtime_data_dir>/mcp-<pid>.pid` on drop only if
/// `(pid, started_at_ms)` still matches this process instance.
#[derive(Debug)]
pub struct McpPidGuard {
    path: PathBuf,
    expected_pid: u32,
    expected_started_at_ms: u64,
}

impl McpPidGuard {
    pub fn write(runtime_data_dir: &Path, info: &McpPidInfo) -> Result<Self, CliError> {
        companion_core::validate_path(runtime_data_dir)?;
        match fs_safe::ensure_dir_no_symlink(runtime_data_dir, 0o700) {
            Ok(()) => {}
            Err(FsError::SymlinkRejected { path }) => {
                return Err(CliError::InvalidDataDir {
                    path,
                    reason: "symbolic links are not allowed for data directories".to_string(),
                });
            }
            Err(FsError::NotDirectory { path }) => {
                return Err(CliError::InvalidDataDir {
                    path,
                    reason: "data directory path must be a directory".to_string(),
                });
            }
            Err(err) => return Err(CliError::from(err)),
        }

        let pid_path = runtime_data_dir.join(mcp_pid_filename(info.pid));
        companion_core::validate_path(&pid_path)?;
        reject_non_regular_target(&pid_path, "MCP PID files")?;

        let mut payload = serde_json::to_string_pretty(info)
            .map_err(|err| CliError::Serialization(err.to_string()))?;
        payload.push('\n');

        companion_core::write_atomic_secure(&pid_path, payload.as_bytes())?;
        Ok(Self {
            path: pid_path,
            expected_pid: info.pid,
            expected_started_at_ms: info.started_at_ms,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for McpPidGuard {
    fn drop(&mut self) {
        remove_mcp_pid_if_matches(&self.path, self.expected_pid, self.expected_started_at_ms);
    }
}

pub(crate) fn read_mcp_pid(pid_path: &Path) -> Result<Option<McpPidInfo>, CliError> {
    let Some(read) = fs_safe::read_regular_file_bounded(
        pid_path,
        MAX_MCP_PID_FILE_BYTES,
        SymlinkPolicy::Reject,
    )?
    else {
        return Ok(None);
    };
    let info: McpPidInfo = serde_json::from_slice(&read.bytes)
        .map_err(|err| CliError::Serialization(err.to_string()))?;
    Ok(Some(info))
}

pub(crate) fn remove_mcp_pid_if_matches(
    pid_path: &Path,
    expected_pid: u32,
    expected_started_at_ms: u64,
) {
    let Ok(Some(current)) = read_mcp_pid(pid_path) else {
        return;
    };
    if current.pid == expected_pid && current.started_at_ms == expected_started_at_ms {
        let _ = fs::remove_file(pid_path);
    }
}
