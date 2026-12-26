use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use companion_core::codex_quota::CodexQuotaStore;
use companion_core::fs_safe::{self, SymlinkPolicy};
use companion_core::ollama_quota::OllamaQuotaStore;
use companion_core::openrouter_quota::OpenRouterQuotaStore;
use companion_core::{
    LsEndpoint, OLLAMA_QUOTA_DB_FILENAME, OPENROUTER_QUOTA_DB_FILENAME, validate_path,
};
use companion_proxy::bridge::SidecarLsSnapshot;
use companion_proxy::{
    CodexQuotaLoader, OllamaQuotaLoader, OpenRouterKeyStatusLoader, SidecarSnapshotFetcher,
};
use http::{StatusCode, header};
use serde::{Deserialize, Serialize};

use crate::CliError;
use crate::daemon::{
    STARTUP_LOCK_POLL_INTERVAL, STARTUP_LOCK_TIMEOUT, acquire_port_startup_lock_sync_with_timeout,
    reject_non_regular_target,
};
use crate::sidecar_ui::ls_snapshot::{
    MAX_SNAPSHOT_DISCOVERY_BYTES, SidecarSnapshotDiscoveryInfo, parse_sidecar_snapshot_filename_pid,
};

pub(crate) const MCP_BRIDGE_FILENAME: &str = "mcp-bridge.json";
const CODEX_QUOTA_DB_FILENAME: &str = "codex-quota.db";
const MAX_MCP_BRIDGE_BYTES: u64 = 16 * 1024;
const MAX_SIDECAR_SNAPSHOT_BYTES: usize = 128 * 1024;
const MAX_SIDECAR_CANDIDATES: usize = 8;
const SIDECAR_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const SIDECAR_TOTAL_TIMEOUT: Duration = Duration::from_millis(1_000);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct McpBridgeInfo {
    pub schema_version: u32,
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub version: String,
    pub started_at_ms: u64,
    pub role: String,
}

impl std::fmt::Debug for McpBridgeInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpBridgeInfo")
            .field("schema_version", &self.schema_version)
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .field("version", &self.version)
            .field("started_at_ms", &self.started_at_ms)
            .field("role", &self.role)
            .finish()
    }
}

pub(crate) struct McpBridgeGuard {
    path: PathBuf,
    expected_pid: u32,
    expected_started_at_ms: u64,
    port: u16,
}

impl McpBridgeGuard {
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for McpBridgeGuard {
    fn drop(&mut self) {
        remove_mcp_bridge_if_matches_locked_with_timeout(
            &self.path,
            self.expected_pid,
            self.expected_started_at_ms,
            self.port,
            STARTUP_LOCK_TIMEOUT,
            STARTUP_LOCK_POLL_INTERVAL,
        );
    }
}

pub(crate) fn current_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

pub(crate) fn read_mcp_bridge(path: &Path) -> Result<Option<McpBridgeInfo>, CliError> {
    let Some((raw, _meta)) =
        fs_safe::read_regular_file_utf8_bounded(path, MAX_MCP_BRIDGE_BYTES, SymlinkPolicy::Reject)?
    else {
        return Ok(None);
    };
    let parsed: McpBridgeInfo =
        serde_json::from_str(&raw).map_err(|e| CliError::Serialization(e.to_string()))?;
    Ok(Some(parsed))
}

pub(crate) fn write_mcp_bridge(
    path: &Path,
    info: &McpBridgeInfo,
) -> Result<McpBridgeGuard, CliError> {
    validate_path(path)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs_safe::ensure_dir_no_symlink(parent, 0o700)?;
    reject_non_regular_target(path, "MCP bridge discovery files")?;

    let mut payload =
        serde_json::to_string_pretty(info).map_err(|e| CliError::Serialization(e.to_string()))?;
    payload.push('\n');
    companion_core::write_atomic_secure(path, payload.as_bytes())?;

    Ok(McpBridgeGuard {
        path: path.to_path_buf(),
        expected_pid: info.pid,
        expected_started_at_ms: info.started_at_ms,
        port: info.port,
    })
}

pub(crate) fn remove_mcp_bridge_if_matches_locked_with_timeout(
    path: &Path,
    expected_pid: u32,
    expected_started_at_ms: u64,
    port: u16,
    lock_timeout: Duration,
    poll_interval: Duration,
) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if !meta.file_type().is_file() {
        return;
    }
    let Some(runtime_data_dir) = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
    else {
        return;
    };
    let Some(_lock_guard) = acquire_port_startup_lock_sync_with_timeout(
        runtime_data_dir,
        port,
        lock_timeout,
        poll_interval,
    ) else {
        return;
    };
    if matches!(
        read_mcp_bridge(path),
        Ok(Some(cur)) if cur.pid == expected_pid && cur.started_at_ms == expected_started_at_ms
    ) {
        let _ = fs::remove_file(path);
    }
}

