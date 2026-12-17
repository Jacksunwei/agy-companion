use std::collections::HashMap;
use std::io::ErrorKind;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use companion_core::{AuthStore, FileAuthStore, SqliteUsageSink, UsageSink, WakeDetector};
use companion_providers::{
    CodexAuth, CodexAuthManager, CodexAuthOptions, CodexQuotaPublisher,
    DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT, LocalOllamaCatalogCache, LoopbackProxyClient,
    OllamaProvider, OpenRouterCatalogPriceObserver, UsageCostObserver,
};
use companion_proxy::{
    OpenRouterMetadataCache, OpenRouterMetadataLoader, ProxyError, ProxyState, ProxyStateOptions,
};

use crate::daemon::{
    DEFAULT_IDLE_SHUTDOWN_SECS, DetachedDaemonOptions, MAX_PROXY_LOG_BYTES, PROXY_LOG_FILENAME,
    PROXY_LOG_ROTATED_FILENAME, PROXY_PID_FILENAME, PendingPortStartupLock, PortStartupLockAttempt,
    PortStartupLockGuard, ProxyPidGuard, ProxyPidInfo, RotatingFileWriter,
    STARTUP_LOCK_POLL_INTERVAL, STARTUP_LOCK_TIMEOUT, ServeLogTarget, read_proxy_pid,
    reject_non_regular_target, resolve_runtime_data_dir,
    spawn_detached_proxy_daemon_with_exe_configured, write_proxy_pid,
};
#[cfg(unix)]
use crate::plugin_upgrade::BinaryFingerprint;
use crate::plugin_upgrade::{
    BinaryVersionProbeCache, PluginManifestRead, collect_candidate_binaries,
    read_plugin_manifest_version, resolve_desired_version, resolve_plugin_dir,
    resolve_plugin_poll_interval,
};
use crate::process::GracefulStopOutcome;
use crate::{CliError, load_config_checked, precheck_existing_data_dir, resolve_cli_config_path};

#[cfg(all(test, unix))]
mod adopt_tests;
mod codex_quota;
mod openrouter_quota;
mod parent_watch;

pub const ADOPT_RUNNING_POLL_INTERVAL: Duration = Duration::from_millis(500);
pub const WATCH_PID_POLL_INTERVAL: Duration = Duration::from_millis(500);
const REPLACE_STALE_BIND_POLL_INTERVAL: Duration = Duration::from_millis(10);
const REPLACE_STALE_BIND_TIMEOUT: Duration = Duration::from_secs(3);
const REPLACE_STALE_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const REPLACE_STALE_HEALTH_RETRY_TIMEOUT: Duration = Duration::from_millis(1_500);
const REPLACE_STALE_HEALTH_PER_PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const REPLACE_STALE_HEALTH_RETRY_INTERVAL: Duration = Duration::from_millis(25);
const ADOPT_REPLACE_COOLDOWN: Duration = Duration::from_secs(10);
const ADOPT_RECOVERY_INITIAL_BACKOFF: Duration = Duration::from_secs(2);
const ADOPT_RECOVERY_MAX_BACKOFF: Duration = Duration::from_secs(30);
const ADOPT_RECOVERY_HANDOFF_GRACE: Duration = Duration::from_secs(2);

pub const CODEX_OAUTH_ISSUER_ENV: &str = "AGY_COMPANION_CODEX_OAUTH_ISSUER";
pub const CODEX_CALLBACK_PORT_ENV: &str = "AGY_COMPANION_CODEX_CALLBACK_PORT";
#[cfg(debug_assertions)]
pub const TEST_HEALTH_VERSION_ENV: &str = "AGY_COMPANION_TEST_HEALTH_VERSION";

#[cfg(debug_assertions)]
fn resolve_test_health_version_override() -> Option<String> {
    let raw = std::env::var(TEST_HEALTH_VERSION_ENV).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    Some(trimmed.to_string())
}

fn resolve_proxy_role(options: &ServeOptions) -> &'static str {
    if options.watch_pid.is_some()
        || options.replace_stale
        || options.idle_shutdown_secs.is_some_and(|secs| secs > 0)
    {
        "bootstrap"
    } else {
        "standalone"
    }
}

fn codex_auth_options_from_env() -> Result<CodexAuthOptions, CliError> {
    let mut opts = CodexAuthOptions::default();
    if let Ok(raw_issuer) = std::env::var(CODEX_OAUTH_ISSUER_ENV) {
        let trimmed = raw_issuer.trim();
        if !trimmed.is_empty() {
            companion_core::validate_upstream_url(trimmed)?;
            opts.oauth_issuer = trimmed.to_string();
        }
    }
    if let Ok(raw_port) = std::env::var(CODEX_CALLBACK_PORT_ENV) {
        let trimmed = raw_port.trim();
        if !trimmed.is_empty() {
            let port: u16 = trimmed.parse().map_err(|_| {
                CliError::Install(format!(
                    "invalid {CODEX_CALLBACK_PORT_ENV} value '{trimmed}': expected integer 0..=65535"
                ))
            })?;
            opts.callback_bind_port = port;
        }
    }
    Ok(opts)
}

#[cfg(unix)]
fn exec_self_upgrade(target_exe: &std::path::Path) -> std::io::Error {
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
    cmd.env_remove(TEST_HEALTH_VERSION_ENV);
    cmd.exec()
}

#[derive(Debug, Default)]
struct AdoptRecoveryBackoff {
    consecutive_attempts: u32,
    last_attempt: Option<Instant>,
}

impl AdoptRecoveryBackoff {
    fn reset(&mut self) {
        self.consecutive_attempts = 0;
        self.last_attempt = None;
    }

    fn current_cooldown(&self) -> Duration {
        if self.consecutive_attempts == 0 {
            Duration::ZERO
        } else {
            let shift = (self.consecutive_attempts - 1).min(4);
            ADOPT_RECOVERY_INITIAL_BACKOFF
                .saturating_mul(1u32 << shift)
                .min(ADOPT_RECOVERY_MAX_BACKOFF)
        }
    }

    fn is_ready(&self, now: Instant) -> bool {
        match self.last_attempt {
            None => true,
            Some(last) => now.saturating_duration_since(last) >= self.current_cooldown(),
        }
    }

