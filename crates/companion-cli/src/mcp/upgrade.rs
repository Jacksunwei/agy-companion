use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::plugin_upgrade::{
    BinaryFingerprint, BinaryVersionProbeCache, PluginManifestRead, collect_candidate_binaries,
    read_plugin_manifest_version, resolve_desired_version, resolve_plugin_dir,
    resolve_plugin_poll_interval,
};

pub(crate) fn canonicalize_config_before_chdir(config_path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(config_path) {
        return canon;
    }
    if let (Some(parent), Some(file_name)) = (config_path.parent(), config_path.file_name())
        && !parent.as_os_str().is_empty()
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(file_name);
    }
    if config_path.is_relative()
        && let Ok(cwd) = std::env::current_dir()
    {
        return companion_core::fs_safe::normalize_path(&cwd.join(config_path));
    }
    companion_core::fs_safe::normalize_path(config_path)
}

pub(crate) fn build_mcp_upgrade_command(
    target_exe: &Path,
    config_override: Option<&Path>,
) -> std::process::Command {
    // Canonicalize `--config` BEFORE changing `cwd` to `target_exe.parent()`.
    let canonical_config = config_override.map(canonicalize_config_before_chdir);

    let mut cmd = std::process::Command::new(target_exe);
    let working_dir = target_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(PathBuf::from)
        .or_else(|| companion_core::fs_safe::default_home_dir().filter(|p| p.is_dir()))
        .unwrap_or_else(std::env::temp_dir);
    cmd.current_dir(working_dir);
    cmd.arg("mcp");
    if let Some(ref cfg) = canonical_config {
        cmd.arg("--config").arg(cfg);
    }
    cmd.arg("--resume-initialized");

    #[cfg(debug_assertions)]
    cmd.env_remove(crate::serve::TEST_HEALTH_VERSION_ENV);
    cmd
}

#[cfg(unix)]
pub(crate) fn exec_mcp_self_upgrade(
    target_exe: &Path,
    config_override: Option<&Path>,
) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let mut cmd = build_mcp_upgrade_command(target_exe, config_override);
    cmd.exec()
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpSelfUpgradeTarget {
    pub(crate) exe: PathBuf,
    pub(crate) desired_version: String,
    pub(crate) reason: &'static str,
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct McpBinaryUpgradeWatcher {
    running_version: String,
    plugin_dir: Option<PathBuf>,
    startup_exe: Option<PathBuf>,
    startup_exe_fingerprint: Option<BinaryFingerprint>,
    poll_interval: Duration,
    last_poll: Option<Instant>,
    cached_manifest: PluginManifestRead,
    has_seen_valid_manifest: bool,
    probe_cache: Arc<Mutex<BinaryVersionProbeCache>>,
}

impl McpBinaryUpgradeWatcher {
    pub(crate) fn new(running_version: String, startup_exe: Option<PathBuf>) -> Self {
        Self::with_config(
            running_version,
            startup_exe,
            resolve_plugin_dir(),
            resolve_plugin_poll_interval(),
        )
    }

    pub(crate) fn with_config(
        running_version: String,
        startup_exe: Option<PathBuf>,
        plugin_dir: Option<PathBuf>,
        poll_interval: Duration,
    ) -> Self {
        let startup_exe_fingerprint = startup_exe.as_deref().and_then(BinaryFingerprint::capture);
        Self {
            running_version,
            plugin_dir,
            startup_exe,
            startup_exe_fingerprint,
            poll_interval,
            last_poll: None,
            cached_manifest: PluginManifestRead::Absent,
            has_seen_valid_manifest: false,
            probe_cache: Arc::new(Mutex::new(BinaryVersionProbeCache::new())),
        }
    }

    #[cfg(unix)]
    pub(crate) async fn check_idle_upgrade(&mut self) -> Option<McpSelfUpgradeTarget> {
        let poll_due = self
            .last_poll
            .is_none_or(|last| last.elapsed() >= self.poll_interval);
        if !poll_due {
            return None;
        }
        self.last_poll = Some(Instant::now());

        if let Some(dir) = self.plugin_dir.clone() {
            let manifest = tokio::task::spawn_blocking(move || read_plugin_manifest_version(&dir))
                .await
                .unwrap_or(PluginManifestRead::Invalid);
            if matches!(manifest, PluginManifestRead::Valid(_)) {
                self.has_seen_valid_manifest = true;
            }
            self.cached_manifest = manifest;
        }

        let desired_version = resolve_desired_version(
            &self.cached_manifest,
            self.has_seen_valid_manifest,
            &self.running_version,
        )?
        .to_string();

        if desired_version != self.running_version {
            let plugin_dir = self.plugin_dir.clone();
            let startup_exe = self.startup_exe.clone();
            let desired_for_probe = desired_version.clone();
            let probe_cache = Arc::clone(&self.probe_cache);
            let target = tokio::task::spawn_blocking(move || {
                let candidates =
                    collect_candidate_binaries(plugin_dir.as_deref(), startup_exe.as_deref());
                probe_cache
                    .lock()
                    .ok()?
                    .find_matching_binary(&candidates, &desired_for_probe)
            })
            .await
            .ok()
            .flatten()?;
            return Some(McpSelfUpgradeTarget {
                exe: target,
                desired_version,
                reason: "version_upgrade",
            });
        }

        let (Some(startup_exe), Some(baseline_fp)) =
            (self.startup_exe.clone(), self.startup_exe_fingerprint)
        else {
            return None;
        };
        let desired_for_probe = desired_version.clone();
        let probe_cache = Arc::clone(&self.probe_cache);
        let rebuilt = tokio::task::spawn_blocking(move || {
            let current_fp = BinaryFingerprint::capture(&startup_exe)?;
            if current_fp == baseline_fp {
                return None;
            }
            probe_cache
                .lock()
                .ok()?
                .find_matching_binary(&[startup_exe], &desired_for_probe)
        })
        .await
        .ok()
        .flatten()?;

        Some(McpSelfUpgradeTarget {
            exe: rebuilt,
            desired_version,
            reason: "binary_rebuilt",
        })
    }

    #[cfg(not(unix))]
    pub(crate) async fn check_idle_upgrade(&mut self) -> Option<McpSelfUpgradeTarget> {
        None
    }
}
