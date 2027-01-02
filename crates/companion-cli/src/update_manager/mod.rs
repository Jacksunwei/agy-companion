mod fetcher;
mod runner;
mod scheduler;
#[cfg(test)]
mod tests;
mod upgrade;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use companion_core::fs_safe::{self, FileStamp, FsError};
use companion_core::{
    CheckBackoffKind, CheckTrigger, Clock, Config, CoreError,
    DEFAULT_CLOCK_SKEW_TOLERANCE as CORE_CLOCK_SKEW_TOLERANCE, DEFAULT_HEARTBEAT_INTERVAL,
    INSTALL_CHANNEL_ENV_VAR, InstallChannel, JitterMode, SchedulerConfig, SemVer, SystemClock,
    UpdateScheduler, UpdateState, UpdateStateLock, UpgradeOutcome,
    extract_install_channel_best_effort, infer_runtime_install_channel, load_update_state,
    merge_update_state, sanitize_check_error, save_update_state, update_state_path,
    validate_upstream_url,
};
use companion_ui::{UpdateLifecycleState, UpdateStatusSnapshot};

pub use fetcher::{
    FetchVersionError, FetchVersionFuture, FetchVersionOutcome, GITHUB_RELEASE_TAG_PREFIX,
    GITHUB_RELEASES_LATEST_API_URL, GITHUB_RELEASES_LATEST_WEB_URL, HttpVersionFetcher,
    MAX_GITHUB_RESPONSE_BYTES, MAX_NPM_RESPONSE_BYTES, MAX_PYPI_RESPONSE_BYTES,
    NPM_REGISTRY_LATEST_URL, PYPI_SIMPLE_JSON_URL, VersionFetcher, parse_github_redirect_location,
    parse_github_release_version, parse_npm_version, parse_pypi_version, parse_registry_version,
    validate_update_endpoint_url,
};
pub use runner::{
    build_child_path, build_upgrade_command, resolve_upgrade_executable,
    resolve_upgrade_executable_with_env, resolve_upgrade_plan, resolve_upgrade_plan_with_env,
};
pub use upgrade::{
    MAX_UPGRADE_LOCK_BYTES, UPGRADE_LOCK_FILENAME, UPGRADE_LOG_FILENAME, UpgradeLockInfo,
};

use fetcher::is_loopback_http_url;
use runner::compute_can_one_click;
use scheduler::TRIGGER_NONE;
use upgrade::reconcile_startup_upgrade;

pub const NO_UPDATE_CHECK_ENV: &str = "AGY_COMPANION_NO_UPDATE_CHECK";

#[cfg(debug_assertions)]
pub const TEST_NPM_REGISTRY_URL_ENV: &str = "AGY_COMPANION_TEST_NPM_REGISTRY_URL";
#[cfg(debug_assertions)]
pub const TEST_PYPI_REGISTRY_URL_ENV: &str = "AGY_COMPANION_TEST_PYPI_REGISTRY_URL";
#[cfg(debug_assertions)]
pub const TEST_GITHUB_API_URL_ENV: &str = "AGY_COMPANION_TEST_GITHUB_API_URL";
#[cfg(debug_assertions)]
pub const TEST_GITHUB_WEB_URL_ENV: &str = "AGY_COMPANION_TEST_GITHUB_WEB_URL";

pub const DEFAULT_STARTUP_DELAY: Duration = Duration::from_secs(5);
pub const HEARTBEAT_INTERVAL: Duration = DEFAULT_HEARTBEAT_INTERVAL;
pub const DEFAULT_CHECK_TTL: Duration = companion_core::DEFAULT_CHECK_TTL;
pub const DEFAULT_CLOCK_SKEW_TOLERANCE: Duration = CORE_CLOCK_SKEW_TOLERANCE;
pub const DEFAULT_MANUAL_COOLDOWN: Duration = companion_core::DEFAULT_MANUAL_COOLDOWN;
pub const DEFAULT_UPGRADE_TIMEOUT: Duration = Duration::from_secs(180);
pub const UPGRADE_HARD_WALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub const WINDOW_B_RECONCILE_INTERVAL: Duration = Duration::from_secs(2);
pub const UI_ACTIVITY_STAMP_THROTTLE: Duration = Duration::from_secs(2);

pub const MAX_SANITIZED_ERROR_CHARS: usize = companion_core::MAX_CHECK_ERROR_CHARS;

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
    #[cfg(test)]
    trigger_done_tx: tokio::sync::watch::Sender<u64>,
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

        let reconciled_upgraded =
            reconcile_startup_upgrade(&mut state, &options, &state_path, wall_now_ms);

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
            #[cfg(test)]
            trigger_done_tx: tokio::sync::watch::channel(0u64).0,
        })
    }

    #[cfg(test)]
    pub(super) fn subscribe_trigger_done(&self) -> tokio::sync::watch::Receiver<u64> {
        self.trigger_done_tx.subscribe()
    }

    #[cfg(test)]
    pub(super) fn notify_trigger_done(&self) {
        self.trigger_done_tx.send_modify(|seq| {
            *seq = seq.wrapping_add(1);
        });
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
