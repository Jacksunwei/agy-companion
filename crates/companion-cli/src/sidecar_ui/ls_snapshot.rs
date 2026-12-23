use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::response::Response;
use companion_core::fs_safe::{self, SymlinkPolicy};
use companion_core::{AuthStore, Config, FileAuthStore, LsEndpoint, LsHost};
use companion_providers::OpenCodeGoProvider;
use companion_proxy::bridge::{
    AntigravityQuotaBucket, AntigravityQuotaGroup, AntigravitySubscriptionState,
    RedactedAntigravitySubscription, SidecarLsSnapshot,
};
use companion_ui::{AntigravitySubscription, AntigravitySubscriptionState as UiSubState};
use http::{HeaderMap, StatusCode, header};
use serde::{Deserialize, Serialize};

use crate::CliError;
use crate::daemon::reject_non_regular_target;

use super::{SidecarUiState, api_error, api_ok, constant_time_eq};

pub(crate) const SIDECAR_SNAPSHOT_PREFIX: &str = "sidecar-snapshot-";
pub(crate) const SIDECAR_SNAPSHOT_SUFFIX: &str = ".json";
pub(crate) const MAX_SNAPSHOT_DISCOVERY_BYTES: u64 = 16 * 1024;
const SNAPSHOT_HYDRATE_TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarSnapshotDiscoveryInfo {
    pub schema_version: u32,
    pub pid: u32,
    pub port: u16,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ls_address: Option<String>,
    pub started_at_ms: u64,
    pub version: String,
}

impl std::fmt::Debug for SidecarSnapshotDiscoveryInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidecarSnapshotDiscoveryInfo")
            .field("schema_version", &self.schema_version)
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .field("ls_address", &self.ls_address)
            .field("started_at_ms", &self.started_at_ms)
            .field("version", &self.version)
            .finish()
    }
}

pub(crate) struct SidecarSnapshotGuard {
    path: PathBuf,
    expected_pid: u32,
    expected_started_at_ms: u64,
}