    fn record_attempt(&mut self, now: Instant) {
        self.consecutive_attempts = self.consecutive_attempts.saturating_add(1);
        self.last_attempt = Some(now);
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelfExecReason {
    VersionUpgrade,
    BinaryRebuilt,
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct SelfExecTarget {
    exe: PathBuf,
    reason: SelfExecReason,
}

struct AdoptUpgradeController {
    config_path: PathBuf,
    listen_port: u16,
    running_version: String,
    plugin_dir: Option<PathBuf>,
    startup_exe: Option<PathBuf>,
    #[cfg(unix)]
    startup_exe_fingerprint: Option<BinaryFingerprint>,
    plugin_poll_interval: Duration,
    cached_ancestor_pid: Option<Option<u32>>,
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
    fn new(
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
            cached_ancestor_pid: None,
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
    fn with_test_config(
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

    fn set_cached_ancestor_pid(&mut self, pid: Option<u32>) {
        self.cached_ancestor_pid = Some(pid);
    }

    fn reap_children(&mut self) {
        self.replacement_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    fn on_healthy(&mut self) {
        self.recovery_backoff.reset();
    }

    async fn resolve_watch_pid(&mut self) -> Option<u32> {
        match self.cached_ancestor_pid {
            Some(pid) => pid,
            None => {
                let found =
                    tokio::task::spawn_blocking(crate::process::find_antigravity_ancestor_pid)
                        .await
                        .ok()
                        .flatten();
                self.cached_ancestor_pid = Some(found);
                found
            }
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

    async fn recover_unreachable_guarded(&mut self, should_abort: impl Fn() -> bool) {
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

        let watch_pid = self.resolve_watch_pid().await;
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
    async fn tick(&mut self, active_health_version: &str) -> Option<SelfExecTarget> {
        self.tick_guarded(active_health_version, || false).await
    }

    async fn tick_guarded(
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

        let watch_pid = self.resolve_watch_pid().await;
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

enum StartupLockOutcome {
    Acquired(PortStartupLockGuard),
    ExitClean,
}

async fn acquire_port_startup_lock<F>(
    runtime_data_dir: &std::path::Path,
    listen_port: u16,
    listen_addr: std::net::SocketAddr,
    probe_client: Option<&LoopbackProxyClient>,
    expected_version: &str,
    signal_shutdown_fut: &mut F,
) -> Result<StartupLockOutcome, CliError>
where
    F: std::future::Future<Output = ()> + Unpin,
{
    acquire_port_startup_lock_with_timeout(
        runtime_data_dir,
        listen_port,
        listen_addr,
        probe_client,
        expected_version,
        signal_shutdown_fut,
        STARTUP_LOCK_TIMEOUT,
        STARTUP_LOCK_POLL_INTERVAL,
        REPLACE_STALE_PROBE_TIMEOUT,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn acquire_port_startup_lock_with_timeout<F>(
    runtime_data_dir: &std::path::Path,
    listen_port: u16,
    listen_addr: std::net::SocketAddr,
    probe_client: Option<&LoopbackProxyClient>,
    expected_version: &str,
    signal_shutdown_fut: &mut F,
    lock_timeout: Duration,
    poll_interval: Duration,
    probe_timeout: Duration,
) -> Result<StartupLockOutcome, CliError>
where
    F: std::future::Future<Output = ()> + Unpin,
{
    let mut pending = PendingPortStartupLock::open(runtime_data_dir, listen_port)?;
    let deadline = Instant::now() + lock_timeout;

    loop {
        match pending.try_lock()? {
            PortStartupLockAttempt::Acquired(guard) => {
                return Ok(StartupLockOutcome::Acquired(guard));
            }
            PortStartupLockAttempt::WouldBlock(still_pending) => {
                pending = still_pending;
            }
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if let Some(probe) = probe_client
                && let Some(health) = probe
                    .probe_healthy_companion(listen_port, Some(probe_timeout))
                    .await
                && health.version == expected_version
            {
                tracing::info!(
                    addr = %listen_addr,
                    version = %health.version,
                    "matching-version agy-companion proxy already occupies port after startup lock timeout; exiting cleanly"
                );
                return Ok(StartupLockOutcome::ExitClean);
            }
            return Err(CliError::Proxy(ProxyError::Bind {
                addr: listen_addr,
                source: std::io::Error::new(
                    ErrorKind::TimedOut,
                    format!("timed out waiting for proxy startup lock on port {listen_port}"),
                ),
            }));
        }

        tokio::select! {
            _ = &mut *signal_shutdown_fut => {
                return Ok(StartupLockOutcome::ExitClean);
            }
            _ = tokio::time::sleep(poll_interval.min(remaining)) => {}
        }
    }
}

enum ReplaceStaleHealthProbe {
    Companion(companion_core::HealthResponse),
    NotCompanion,
    Shutdown,
}

async fn probe_stale_companion_health<F>(
    probe: &LoopbackProxyClient,
    listen_port: u16,
    signal_shutdown_fut: &mut F,
    total_timeout: Duration,
    per_probe_timeout: Duration,
    retry_interval: Duration,
) -> ReplaceStaleHealthProbe
where
    F: std::future::Future<Output = ()> + Unpin,
{
    let deadline = Instant::now() + total_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return ReplaceStaleHealthProbe::NotCompanion;
        }
        let attempt_timeout = remaining
            .min(per_probe_timeout)
            .max(Duration::from_millis(1));
        match probe.probe_health(listen_port, Some(attempt_timeout)).await {
            Ok(health) => {
                if health.status == "ok" && health.protocol_version > 0 {
                    return ReplaceStaleHealthProbe::Companion(health);
                }
                return ReplaceStaleHealthProbe::NotCompanion;
            }
            Err(
                companion_providers::ProbeError::Timeout { .. }
                | companion_providers::ProbeError::Connect { .. },
            ) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return ReplaceStaleHealthProbe::NotCompanion;
                }
                tokio::select! {
                    _ = &mut *signal_shutdown_fut => {
                        return ReplaceStaleHealthProbe::Shutdown;
                    }
                    _ = tokio::time::sleep(retry_interval.min(remaining)) => {}
                }
            }
            Err(
                companion_providers::ProbeError::UnexpectedStatus { .. }
                | companion_providers::ProbeError::Redirect { .. }
                | companion_providers::ProbeError::InvalidJson { .. }
                | companion_providers::ProbeError::BodyTooLarge { .. }
                | companion_providers::ProbeError::Transport { .. }
                | companion_providers::ProbeError::ClientBuild,
            ) => {
                return ReplaceStaleHealthProbe::NotCompanion;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_serve_proxy_state(
    config: companion_core::Config,
    usage_sink: Arc<dyn UsageSink>,
    config_path: PathBuf,
    auth_store: Arc<dyn AuthStore>,
    proxy_role: &str,
    upstream_catalog: Arc<companion_core::UpstreamModelCatalog>,
    quota_tx: tokio::sync::mpsc::Sender<companion_core::CodexRateLimitObservation>,
    openrouter_tx: tokio::sync::mpsc::Sender<openrouter_quota::OpenRouterQuotaEvent>,
    openrouter_metadata_cache: OpenRouterMetadataCache,
    openrouter_metadata_loader: OpenRouterMetadataLoader,
    local_ollama_catalog: Arc<LocalOllamaCatalogCache>,
    codex_auth: Arc<CodexAuthManager>,
    wake_detector: Arc<WakeDetector>,
    #[cfg(feature = "dev-debug")] debug_paths: (PathBuf, PathBuf),
    #[cfg(debug_assertions)] health_version_override: Option<String>,
) -> Result<ProxyState, CliError> {
    let openrouter_publisher = Arc::new(
        openrouter_quota::OpenRouterQuotaPublisher::new(openrouter_tx)
            .with_metadata_cache(Arc::clone(&openrouter_metadata_cache)),
    );
    #[allow(unused_mut)]
    let mut state_opts = ProxyStateOptions {
        config_path: Some(config_path),
        auth_store: Some(auth_store),
        role: Some(proxy_role.to_string()),
        upstream_catalog: Some(upstream_catalog),
        codex_quota_publisher: Some(CodexQuotaPublisher::new(quota_tx)),
        openrouter_cost_observer: Some(
            Arc::clone(&openrouter_publisher) as Arc<dyn UsageCostObserver>
        ),
        openrouter_price_observer: Some(
            openrouter_publisher as Arc<dyn OpenRouterCatalogPriceObserver>,
        ),
        openrouter_metadata_cache: Some(openrouter_metadata_cache),
        openrouter_metadata_loader: Some(openrouter_metadata_loader),
        local_ollama_catalog: Some(local_ollama_catalog),
        wake_detector: Some(wake_detector),
        ..Default::default()
    };
    #[cfg(feature = "dev-debug")]
    {
        state_opts.debug_config_path = Some(debug_paths.0);
        state_opts.debug_cache_dir = Some(debug_paths.1);
    }
    #[cfg(debug_assertions)]
    {
        state_opts.health_version_override = health_version_override;
    }
    ProxyState::from_config_with_codex_auth(
        config,
        usage_sink,
        state_opts,
        codex_auth as Arc<dyn CodexAuth>,
    )
    .map_err(CliError::from)
}

struct SidecarShutdownGuard(tokio::sync::watch::Sender<bool>);

impl Drop for SidecarShutdownGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

async fn shutdown_sidecar_ui(
    sidecar_shutdown_guard: Option<SidecarShutdownGuard>,
    sidecar_ui_handle: &mut Option<tokio::task::JoinHandle<()>>,
) {
    drop(sidecar_shutdown_guard);
    if let Some(handle) = sidecar_ui_handle.take() {
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }
}

#[derive(Default)]
pub struct ServeOptions {
    pub port_override: Option<u16>,
    pub config_override: Option<PathBuf>,
    pub adopt_running: bool,
    pub auto_enable_launcher: bool,
    pub idle_shutdown_secs: Option<u64>,
    pub watch_pid: Option<u32>,
    pub replace_stale: bool,
    pub log_target: Option<ServeLogTarget>,
}

pub async fn run_serve(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
) -> Result<(), CliError> {
    run_serve_with_options(port_override, config_override, false).await
}

pub async fn run_serve_with_options(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    adopt_running: bool,
) -> Result<(), CliError> {
    run_serve_configured(ServeOptions {
        port_override,
        config_override,
        adopt_running,
        auto_enable_launcher: false,
        idle_shutdown_secs: None,
        watch_pid: None,
        replace_stale: false,
        log_target: None,
    })
    .await
}

pub async fn run_serve_configured(options: ServeOptions) -> Result<(), CliError> {
    if options.port_override == Some(0) {
        return Err(CliError::InvalidPort(0));
    }
    if options.adopt_running && options.replace_stale {
        return Err(CliError::Install(
            "--adopt-running and --replace-stale cannot be used together".to_string(),
        ));
    }
    if let Some(pid) = options.watch_pid
        && (pid <= 1 || pid > i32::MAX as u32)
    {
        return Err(CliError::Install(format!(
            "invalid --watch-pid {pid}: expected integer between 2 and {}",
            i32::MAX
        )));
    }

    let config_path = resolve_cli_config_path(options.config_override.as_deref())?;
    let mut config = load_config_checked(&config_path)?;
    if let Some(port) = options.port_override {
        config.proxy.port = NonZeroU16::new(port).ok_or(CliError::InvalidPort(0))?;
    }
    config.validate()?;
    crate::precheck_existing_auth_dir(&config_path)?;

    let usage_dir = config.effective_usage_dir()?;
    precheck_existing_data_dir(&usage_dir)?;
    let usage_db = usage_dir.join(companion_core::USAGE_DB_FILENAME);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let candidate = if suffix.is_empty() {
            usage_db.clone()
        } else {
            companion_core::fs_safe::append_os_suffix(&usage_db, suffix)
        };
        companion_core::fs_safe::inspect_regular_file_if_exists(&candidate, None)?;
    }
    let runtime_data_dir = resolve_runtime_data_dir(&config)?;
    if precheck_existing_data_dir(&runtime_data_dir)? {
        reject_non_regular_target(
            &runtime_data_dir.join(PROXY_PID_FILENAME),
            "proxy PID files",
        )?;
        reject_non_regular_target(
            &runtime_data_dir.join(PROXY_LOG_FILENAME),
            "proxy log files",
        )?;
        reject_non_regular_target(
            &runtime_data_dir.join(PROXY_LOG_ROTATED_FILENAME),
            "rotated proxy log files",
        )?;
    }

    let mut adopt_parent_watcher = if options.adopt_running {
        match parent_watch::AdoptParentWatcher::capture().await {
            parent_watch::StartupParentCheck::Live(watcher) => Some(watcher),
            parent_watch::StartupParentCheck::AlreadyOrphaned(reason) => {
                tracing::info!(
                    ?reason,
                    "serve --adopt-running started without a live parent/ancestor; exiting cleanly"
                );
                return Ok(());
            }
        }
    } else {
        None
    };

    if options.auto_enable_launcher {
        let auto_cfg_path = config_path.clone();
        match tokio::task::spawn_blocking(move || {
            companion_core::integration::ensure_first_run_launcher_enabled(
                &auto_cfg_path,
                &companion_core::integration::IntegrationOptions::default(),
            )
        })
        .await
        {
            Ok(Ok(outcome)) => {
                tracing::info!(?outcome, "first-run launcher auto-enable completed");
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "first-run launcher auto-enable failed; continuing proxy startup"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "first-run launcher auto-enable task panicked; continuing proxy startup"
                );
            }
        }
    }

    let sqlite_sink = Arc::new(SqliteUsageSink::new(usage_dir)?);
    if usage_db.exists()
        && let Err(err) = sqlite_sink.normalize_historical_rows()
    {
        tracing::warn!(
            error = %err,
            "failed to normalize historical usage.db rows at startup; continuing"
        );
    }
    #[cfg(feature = "dev-debug")]
    let debug_paths = {
        let paths = companion_ui::dev_debug::resolve_debug_paths(&config_path, &config)?;
        let sweep_cfg_path = paths.0.clone();
        let sweep_cache_dir = paths.1.clone();
        match tokio::task::spawn_blocking(move || -> Result<(), companion_core::CoreError> {
            let debug_cfg =
                companion_core::dev_debug::DebugConfig::load_or_default(&sweep_cfg_path)?;
            companion_core::dev_debug::cleanup_expired_now(&sweep_cache_dir, debug_cfg.ttl_secs)?;
            Ok(())
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "startup dev-debug TTL sweep failed; continuing startup"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "startup dev-debug TTL sweep task panicked; continuing startup"
                );
            }
        }
        paths
    };
    let usage_sink: Arc<dyn UsageSink> = Arc::clone(&sqlite_sink) as Arc<dyn UsageSink>;
    let auth_store: Arc<dyn AuthStore> = Arc::new(FileAuthStore::for_config_path(&config_path)?);
    let wake_detector = Arc::new(WakeDetector::new());
    companion_providers::enable_opencode_go_catalog_refresh();
    let mut codex_auth_options = codex_auth_options_from_env()?;
    codex_auth_options.wake_detector = Some(Arc::clone(&wake_detector));
    let codex_auth = Arc::new(
        CodexAuthManager::with_options(Arc::clone(&auth_store), codex_auth_options)
            .map_err(|err| CliError::Proxy(ProxyError::Provider(err)))?,
    );

    // Pre-register SIGTERM and SIGHUP before binding so host-restart signals are never missed.
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    let mut signal_shutdown_fut: std::pin::Pin<
        Box<dyn std::future::Future<Output = ()> + Send + 'static>,
    > = Box::pin(async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        #[cfg(unix)]
        let terminate = async {
            if let Some(ref mut stream) = sigterm {
                let _ = stream.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        #[cfg(unix)]
        let hangup = async {
            if let Some(ref mut stream) = sighup {
                let _ = stream.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        #[cfg(not(unix))]
        let hangup = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {
                tracing::info!("received Ctrl-C, shutting down proxy");
            }
            _ = terminate => {
                tracing::info!("received SIGTERM, shutting down proxy");
            }
            _ = hangup => {
                tracing::info!("received SIGHUP, shutting down proxy");
            }
        }
    });

    let (sidecar_shutdown_tx, mut sidecar_shutdown_rx) = tokio::sync::watch::channel(false);
    let mut sidecar_shutdown_guard = Some(SidecarShutdownGuard(sidecar_shutdown_tx));
    let upstream_catalog = Arc::new(companion_core::UpstreamModelCatalog::new());
    let openrouter_metadata_cache: OpenRouterMetadataCache = Arc::new(RwLock::new(HashMap::new()));
    let local_ollama_catalog = Arc::new(LocalOllamaCatalogCache::new(
        config.providers.ollama_local.base_url.clone(),
    ));
    if config.providers.ollama_local.enabled {
        let warm_cfg = config.providers.ollama_local.clone();
        let warm_catalog = Arc::clone(&local_ollama_catalog);
        let warm_wake = Arc::clone(&wake_detector);
        tokio::spawn(async move {
            if let Ok(provider) =
                OllamaProvider::from_local_config_with_catalog(&warm_cfg, warm_wake, warm_catalog)
            {
                let _ = provider
                    .discover_local_models(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT)
                    .await;
            }
        });
    }
    let ls_collector = crate::ls_collector::spawn_ls_collector_from_env_with_catalog(
        Arc::clone(&sqlite_sink),
        Some(Arc::clone(&upstream_catalog)),
        sidecar_shutdown_rx.clone(),
    );
    #[allow(unused_mut, unused_variables)]
    let mut sidecar_ui_handle =
        if let Some(sidecar_cfg) = crate::sidecar_ui::SidecarUiConfig::from_env() {
            match crate::sidecar_ui::bind_and_spawn_sidecar_ui_with_caches(
                config_path.clone(),
                sidecar_cfg,
                Some(Arc::clone(&auth_store)),
                Some(Arc::clone(&codex_auth)),
                ls_collector.clone(),
                Some(Arc::clone(&openrouter_metadata_cache)),
                Some(Arc::clone(&local_ollama_catalog)),
                async move {
                    let _ = sidecar_shutdown_rx.wait_for(|&stopped| stopped).await;
                },
            )
            .await
            {
                Ok((_, handle)) => Some(handle),
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to start sidecar Web UI server; continuing proxy startup"
                    );
                    None
                }
            }
        } else {
            None
        };

    #[cfg(debug_assertions)]
    let health_version_override = resolve_test_health_version_override();
    #[cfg(debug_assertions)]
    let expected_version = health_version_override
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    #[cfg(not(debug_assertions))]
    let expected_version = env!("CARGO_PKG_VERSION").to_string();

    let listen_port = config.proxy.port.get();

    // Pure adopt/supervise mode for plugin sidecars: NEVER bind `listen_port`, NEVER prebuild
    // `ProxyState`, and NEVER write `proxy.pid` / `proxy.log`. Port ownership belongs exclusively
    // to a detached `bootstrap` daemon (or manual `standalone` `agy-companion serve`).
    if options.adopt_running {
        let mut parent_watcher = adopt_parent_watcher
            .take()
            .expect("adopt_running guarantees AdoptParentWatcher");
        let probe = LoopbackProxyClient::with_default_timeouts()?;
        let startup_exe = std::env::current_exe().ok();
        let mut adopt_controller = AdoptUpgradeController::new(
            config_path.clone(),
            listen_port,
            expected_version.clone(),
            startup_exe,
        );
        adopt_controller.set_cached_ancestor_pid(parent_watcher.antigravity_ancestor_pid());
        let mut logged_adopt = false;

        loop {
            adopt_controller.reap_children();
            if let Some(reason) = parent_watcher.check_exit_on_tick().await {
                tracing::info!(
                    ?reason,
                    "parent or Antigravity ancestor exited; shutting down adopt sidecar"
                );
                shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                return Ok(());
            }

            if let Some(health) = probe.probe_healthy_companion(listen_port, None).await {
                if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                    tracing::info!(
                        ?reason,
                        "parent exited during health probe; shutting down adopt sidecar"
                    );
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle)
                        .await;
                    return Ok(());
                }
                adopt_controller.on_healthy();
                if !logged_adopt {
                    tracing::info!(
                        port = listen_port,
                        running_version = %health.version,
                        role = ?health.role,
                        "detected running agy-companion proxy; supervising in adopt mode"
                    );
                    logged_adopt = true;
                }
                if let Some(target) = adopt_controller
                    .tick_guarded(&health.version, || {
                        parent_watcher.has_parent_exited_fast().is_some()
                    })
                    .await
                {
                    #[cfg(unix)]
                    {
                        if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                            tracing::info!(
                                ?reason,
                                "parent exited before self-exec upgrade; shutting down adopt sidecar"
                            );
                            shutdown_sidecar_ui(
                                sidecar_shutdown_guard.take(),
                                &mut sidecar_ui_handle,
                            )
                            .await;
                            return Ok(());
                        }
                        match target.reason {
                            SelfExecReason::VersionUpgrade => {
                                tracing::info!(
                                    running_version = %expected_version,
                                    active_version = %health.version,
                                    target_exe = %target.exe.display(),
                                    "bootstrap converged to upgraded version; self-execing upgraded sidecar binary"
                                );
                            }
                            SelfExecReason::BinaryRebuilt => {
                                tracing::info!(
                                    running_version = %expected_version,
                                    active_version = %health.version,
                                    target_exe = %target.exe.display(),
                                    "detected rebuilt sidecar binary; self-execing updated sidecar binary"
                                );
                            }
                        }
                        shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle)
                            .await;
                        let err = exec_self_upgrade(&target.exe);
                        tracing::warn!(
                            error = %err,
                            target_exe = %target.exe.display(),
                            "self-exec of upgraded sidecar binary failed"
                        );
                        return Err(CliError::Io(err));
                    }
                    #[cfg(not(unix))]
                    let _ = target;
                }
            } else {
                logged_adopt = false;
                if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                    tracing::info!(
                        ?reason,
                        "parent exited before bootstrap recovery; shutting down adopt sidecar"
                    );
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle)
                        .await;
                    return Ok(());
                }
                adopt_controller
                    .recover_unreachable_guarded(|| {
                        parent_watcher.has_parent_exited_fast().is_some()
                    })
                    .await;
            }

            if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                tracing::info!(
                    ?reason,
                    "parent exited during adopt iteration; shutting down adopt sidecar"
                );
                shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                return Ok(());
            }

            tokio::select! {
                _ = &mut signal_shutdown_fut => {
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                    return Ok(());
                }
                reason = parent_watcher.wait_for_parent_exit() => {
                    tracing::info!(
                        ?reason,
                        "parent process exited; shutting down adopt sidecar"
                    );
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                    return Ok(());
                }
                _ = tokio::time::sleep(ADOPT_RUNNING_POLL_INTERVAL) => {}
            }
        }
    }

    let proxy_role = resolve_proxy_role(&options);
    openrouter_quota::seed_metadata_cache_if_db_exists(
        sqlite_sink.usage_dir().to_path_buf(),
        Arc::clone(&openrouter_metadata_cache),
    )
    .await;
    let openrouter_metadata_loader =
        openrouter_quota::build_mtime_gated_metadata_loader(sqlite_sink.usage_dir().to_path_buf());
    let bind_config = config.clone();
    let (quota_tx, quota_rx) = tokio::sync::mpsc::channel(codex_quota::QUEUE_CAPACITY);
    let mut pending_quota_tx = Some(quota_tx);
    let (openrouter_tx, openrouter_rx) =
        tokio::sync::mpsc::channel(openrouter_quota::QUEUE_CAPACITY);
    let mut pending_openrouter_tx = Some(openrouter_tx);

    // Pre-initialize ProxyState only for `--replace-stale` before SIGTERM so TLS roots and
    // HTTP clients are warm before the old daemon drops its listener (~10-20ms handoff) and
    // stale stats can transfer pre-bind. Otherwise defer ProxyState until after bind succeeds.
    let mut prebuilt_state = if options.replace_stale {
        Some(build_serve_proxy_state(
            config.clone(),
            Arc::clone(&usage_sink),
            config_path.clone(),
            Arc::clone(&auth_store),
            proxy_role,
            Arc::clone(&upstream_catalog),
            pending_quota_tx
                .take()
                .expect("quota_tx must be available for replace_stale prebuild"),
            pending_openrouter_tx
                .take()
                .expect("openrouter_tx must be available for replace_stale prebuild"),
            Arc::clone(&openrouter_metadata_cache),
            Arc::clone(&openrouter_metadata_loader),
            Arc::clone(&local_ollama_catalog),
            Arc::clone(&codex_auth),
            Arc::clone(&wake_detector),
            #[cfg(feature = "dev-debug")]
            debug_paths.clone(),
            #[cfg(debug_assertions)]
            health_version_override.clone(),
        )?)
    } else {
        None
    };

    let probe_client = if options.replace_stale {
        Some(LoopbackProxyClient::with_default_timeouts()?)
    } else {
        None
    };
    let initial_watched_identity = match options.watch_pid {
        Some(pid) => {
            tokio::task::spawn_blocking(move || crate::process::snapshot_watched_process(pid))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let listen_addr = companion_proxy::loopback_socket_addr(&bind_config)?;

    // Declare `pid_guard` BEFORE `port_startup_lock` so reverse drop order releases
    // `proxy.<port>.lock` before `ProxyPidGuard::drop` acquires it on unwind/early return.
    let mut pid_guard: Option<ProxyPidGuard> = None;
    let port_startup_lock = match acquire_port_startup_lock(
        &runtime_data_dir,
        listen_port,
        listen_addr,
        probe_client.as_ref(),
        &expected_version,
        &mut signal_shutdown_fut,
    )
    .await?
    {
        StartupLockOutcome::Acquired(guard) => guard,
        StartupLockOutcome::ExitClean => return Ok(()),
    };

    let listener = 'bind_block: {
        match companion_proxy::bind_loopback_listener(&bind_config).await {
            Ok(listener) => break 'bind_block listener,
            Err(ProxyError::Bind { addr, source })
                if options.replace_stale && source.kind() == ErrorKind::AddrInUse =>
            {
                let probe = probe_client
                    .as_ref()
                    .expect("replace_stale guarantees LoopbackProxyClient");
                match probe_stale_companion_health(
                    probe,
                    listen_port,
                    &mut signal_shutdown_fut,
                    REPLACE_STALE_HEALTH_RETRY_TIMEOUT,
                    REPLACE_STALE_HEALTH_PER_PROBE_TIMEOUT,
                    REPLACE_STALE_HEALTH_RETRY_INTERVAL,
                )
                .await
                {
                    ReplaceStaleHealthProbe::Companion(health)
                        if health.version == expected_version =>
                    {
                        tracing::info!(
                            addr = %addr,
                            version = %health.version,
                            "matching-version agy-companion proxy already occupies port; exiting cleanly"
                        );
                        return Ok(());
                    }
                    ReplaceStaleHealthProbe::Companion(stale_health) => {
                        if let Ok(stale_stats) = probe
                            .probe_stats(listen_port, Some(REPLACE_STALE_PROBE_TIMEOUT))
                            .await
                            && let Some(ts) = stale_stats.cloudcode.last_catalog_refresh_at_ms
                            && let Some(ref prebuilt) = prebuilt_state
                        {
                            prebuilt.stats().record_catalog_refresh(
                                ts,
                                stale_stats
                                    .cloudcode
                                    .last_catalog_included_proxy_models
                                    .unwrap_or(false),
                            );
                        }

                        let pid_path = runtime_data_dir.join(PROXY_PID_FILENAME);
                        let pid_info = match read_proxy_pid(&pid_path) {
                            Ok(Some(info)) if info.port == listen_port => info,
                            Ok(Some(info)) => {
                                tracing::warn!(
                                    pid = info.pid,
                                    pid_port = info.port,
                                    listen_port,
                                    "refusing --replace-stale signal: proxy.pid port does not match target listen port"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                            Ok(None) => {
                                tracing::warn!(
                                    path = %pid_path.display(),
                                    "refusing --replace-stale signal: proxy.pid is missing"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    path = %pid_path.display(),
                                    "refusing --replace-stale signal: failed to read proxy.pid"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                        };

                        let target_pid = pid_info.pid;
                        match tokio::task::spawn_blocking(move || {
                            crate::process::signal_verified_companion_graceful_stop(&pid_info)
                        })
                        .await
                        {
                            Ok(Ok(GracefulStopOutcome::Signaled)) => {
                                tracing::info!(
                                    stale_pid = target_pid,
                                    stale_version = %stale_health.version,
                                    expected_version = %expected_version,
                                    "signaled stale agy-companion proxy for graceful handoff"
                                );
                            }
                            Ok(Ok(GracefulStopOutcome::AlreadyDead)) => {
                                tracing::debug!(
                                    stale_pid = target_pid,
                                    "stale agy-companion proxy already exited before signal"
                                );
                            }
                            Ok(Ok(GracefulStopOutcome::UnrelatedProcess { reason })) => {
                                tracing::warn!(
                                    pid = target_pid,
                                    reason = %reason,
                                    "refusing --replace-stale signal: PID verification rejected target"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                            Ok(Err(err)) => {
                                tracing::warn!(
                                    error = %err,
                                    pid = target_pid,
                                    "failed to signal stale agy-companion proxy"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    pid = target_pid,
                                    "blocking graceful stop task panicked"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                        }

                        let deadline = Instant::now() + REPLACE_STALE_BIND_TIMEOUT;
                        loop {
                            match companion_proxy::bind_loopback_listener(&bind_config).await {
                                Ok(listener) => break 'bind_block listener,
                                Err(ProxyError::Bind {
                                    source: retry_source,
                                    ..
                                }) if retry_source.kind() == ErrorKind::AddrInUse => {
                                    if Instant::now() >= deadline {
                                        return Err(CliError::Proxy(ProxyError::Bind {
                                            addr,
                                            source,
                                        }));
                                    }
                                    tokio::select! {
                                        _ = &mut signal_shutdown_fut => {
                                            return Ok(());
                                        }
                                        _ = tokio::time::sleep(REPLACE_STALE_BIND_POLL_INTERVAL) => {}
                                    }
                                }
                                Err(err) => return Err(CliError::Proxy(err)),
                            }
                        }
                    }
                    ReplaceStaleHealthProbe::NotCompanion => {
                        tracing::warn!(
                            addr = %addr,
                            "refusing --replace-stale signal: port occupant did not answer companion /health"
                        );
                        return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                    }
                    ReplaceStaleHealthProbe::Shutdown => {
                        return Ok(());
                    }
                }
            }
            Err(err) => return Err(CliError::Proxy(err)),
        }
    };

    let bound_addr = listener.local_addr().map_err(ProxyError::Serve)?;
    let state = match prebuilt_state.take() {
        Some(state) => state,
        None => build_serve_proxy_state(
            config,
            usage_sink,
            config_path,
            auth_store,
            proxy_role,
            upstream_catalog,
            pending_quota_tx
                .take()
                .expect("quota_tx must be available for post-bind ProxyState"),
            pending_openrouter_tx
                .take()
                .expect("openrouter_tx must be available for post-bind ProxyState"),
            openrouter_metadata_cache,
            openrouter_metadata_loader,
            local_ollama_catalog,
            codex_auth,
            wake_detector,
            #[cfg(feature = "dev-debug")]
            debug_paths,
            #[cfg(debug_assertions)]
            health_version_override,
        )?,
    };
    let log_writer = RotatingFileWriter::open(
        runtime_data_dir.join(PROXY_LOG_FILENAME),
        MAX_PROXY_LOG_BYTES,
    )?;
    let _log_guard = options
        .log_target
        .as_ref()
        .map(|target| target.attach(log_writer));
    pid_guard.replace(write_proxy_pid(
        &runtime_data_dir.join(PROXY_PID_FILENAME),
        &ProxyPidInfo::for_current_process_with_version(
            bound_addr.port(),
            expected_version.clone(),
        ),
    )?);

    tracing::info!(
        addr = %bound_addr,
        version = %expected_version,
        role = proxy_role,
        watch_pid = ?options.watch_pid,
        "agy-companion proxy listening"
    );

    let idle_timeout = options
        .idle_shutdown_secs
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs);

    let idle_state = state.clone();
    let watch_state = state.clone();
    let watched_pid_opt = options.watch_pid;
    let graceful_shutdown = async move {
        let idle_fut = async move {
            match idle_timeout {
                None => std::future::pending::<()>().await,
                Some(timeout) => {
                    let poll_interval =
                        (timeout / 40).clamp(Duration::from_millis(25), Duration::from_secs(1));
                    loop {
                        if idle_state.in_flight_requests() == 0
                            && idle_state.idle_duration() >= timeout
                        {
                            tracing::info!(
                                idle_secs = timeout.as_secs(),
                                "proxy idle timeout reached with zero in-flight requests; shutting down"
                            );
                            return;
                        }
                        tokio::time::sleep(poll_interval).await;
                    }
                }
            }
        };

        let watch_fut = async move {
            let Some(watched_pid) = watched_pid_opt else {
                std::future::pending::<()>().await;
                return;
            };
            if let Some(identity) = initial_watched_identity {
                loop {
                    tokio::time::sleep(WATCH_PID_POLL_INTERVAL).await;
                    let id_clone = identity.clone();
                    let alive = tokio::task::spawn_blocking(move || {
                        crate::process::is_watched_process_alive(&id_clone)
                    })
                    .await
                    .unwrap_or(false);
                    if !alive {
                        break;
                    }
                }
            }
            while watch_state.in_flight_requests() > 0 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            tracing::info!(
                watch_pid = watched_pid,
                "watched parent PID exited and in-flight requests drained; shutting down proxy"
            );
        };

        tokio::select! {
            _ = signal_shutdown_fut => {}
            _ = idle_fut => {}
            _ = watch_fut => {}
        }
    };

    // Reserve cache ordering while we own the listener, before any responses can arrive.
    let quota_writer =
        codex_quota::start_writer(sqlite_sink.usage_dir().to_path_buf(), quota_rx).await;
    let mut openrouter_writer =
        openrouter_quota::start_writer(sqlite_sink.usage_dir().to_path_buf(), openrouter_rx);
    #[cfg(feature = "dev-debug")]
    state.start_debug_background_tasks();
    #[cfg(feature = "dev-debug")]
    let debug_state = state.clone();
    drop(port_startup_lock);
    let proxy_result = companion_proxy::serve_on_listener(listener, state, graceful_shutdown).await;
    drop(pid_guard);
    drop(sidecar_shutdown_guard.take());
    #[cfg(feature = "dev-debug")]
    debug_state.shutdown_debug(Duration::from_secs(2)).await;
    if let Some(mut writer) = quota_writer
        && tokio::time::timeout(codex_quota::DRAIN_TIMEOUT, &mut writer)
            .await
            .is_err()
    {
        writer.abort();
    }
    if tokio::time::timeout(openrouter_quota::DRAIN_TIMEOUT, &mut openrouter_writer)
        .await
        .is_err()
    {
        openrouter_writer.abort();
    }
    proxy_result?;
    shutdown_sidecar_ui(None, &mut sidecar_ui_handle).await;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_proxy_role_never_returns_sidecar() {
        assert_eq!(resolve_proxy_role(&ServeOptions::default()), "standalone");
        assert_eq!(
            resolve_proxy_role(&ServeOptions {
                adopt_running: true,
                ..Default::default()
            }),
            "standalone"
        );
        assert_eq!(
            resolve_proxy_role(&ServeOptions {
                idle_shutdown_secs: Some(1800),
                ..Default::default()
            }),
            "bootstrap"
        );
        assert_eq!(
            resolve_proxy_role(&ServeOptions {
                watch_pid: Some(42),
                ..Default::default()
            }),
            "bootstrap"
        );
        assert_eq!(
            resolve_proxy_role(&ServeOptions {
                replace_stale: true,
                ..Default::default()
            }),
            "bootstrap"
        );
    }

    #[test]
    fn adopt_recovery_backoff_is_immediate_then_bounded_exponential_and_resets_on_healthy() {
        let t0 = Instant::now();
        let mut backoff = AdoptRecoveryBackoff::default();

        assert!(backoff.is_ready(t0));
        assert_eq!(backoff.current_cooldown(), Duration::ZERO);

        backoff.record_attempt(t0);
        assert_eq!(backoff.current_cooldown(), Duration::from_secs(2));
        assert!(!backoff.is_ready(t0 + Duration::from_millis(1999)));
        assert!(backoff.is_ready(t0 + Duration::from_secs(2)));

        let t1 = t0 + Duration::from_secs(2);
        backoff.record_attempt(t1);
        assert_eq!(backoff.current_cooldown(), Duration::from_secs(4));
        assert!(!backoff.is_ready(t1 + Duration::from_secs(3)));
        assert!(backoff.is_ready(t1 + Duration::from_secs(4)));

        let t2 = t1 + Duration::from_secs(4);
        backoff.record_attempt(t2);
        assert_eq!(backoff.current_cooldown(), Duration::from_secs(8));

        let t3 = t2 + Duration::from_secs(8);
        backoff.record_attempt(t3);
        assert_eq!(backoff.current_cooldown(), Duration::from_secs(16));

        let t4 = t3 + Duration::from_secs(16);
        backoff.record_attempt(t4);
        assert_eq!(backoff.current_cooldown(), Duration::from_secs(30));

        // Further consecutive failures stay capped at ADOPT_RECOVERY_MAX_BACKOFF (30s).
        let t5 = t4 + Duration::from_secs(30);
        backoff.record_attempt(t5);
        assert_eq!(backoff.current_cooldown(), Duration::from_secs(30));

        // Healthy /health resets backoff so future crashes recover immediately.
        backoff.reset();
        assert_eq!(backoff.current_cooldown(), Duration::ZERO);
        assert!(backoff.is_ready(t5));
    }

    #[tokio::test]
    async fn acquire_port_startup_lock_cancels_cleanly_on_shutdown_signal() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let port = 4141;
        let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
        let _held_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
            .expect("acquire")
            .expect("lock held");

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let mut shutdown_fut = Box::pin(async move {
            let _ = rx.await;
        });

        let trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let _ = tx.send(());
        });

        let started = Instant::now();
        let outcome = acquire_port_startup_lock_with_timeout(
            temp.path(),
            port,
            addr,
            None,
            "0.1.0",
            &mut shutdown_fut,
            Duration::from_secs(2),
            Duration::from_millis(10),
            Duration::from_millis(100),
        )
        .await
        .expect("shutdown cancellation must exit cleanly");
        let _ = trigger.await;

        assert!(matches!(outcome, StartupLockOutcome::ExitClean));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "cancellation must wake promptly: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn acquire_port_startup_lock_times_out_with_bind_timed_out() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let port = 4141;
        let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
        let _held_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
            .expect("acquire")
            .expect("lock held");

        let mut shutdown_fut = Box::pin(std::future::pending::<()>());
        let err = acquire_port_startup_lock_with_timeout(
            temp.path(),
            port,
            addr,
            None,
            "0.1.0",
            &mut shutdown_fut,
            Duration::from_millis(80),
            Duration::from_millis(10),
            Duration::from_millis(100),
        )
        .await
        .err()
        .expect("held lock must time out");

        match err {
            CliError::Proxy(ProxyError::Bind {
                addr: err_addr,
                source,
            }) => {
                assert_eq!(err_addr, addr);
                assert_eq!(source.kind(), ErrorKind::TimedOut);
            }
            other => panic!("expected ProxyError::Bind TimedOut, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn acquire_port_startup_lock_replace_stale_timeout_exits_cleanly_only_on_matching_version()
     {
        use std::sync::atomic::{AtomicBool, Ordering};

        use axum::routing::get;

        let match_version = Arc::new(AtomicBool::new(true));
        let match_flag = Arc::clone(&match_version);
        let router = axum::Router::new().route(
            "/health",
            get(move || {
                let is_match = match_flag.load(Ordering::SeqCst);
                async move {
                    let ver = if is_match { "1.2.3" } else { "0.0.1-stale" };
                    axum::Json(companion_core::HealthResponse::ok(ver))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        tokio::task::yield_now().await;

        let temp = tempfile::TempDir::new().expect("tempdir");
        let _held_guard = PortStartupLockGuard::try_acquire(temp.path(), port)
            .expect("acquire")
            .expect("lock held");
        let probe = LoopbackProxyClient::with_default_timeouts().expect("probe");
        let mut shutdown_fut = Box::pin(std::future::pending::<()>());

        // 1. Matching version on /health after timeout -> ExitClean.
        let outcome = acquire_port_startup_lock_with_timeout(
            temp.path(),
            port,
            addr,
            Some(&probe),
            "1.2.3",
            &mut shutdown_fut,
            Duration::from_millis(80),
            Duration::from_millis(10),
            Duration::from_millis(1000),
        )
        .await
        .expect("matching version must exit cleanly");
        assert!(matches!(outcome, StartupLockOutcome::ExitClean));

        // 2. Stale/mismatched version on /health after timeout -> fail closed TimedOut.
        match_version.store(false, Ordering::SeqCst);
        let err = acquire_port_startup_lock_with_timeout(
            temp.path(),
            port,
            addr,
            Some(&probe),
            "1.2.3",
            &mut shutdown_fut,
            Duration::from_millis(80),
            Duration::from_millis(10),
            Duration::from_millis(1000),
        )
        .await
        .err()
        .expect("mismatched version on timeout must fail closed");
        handle.abort();

        assert!(matches!(
            err,
            CliError::Proxy(ProxyError::Bind { addr: err_addr, source })
                if err_addr == addr && source.kind() == ErrorKind::TimedOut
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn probe_stale_companion_health_retries_only_transient_timeout_or_connect() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::routing::get;

        // 1. Slow first /health (Timeout) followed by healthy stale response -> retries and succeeds.
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let retry_router = axum::Router::new().route(
            "/health",
            get(move || {
                let n = hits_clone.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n == 1 {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    axum::Json(companion_core::HealthResponse::ok("0.0.1-stale"))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind retry server");
        let port = listener.local_addr().expect("addr").port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, retry_router).await;
        });
        tokio::task::yield_now().await;

        let probe = LoopbackProxyClient::with_default_timeouts().expect("probe");
        let mut shutdown_fut = Box::pin(std::future::pending::<()>());
        let outcome = probe_stale_companion_health(
            &probe,
            port,
            &mut shutdown_fut,
            Duration::from_millis(1_200),
            Duration::from_millis(80),
            Duration::from_millis(15),
        )
        .await;
        handle.abort();

        match outcome {
            ReplaceStaleHealthProbe::Companion(health) => {
                assert_eq!(health.version, "0.0.1-stale");
            }
            ReplaceStaleHealthProbe::NotCompanion => panic!("expected Companion after retry"),
            ReplaceStaleHealthProbe::Shutdown => panic!("unexpected Shutdown"),
        }
        assert!(
            hits.load(Ordering::SeqCst) >= 2,
            "expected at least 2 probes after transient timeout"
        );

        // 2. Non-transient responses fail closed immediately (single probe, no retry loop).
        for case in ["404", "302", "invalid_json", "degraded", "proto_zero"] {
            let case_hits = Arc::new(AtomicUsize::new(0));
            let case_hits_clone = Arc::clone(&case_hits);
            let router = axum::Router::new().route(
                "/health",
                get(move || {
                    case_hits_clone.fetch_add(1, Ordering::SeqCst);
                    async move {
                        match case {
                            "404" => StatusCode::NOT_FOUND.into_response(),
                            "302" => (
                                StatusCode::FOUND,
                                [(axum::http::header::LOCATION, "http://127.0.0.1/other")],
                            )
                                .into_response(),
                            "invalid_json" => (StatusCode::OK, "not-json").into_response(),
                            "degraded" => {
                                let mut h = companion_core::HealthResponse::ok("0.0.1-stale");
                                h.status = "degraded".to_string();
                                axum::Json(h).into_response()
                            }
                            "proto_zero" => {
                                let mut h = companion_core::HealthResponse::ok("0.0.1-stale");
                                h.protocol_version = 0;
                                axum::Json(h).into_response()
                            }
                            _ => unreachable!(),
                        }
                    }
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind fail-closed server");
            let port = listener.local_addr().expect("addr").port();
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            });
            tokio::task::yield_now().await;

            let started = Instant::now();
            let outcome = probe_stale_companion_health(
                &probe,
                port,
                &mut shutdown_fut,
                Duration::from_millis(1_500),
                Duration::from_millis(750),
                Duration::from_millis(25),
            )
            .await;
            handle.abort();

            assert!(
                matches!(outcome, ReplaceStaleHealthProbe::NotCompanion),
                "case {case} must fail closed as NotCompanion"
            );
            assert_eq!(
                case_hits.load(Ordering::SeqCst),
                1,
                "case {case} must not retry after non-transient response"
            );
            assert!(
                started.elapsed() < Duration::from_millis(200),
                "case {case} took {:?}, expected immediate fail-closed",
                started.elapsed()
            );
        }

        // 3. Connect error retries and exits promptly on shutdown signal.
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind closed");
        let closed_port = closed_listener.local_addr().expect("addr").port();
        drop(closed_listener);

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let mut cancel_fut = Box::pin(async move {
            let _ = rx.await;
        });
        let trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = tx.send(());
        });
        let outcome = probe_stale_companion_health(
            &probe,
            closed_port,
            &mut cancel_fut,
            Duration::from_millis(1_500),
            Duration::from_millis(750),
            Duration::from_millis(50),
        )
        .await;
        let _ = trigger.await;
        assert!(matches!(outcome, ReplaceStaleHealthProbe::Shutdown));
    }
}