pub(crate) fn discover_live_sidecar_candidates(
    runtime_data_dir: &Path,
    client_ls_endpoint: Option<&LsEndpoint>,
) -> Vec<SidecarSnapshotDiscoveryInfo> {
    discover_live_sidecar_candidates_with_liveness(runtime_data_dir, client_ls_endpoint, |pid| {
        crate::process::snapshot_watched_process(pid).is_some()
    })
}

pub(crate) fn discover_live_sidecar_candidates_with_liveness<F>(
    runtime_data_dir: &Path,
    client_ls_endpoint: Option<&LsEndpoint>,
    mut is_alive: F,
) -> Vec<SidecarSnapshotDiscoveryInfo>
where
    F: FnMut(u32) -> bool,
{
    let Ok(Some(_)) = fs_safe::inspect_existing_dir(runtime_data_dir) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(runtime_data_dir) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if parse_sidecar_snapshot_filename_pid(name_str).is_none() {
            continue;
        }
        let path = entry.path();
        let Ok(Some((raw, _meta))) = fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_SNAPSHOT_DISCOVERY_BYTES,
            SymlinkPolicy::Reject,
        ) else {
            continue;
        };
        let Ok(info) = serde_json::from_str::<SidecarSnapshotDiscoveryInfo>(&raw) else {
            continue;
        };
        if info.schema_version != 1 || info.port == 0 || info.token.trim().is_empty() {
            continue;
        }
        if !is_alive(info.pid) {
            continue;
        }
        candidates.push(info);
    }

    candidates.sort_by(|a, b| {
        let a_matches = matches_client_ls(a.ls_address.as_deref(), client_ls_endpoint);
        let b_matches = matches_client_ls(b.ls_address.as_deref(), client_ls_endpoint);
        b_matches
            .cmp(&a_matches)
            .then_with(|| b.started_at_ms.cmp(&a.started_at_ms))
            .then_with(|| b.pid.cmp(&a.pid))
    });
    candidates.truncate(MAX_SIDECAR_CANDIDATES);
    candidates
}

fn matches_client_ls(candidate_ls: Option<&str>, client_ls: Option<&LsEndpoint>) -> bool {
    let (Some(raw), Some(expected)) = (candidate_ls, client_ls) else {
        return false;
    };
    let Ok(parsed) = LsEndpoint::parse(raw.trim()) else {
        return false;
    };
    &parsed == expected
}