impl SidecarSnapshotGuard {
    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SidecarSnapshotGuard {
    fn drop(&mut self) {
        let Ok(Some((raw, _meta))) = fs_safe::read_regular_file_utf8_bounded(
            &self.path,
            MAX_SNAPSHOT_DISCOVERY_BYTES,
            SymlinkPolicy::Reject,
        ) else {
            return;
        };
        let Ok(info) = serde_json::from_str::<SidecarSnapshotDiscoveryInfo>(&raw) else {
            return;
        };
        if info.pid == self.expected_pid && info.started_at_ms == self.expected_started_at_ms {
            let _ = fs::remove_file(&self.path);
        }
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

pub(crate) fn format_ls_endpoint(ep: &LsEndpoint) -> String {
    match ep.host() {
        LsHost::Ipv4 => format!("127.0.0.1:{}", ep.port()),
        LsHost::Ipv6 => format!("[::1]:{}", ep.port()),
        LsHost::Localhost => format!("localhost:{}", ep.port()),
    }
}

pub(crate) fn sidecar_snapshot_path(runtime_data_dir: &Path, pid: u32) -> PathBuf {
    runtime_data_dir.join(format!(
        "{SIDECAR_SNAPSHOT_PREFIX}{pid}{SIDECAR_SNAPSHOT_SUFFIX}"
    ))
}

pub(crate) fn write_sidecar_snapshot_file(
    runtime_data_dir: &Path,
    info: &SidecarSnapshotDiscoveryInfo,
) -> Result<SidecarSnapshotGuard, CliError> {
    companion_core::validate_path(runtime_data_dir)?;
    fs_safe::ensure_dir_no_symlink(runtime_data_dir, 0o700)?;
    let path = sidecar_snapshot_path(runtime_data_dir, info.pid);
    reject_non_regular_target(&path, "sidecar snapshot discovery files")?;

    let mut payload =
        serde_json::to_string_pretty(info).map_err(|e| CliError::Serialization(e.to_string()))?;
    payload.push('\n');
    companion_core::write_atomic_secure(&path, payload.as_bytes())?;

    Ok(SidecarSnapshotGuard {
        path,
        expected_pid: info.pid,
        expected_started_at_ms: info.started_at_ms,
    })
}

pub(crate) fn parse_sidecar_snapshot_filename_pid(name: &str) -> Option<u32> {
    let mid = name
        .strip_prefix(SIDECAR_SNAPSHOT_PREFIX)?
        .strip_suffix(SIDECAR_SNAPSHOT_SUFFIX)?;
    if mid.is_empty() || !mid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    mid.parse::<u32>().ok().filter(|&pid| pid > 0)
}

pub(crate) fn cleanup_stale_sidecar_snapshot_files(runtime_data_dir: &Path) {
    let Ok(Some(_)) = fs_safe::inspect_existing_dir(runtime_data_dir) else {
        return;
    };
    let Ok(entries) = fs::read_dir(runtime_data_dir) else {
        return;
    };
    let self_pid = std::process::id();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        let Some(filename_pid) = parse_sidecar_snapshot_filename_pid(name_str) else {
            continue;
        };
        let path = entry.path();
        if !matches!(
            fs_safe::inspect_regular_file_if_exists(&path, Some(MAX_SNAPSHOT_DISCOVERY_BYTES)),
            Ok(Some(_))
        ) {
            continue;
        }
        let target_pid = match fs_safe::read_regular_file_utf8_bounded(
            &path,
            MAX_SNAPSHOT_DISCOVERY_BYTES,
            SymlinkPolicy::Reject,
        ) {
            Ok(Some((raw, _meta))) => serde_json::from_str::<SidecarSnapshotDiscoveryInfo>(&raw)
                .map(|info| info.pid)
                .unwrap_or(filename_pid),
            Ok(None) | Err(_) => continue,
        };
        if target_pid == self_pid {
            continue;
        }
        if crate::process::snapshot_watched_process(target_pid).is_none() {
            let _ = fs::remove_file(&path);
        }
    }
}

fn verify_bearer_token(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let Some(expected) = expected.filter(|t| !t.is_empty()) else {
        return false;
    };
    let mut iter = headers.get_all(header::AUTHORIZATION).iter();
    let Some(first) = iter.next() else {
        return false;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let Some(token) = raw.strip_prefix("Bearer ") else {
        return false;
    };
    if token.is_empty() {
        return false;
    }
    constant_time_eq(token.as_bytes(), expected.as_bytes())
}

fn redact_subscription(sub: AntigravitySubscription) -> RedactedAntigravitySubscription {
    RedactedAntigravitySubscription {
        tier_name: sub.tier_name,
        groups: sub
            .groups
            .into_iter()
            .map(|g| AntigravityQuotaGroup {
                display_name: g.display_name,
                buckets: g
                    .buckets
                    .into_iter()
                    .map(|b| AntigravityQuotaBucket {
                        window: b.window,
                        remaining_fraction: b.remaining_fraction,
                        resets_at_ms: b.resets_at_ms,
                        disabled: b.disabled,
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn map_subscription_state(state: UiSubState) -> AntigravitySubscriptionState {
    match state {
        UiSubState::Loading => AntigravitySubscriptionState::Loading,
        UiSubState::Ready => AntigravitySubscriptionState::Ready,
        UiSubState::Unavailable => AntigravitySubscriptionState::Unavailable,
    }
}

pub(super) async fn ls_snapshot_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
) -> Response {
    if !verify_bearer_token(&headers, state.bridge_token.as_deref().map(String::as_str)) {
        return api_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }

    let sub_fut = async {
        match state.antigravity_subscription.as_ref() {
            Some(cache) => cache.get_or_refresh_bounded(SNAPSHOT_HYDRATE_TIMEOUT).await,
            None => (None, None),
        }
    };

    let opencode_go_fut = async {
        let config_path = state.ui.config_path().to_path_buf();
        let auth_store = state.auth_store.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path).ok()?;
            let store: Arc<dyn AuthStore> = match auth_store {
                Some(store) => store,
                None => Arc::new(FileAuthStore::for_config_path(&config_path).ok()?),
            };
            let creds = store.load_opencode_go().ok().flatten()?;
            Some((cfg.providers.opencode_go, creds))
        })
        .await
        .ok()
        .flatten();

        let (ocgo_cfg, creds) = loaded?;
        let provider = OpenCodeGoProvider::from_config_with_credentials(
            &ocgo_cfg,
            Some(creds),
            SNAPSHOT_HYDRATE_TIMEOUT,
        )
        .ok()?;
        Some(
            state
                .ui
                .opencode_go_usage_cache()
                .get_or_refresh_bounded(&provider, SNAPSHOT_HYDRATE_TIMEOUT)
                .await,
        )
    };

    let ((sub_opt, sub_state_opt), opencode_go_usage) = tokio::join!(sub_fut, opencode_go_fut);
    let ls_connected = match state.ls_collector.as_ref() {
        Some(collector) => {
            collector.is_active().await && sub_state_opt != Some(UiSubState::Unavailable)
        }
        None => false,
    };

    let snapshot = SidecarLsSnapshot {
        schema_version: 1,
        pid: std::process::id(),
        started_at_ms: state.started_at_ms,
        ls_connected,
        antigravity_subscription: sub_opt.map(redact_subscription),
        antigravity_subscription_state: sub_state_opt.map(map_subscription_state),
        opencode_go_usage,
    };

    api_ok(&snapshot)
}
