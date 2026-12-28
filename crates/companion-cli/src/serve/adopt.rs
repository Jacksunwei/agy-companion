use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use companion_proxy::WatchClientKind;

use crate::daemon::{
    DEFAULT_IDLE_SHUTDOWN_SECS, DetachedDaemonOptions,
    spawn_detached_proxy_daemon_with_exe_configured,
};
#[cfg(unix)]
use crate::plugin_upgrade::BinaryFingerprint;
use crate::plugin_upgrade::{
    BinaryVersionProbeCache, PluginManifestRead, collect_candidate_binaries,
    read_plugin_manifest_version, resolve_desired_version, resolve_plugin_dir,
    resolve_plugin_poll_interval,
};
use crate::process::{HostAncestor, HostKind};

pub(super) const ADOPT_REPLACE_COOLDOWN: Duration = Duration::from_secs(10);
pub(super) const ADOPT_RECOVERY_INITIAL_BACKOFF: Duration = Duration::from_secs(2);
pub(super) const ADOPT_RECOVERY_MAX_BACKOFF: Duration = Duration::from_secs(30);
pub(super) const ADOPT_RECOVERY_HANDOFF_GRACE: Duration = Duration::from_secs(2);

#[cfg(unix)]
pub(super) fn exec_self_upgrade(target_exe: &std::path::Path) -> std::io::Error {
    use std::os::unix::process::CommandExt;

    let mut cmd = std::process::Command::new(target_exe);
    let working_dir = target_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(std::path::PathBuf::from)
        .or_else(|| companion_core::fs_safe::default_home_dir().filter(|p| p.is_dir()))
        .unwrap_or_else(std::env::temp_dir);
    cmd.current_dir(working_dir);
    cmd.args(std::env::args_os().skip(1));
    #[cfg(debug_assertions)]
    cmd.env_remove(super::TEST_HEALTH_VERSION_ENV);
    cmd.exec()
}

#[derive(Debug, Default)]
pub(super) struct AdoptRecoveryBackoff {
    consecutive_attempts: u32,
    last_attempt: Option<Instant>,
}

impl AdoptRecoveryBackoff {
    pub(super) fn reset(&mut self) {
        self.consecutive_attempts = 0;
        self.last_attempt = None;
    }

    pub(super) fn current_cooldown(&self) -> Duration {
        if self.consecutive_attempts == 0 {
            Duration::ZERO
        } else {
            let shift = (self.consecutive_attempts - 1).min(4);
            ADOPT_RECOVERY_INITIAL_BACKOFF
                .saturating_mul(1u32 << shift)
                .min(ADOPT_RECOVERY_MAX_BACKOFF)
        }
    }

    pub(super) fn is_ready(&self, now: Instant) -> bool {
        match self.last_attempt {
            None => true,
            Some(last) => now.saturating_duration_since(last) >= self.current_cooldown(),
        }
    }