async fn fetch_snapshot_from_candidate(
    client: &reqwest::Client,
    candidate: &SidecarSnapshotDiscoveryInfo,
) -> Option<SidecarLsSnapshot> {
    let url = format!("http://127.0.0.1:{}/_bridge/v1/ls-snapshot", candidate.port);
    let mut resp = client
        .get(&url)
        .header(header::AUTHORIZATION, format!("Bearer {}", candidate.token))
        .send()
        .await
        .ok()?;
    if resp.status() != StatusCode::OK {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_SIDECAR_SNAPSHOT_BYTES as u64)
    {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > MAX_SIDECAR_SNAPSHOT_BYTES {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<SidecarLsSnapshot>(&buf).ok()
}

pub(crate) fn build_sidecar_snapshot_fetcher(
    runtime_data_dir: PathBuf,
) -> Result<SidecarSnapshotFetcher, CliError> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(SIDECAR_CONNECT_TIMEOUT)
        .timeout(SIDECAR_TOTAL_TIMEOUT)
        .build()
        .map_err(|err| CliError::Io(std::io::Error::other(err.to_string())))?;

    Ok(Arc::new(move |client_ls_address: Option<&str>| {
        let dir = runtime_data_dir.clone();
        let http = client.clone();
        let parsed_ls = client_ls_address.and_then(|raw| LsEndpoint::parse(raw.trim()).ok());
        Box::pin(async move {
            let candidates = tokio::task::spawn_blocking(move || {
                discover_live_sidecar_candidates(&dir, parsed_ls.as_ref())
            })
            .await
            .ok()?;
            for candidate in candidates {
                if let Some(snapshot) = fetch_snapshot_from_candidate(&http, &candidate).await {
                    return Some(snapshot);
                }
            }
            None
        })
    }))
}

fn usage_dir_and_db_exist(usage_dir: &Path, db_filename: &str) -> bool {
    matches!(fs_safe::inspect_existing_dir(usage_dir), Ok(Some(_)))
        && matches!(
            fs_safe::inspect_regular_file_if_exists(&usage_dir.join(db_filename), None),
            Ok(Some(_))
        )
}

fn classify_quota_error_kind(err: &companion_core::CoreError) -> &'static str {
    match err {
        companion_core::CoreError::Fs(fs_err) => match fs_err {
            companion_core::FsError::SymlinkRejected { .. } => "symlink_rejected",
            companion_core::FsError::NotRegularFile { .. } => "not_regular_file",
            companion_core::FsError::ConcurrentModification { .. } => "concurrent_modification",
            companion_core::FsError::NotDirectory { .. } => "not_directory",
            companion_core::FsError::SizeLimitExceeded { .. } => "size_limit_exceeded",
            _ => "fs_error",
        },
        companion_core::CoreError::UsageDatabase { .. } => "sqlite_error",
        _ => "io_error",
    }
}

pub(crate) fn build_codex_quota_loader(usage_dir: PathBuf) -> CodexQuotaLoader {
    Arc::new(move |binding| {
        if !usage_dir_and_db_exist(&usage_dir, CODEX_QUOTA_DB_FILENAME) {
            return None;
        }
        let store = match CodexQuotaStore::new(&usage_dir) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(
                    provider = "codex",
                    error_kind = classify_quota_error_kind(&err),
                    "failed to open codex-quota.db"
                );
                return None;
            }
        };
        match store.read(*binding) {
            Ok(val) => val,
            Err(err) => {
                tracing::warn!(
                    provider = "codex",
                    error_kind = classify_quota_error_kind(&err),
                    "failed to read codex-quota.db"
                );
                None
            }
        }
    })
}

pub(crate) fn build_ollama_quota_loader(usage_dir: PathBuf) -> OllamaQuotaLoader {
    Arc::new(move || {
        if !usage_dir_and_db_exist(&usage_dir, OLLAMA_QUOTA_DB_FILENAME) {
            return None;
        }
        let store = match OllamaQuotaStore::new(&usage_dir) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(
                    provider = "ollama",
                    error_kind = classify_quota_error_kind(&err),
                    "failed to open ollama-quota.db"
                );
                return None;
            }
        };
        match store.read() {
            Ok(val) => val,
            Err(err) => {
                tracing::warn!(
                    provider = "ollama",
                    error_kind = classify_quota_error_kind(&err),
                    "failed to read ollama-quota.db"
                );
                None
            }
        }
    })
}

pub(crate) fn build_openrouter_key_status_loader(usage_dir: PathBuf) -> OpenRouterKeyStatusLoader {
    Arc::new(move || {
        if !usage_dir_and_db_exist(&usage_dir, OPENROUTER_QUOTA_DB_FILENAME) {
            return None;
        }
        let store = match OpenRouterQuotaStore::new(&usage_dir) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(
                    provider = "openrouter",
                    error_kind = classify_quota_error_kind(&err),
                    "failed to open openrouter-quota.db"
                );
                return None;
            }
        };
        match store.load_key_status() {
            Ok(val) => val,
            Err(err) => {
                tracing::warn!(
                    provider = "openrouter",
                    error_kind = classify_quota_error_kind(&err),
                    "failed to read openrouter-quota.db"
                );
                None
            }
        }
    })
}