    pub(super) fn record_attempt(&mut self, now: Instant) {
        self.consecutive_attempts = self.consecutive_attempts.saturating_add(1);
        self.last_attempt = Some(now);
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SelfExecReason {
    VersionUpgrade,
    BinaryRebuilt,
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SelfExecTarget {
    pub(super) exe: PathBuf,
    pub(super) reason: SelfExecReason,
}

pub(super) struct AdoptUpgradeController {
    config_path: PathBuf,
    listen_port: u16,
    running_version: String,
    plugin_dir: Option<PathBuf>,
    startup_exe: Option<PathBuf>,
    #[cfg(unix)]
    startup_exe_fingerprint: Option<BinaryFingerprint>,
    plugin_poll_interval: Duration,
    cached_host_ancestor: Option<Option<HostAncestor>>,
    last_plugin_poll: Option<Instant>,
    cached_manifest: PluginManifestRead,
    has_seen_valid_manifest: bool,
    probe_cache: Arc<Mutex<BinaryVersionProbeCache>>,
    last_replace_attempt: Option<Instant>,
    recovery_backoff: AdoptRecoveryBackoff,
    replacement_children: Vec<std::process::Child>,
    #[cfg(unix)]
    pending_self_exec: Option<(String, PathBuf)>,
}

impl AdoptUpgradeController {
    pub(super) fn new(
        config_path: PathBuf,
        listen_port: u16,
        running_version: String,
        startup_exe: Option<PathBuf>,
    ) -> Self {
        Self::with_config(
            config_path,
            listen_port,
            running_version,
            startup_exe,
            resolve_plugin_dir(),
            resolve_plugin_poll_interval(),
        )
    }

    fn with_config(
        config_path: PathBuf,
        listen_port: u16,
        running_version: String,
        startup_exe: Option<PathBuf>,
        plugin_dir: Option<PathBuf>,
        plugin_poll_interval: Duration,
    ) -> Self {
        #[cfg(unix)]
        let startup_exe_fingerprint = startup_exe.as_deref().and_then(BinaryFingerprint::capture);
        Self {
            config_path,
            listen_port,
            running_version,
            plugin_dir,
            startup_exe,
            #[cfg(unix)]
            startup_exe_fingerprint,
            plugin_poll_interval,
            cached_host_ancestor: None,
            last_plugin_poll: None,
            cached_manifest: PluginManifestRead::Absent,
            has_seen_valid_manifest: false,
            probe_cache: Arc::new(Mutex::new(BinaryVersionProbeCache::new())),
            last_replace_attempt: None,
            recovery_backoff: AdoptRecoveryBackoff::default(),
            replacement_children: Vec::new(),
            #[cfg(unix)]
            pending_self_exec: None,
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn with_test_config(
        config_path: PathBuf,
        listen_port: u16,
        running_version: String,
        startup_exe: Option<PathBuf>,
        plugin_dir: Option<PathBuf>,
        plugin_poll_interval: Duration,
    ) -> Self {
        Self::with_config(
            config_path,
            listen_port,
            running_version,
            startup_exe,
            plugin_dir,
            plugin_poll_interval,
        )
    }

    pub(super) fn set_cached_host_ancestor(&mut self, ancestor: Option<HostAncestor>) {
        self.cached_host_ancestor = Some(ancestor);
    }

    pub(super) fn reap_children(&mut self) {
        self.replacement_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    pub(super) fn on_healthy(&mut self) {
        self.recovery_backoff.reset();
    }

    pub(super) async fn resolve_watch_host(&mut self) -> Option<HostAncestor> {
        match self.cached_host_ancestor {
            Some(ancestor) => ancestor,
            None => {
                let found = tokio::task::spawn_blocking(crate::process::find_host_ancestor)
                    .await
                    .ok()
                    .flatten();
                self.cached_host_ancestor = Some(found);
                found
            }
        }
    }

    pub(super) fn watch_client_kind(kind: HostKind) -> WatchClientKind {
        match kind {
            HostKind::Desktop => WatchClientKind::Desktop,
            HostKind::Hub => WatchClientKind::CliHub,
        }
    }

    async fn find_matching_exe(&self, desired_version: &str) -> Option<PathBuf> {
        let plugin_dir = self.plugin_dir.clone();
        let startup_exe = self.startup_exe.clone();
        let desired_for_probe = desired_version.to_string();
        let probe_cache = Arc::clone(&self.probe_cache);
        tokio::task::spawn_blocking(move || {
            let candidates =
                collect_candidate_binaries(plugin_dir.as_deref(), startup_exe.as_deref());
            probe_cache
                .lock()
                .ok()?
                .find_matching_binary(&candidates, &desired_for_probe)
        })
        .await
        .ok()
        .flatten()
    }

    async fn poll_plugin_manifest_if_due(&mut self, active_health_version: Option<&str>) -> bool {
        let plugin_poll_due = self
            .last_plugin_poll
            .is_none_or(|last| last.elapsed() >= self.plugin_poll_interval);
        if plugin_poll_due {
            self.last_plugin_poll = Some(Instant::now());
            if let Some(dir) = self.plugin_dir.clone() {
                let manifest =
                    tokio::task::spawn_blocking(move || read_plugin_manifest_version(&dir))
                        .await
                        .unwrap_or(PluginManifestRead::Invalid);
                match &manifest {
                    PluginManifestRead::Valid(_) => {
                        self.has_seen_valid_manifest = true;
                    }
                    PluginManifestRead::Invalid => {
                        tracing::warn!(
                            plugin_dir = ?self.plugin_dir,
                            active_version = ?active_health_version,
                            "plugin.json failed S6 or schema validation; failing closed without spawning replacement"
                        );
                    }
                    PluginManifestRead::Absent if self.has_seen_valid_manifest => {
                        tracing::debug!(
                            plugin_dir = ?self.plugin_dir,
                            active_version = ?active_health_version,
                            "plugin.json is transiently absent after previously valid manifest; failing closed"
                        );
                    }
                    PluginManifestRead::Absent => {}
                }
                self.cached_manifest = manifest;
            }
        }
        plugin_poll_due
    }

    pub(super) async fn recover_unreachable_guarded(&mut self, should_abort: impl Fn() -> bool) {
        self.reap_children();

        let now = Instant::now();
        // Avoid spawning a duplicate bootstrap daemon during an in-flight `--replace-stale` swap.
        if self
            .last_replace_attempt
            .is_some_and(|last| now.saturating_duration_since(last) < ADOPT_RECOVERY_HANDOFF_GRACE)
        {
            return;
        }
        if !self.recovery_backoff.is_ready(now) {
            return;
        }

        self.poll_plugin_manifest_if_due(None).await;

        let target_exe = match resolve_desired_version(
            &self.cached_manifest,
            self.has_seen_valid_manifest,
            &self.running_version,
        ) {
            Some(desired) if desired != self.running_version => self
                .find_matching_exe(desired)
                .await
                .or_else(|| self.startup_exe.clone())
                .or_else(|| std::env::current_exe().ok()),
            _ => self
                .startup_exe
                .clone()
                .or_else(|| std::env::current_exe().ok()),
        };

        let Some(target_exe) = target_exe else {
            self.recovery_backoff.record_attempt(now);
            return;
        };

        let watch_pid = self.resolve_watch_host().await.map(|h| h.pid);
        if should_abort() {
            return;
        }
        match spawn_detached_proxy_daemon_with_exe_configured(
            &target_exe,
            &self.config_path,
            DetachedDaemonOptions {
                port: self.listen_port,
                idle_shutdown_secs: DEFAULT_IDLE_SHUTDOWN_SECS,
                watch_pid,
                replace_stale: false,
            },
        ) {
            Ok(child) => {
                tracing::info!(
                    port = self.listen_port,
                    bootstrap_exe = %target_exe.display(),
                    bootstrap_pid = child.id(),
                    ?watch_pid,
                    "proxy /health unreachable; spawned detached bootstrap daemon"
                );
                self.replacement_children.push(child);
                self.recovery_backoff.record_attempt(now);
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    port = self.listen_port,
                    bootstrap_exe = %target_exe.display(),
                    "failed to spawn detached bootstrap daemon for unreachable proxy; backing off"
                );
                self.recovery_backoff.record_attempt(now);
            }
        }
    }

    #[cfg(unix)]
    async fn check_startup_exe_rebuilt(&self, desired_version: &str) -> Option<PathBuf> {
        let (Some(startup_exe), Some(baseline_fp)) =
            (self.startup_exe.clone(), self.startup_exe_fingerprint)
        else {
            return None;
        };
        let desired_for_probe = desired_version.to_string();
        let probe_cache = Arc::clone(&self.probe_cache);
        tokio::task::spawn_blocking(move || {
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
        .flatten()
    }

    #[cfg(all(test, unix))]
    pub(super) async fn tick(&mut self, active_health_version: &str) -> Option<SelfExecTarget> {
        self.tick_guarded(active_health_version, || false).await
    }

    pub(super) async fn tick_guarded(
        &mut self,
        active_health_version: &str,
        should_abort: impl Fn() -> bool,
    ) -> Option<SelfExecTarget> {
        self.reap_children();

        let plugin_poll_due = self
            .poll_plugin_manifest_if_due(Some(active_health_version))
            .await;

        let desired_version = resolve_desired_version(
            &self.cached_manifest,
            self.has_seen_valid_manifest,
            &self.running_version,
        )
        .map(str::to_string)?;

        if active_health_version == desired_version {
            #[cfg(unix)]
            if desired_version != self.running_version {
                if let Some((ref pending_ver, ref pending_exe)) = self.pending_self_exec
                    && pending_ver == &desired_version
                {
                    return Some(SelfExecTarget {
                        exe: pending_exe.clone(),
                        reason: SelfExecReason::VersionUpgrade,
                    });
                }
                if plugin_poll_due
                    && let Some(target_exe) = self.find_matching_exe(&desired_version).await
                {
                    return Some(SelfExecTarget {
                        exe: target_exe,
                        reason: SelfExecReason::VersionUpgrade,
                    });
                }
            } else if plugin_poll_due
                && let Some(target_exe) = self.check_startup_exe_rebuilt(&desired_version).await
            {
                return Some(SelfExecTarget {
                    exe: target_exe,
                    reason: SelfExecReason::BinaryRebuilt,
                });
            }
            return None;
        }
        if self
            .last_replace_attempt
            .is_some_and(|last| last.elapsed() < ADOPT_REPLACE_COOLDOWN)
        {
            return None;
        }

        let target_exe = if desired_version == self.running_version {
            self.startup_exe
                .clone()
                .or_else(|| std::env::current_exe().ok())
        } else {
            if !plugin_poll_due {
                return None;
            }
            self.find_matching_exe(&desired_version).await
        }?;

        let watch_pid = self.resolve_watch_host().await.map(|h| h.pid);
        if should_abort() {
            return None;
        }
        match spawn_detached_proxy_daemon_with_exe_configured(
            &target_exe,
            &self.config_path,
            DetachedDaemonOptions {
                port: self.listen_port,
                idle_shutdown_secs: DEFAULT_IDLE_SHUTDOWN_SECS,
                watch_pid,
                replace_stale: true,
            },
        ) {
            Ok(child) => {
                tracing::info!(
                    active_version = %active_health_version,
                    desired_version = %desired_version,
                    replacement_exe = %target_exe.display(),
                    replacement_pid = child.id(),
                    ?watch_pid,
                    "detected proxy version mismatch; spawned detached replacement daemon"
                );
                #[cfg(unix)]
                if desired_version != self.running_version {
                    self.pending_self_exec = Some((desired_version, target_exe));
                }
                self.replacement_children.push(child);
                self.last_replace_attempt = Some(Instant::now());
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    active_version = %active_health_version,
                    desired_version = %desired_version,
                    replacement_exe = %target_exe.display(),
                    "failed to spawn detached replacement daemon on version mismatch; continuing to monitor"
                );
                self.last_replace_attempt = Some(Instant::now());
            }
        }
        None
    }
}
