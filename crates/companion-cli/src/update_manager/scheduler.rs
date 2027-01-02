use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use companion_core::{
    CheckTrigger, InstallChannel, SchedulerAction, UpdateCheckLock, UpgradeOutcome,
    conditional_etag_for_channel,
};
use companion_ui::UpdateStatusSnapshot;

use super::fetcher::FetchVersionOutcome;
use super::{UpdateManager, sanitize_error_message, version_is_newer};

pub(super) const TRIGGER_NONE: u8 = 0;
const TRIGGER_UI_ACTIVITY: u8 = 1;
const TRIGGER_HEARTBEAT: u8 = 2;
const TRIGGER_STARTUP: u8 = 3;
const TRIGGER_CONFIG_REENABLED: u8 = 4;
const TRIGGER_UI_WAKE: u8 = 5;
const TRIGGER_UI_ONLINE: u8 = 6;

fn trigger_to_priority(trigger: CheckTrigger) -> u8 {
    match trigger {
        CheckTrigger::UiActivity => TRIGGER_UI_ACTIVITY,
        CheckTrigger::Heartbeat | CheckTrigger::ScheduledTimer => TRIGGER_HEARTBEAT,
        CheckTrigger::Startup => TRIGGER_STARTUP,
        CheckTrigger::ConfigReenabled => TRIGGER_CONFIG_REENABLED,
        CheckTrigger::UiWake => TRIGGER_UI_WAKE,
        CheckTrigger::UiOnline => TRIGGER_UI_ONLINE,
        CheckTrigger::Manual => TRIGGER_NONE,
    }
}

fn priority_to_trigger(priority: u8) -> Option<CheckTrigger> {
    match priority {
        TRIGGER_UI_ACTIVITY => Some(CheckTrigger::UiActivity),
        TRIGGER_HEARTBEAT => Some(CheckTrigger::Heartbeat),
        TRIGGER_STARTUP => Some(CheckTrigger::Startup),
        TRIGGER_CONFIG_REENABLED => Some(CheckTrigger::ConfigReenabled),
        TRIGGER_UI_WAKE => Some(CheckTrigger::UiWake),
        TRIGGER_UI_ONLINE => Some(CheckTrigger::UiOnline),
        _ => None,
    }
}

struct CheckingGuard<'a>(&'a AtomicBool);

impl Drop for CheckingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
struct TriggerDoneGuard<'a>(&'a UpdateManager);

#[cfg(test)]
impl Drop for TriggerDoneGuard<'_> {
    fn drop(&mut self) {
        self.0.notify_trigger_done();
    }
}

impl UpdateManager {
    /// Non-blocking, lock-free O(1) wakeup signal for the background scheduler loop.
    pub fn nudge_if_due(&self, trigger: CheckTrigger) {
        if self.auto_check_disabled_by_env() {
            return;
        }
        let prio = trigger_to_priority(trigger);
        if prio != TRIGGER_NONE {
            self.pending_trigger.fetch_max(prio, Ordering::AcqRel);
            self.nudge_notify.notify_one();
        }
    }

    fn take_pending_trigger(&self) -> Option<CheckTrigger> {
        let raw = self.pending_trigger.swap(TRIGGER_NONE, Ordering::AcqRel);
        priority_to_trigger(raw)
    }

    /// Evaluates one trigger against `UpdateScheduler`.
    ///
    /// **CRITICAL:** `check_mutex` is NEVER held while waiting on wake-grace or transient
    /// retry timers — this method returns immediately when `SchedulerAction::Wait` is chosen
    /// so `spawn_background_loop`'s `tokio::select!` owns the sleep and manual checks can
    /// preempt without blocking.
    async fn drive_trigger(&self, trigger: CheckTrigger) {
        #[cfg(test)]
        let _trigger_done_guard = TriggerDoneGuard(self);

        if self.auto_check_disabled_by_env() {
            return;
        }

        self.reload_state_from_disk_if_changed(trigger == CheckTrigger::UiActivity)
            .await;

        if !self.auto_check_enabled_for_config(None) {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.scheduler.cancel_pending_timers();
            return;
        }

        let wall_now_ms = self.clock.wall_now_ms();
        let mono_now = self.clock.mono_now();

        let action = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let inner = &mut *guard;
            if inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading)
            {
                return;
            }
            let action = inner
                .scheduler
                .evaluate(trigger, &mut inner.state, wall_now_ms, mono_now);
            let obs = inner.scheduler.last_observation();
            if obs.is_sleep_wake() {
                tracing::info!(
                    observation = ?obs,
                    action = ?action,
                    "detected sleep/wake jump while evaluating update check"
                );
            }
            action
        };

        let SchedulerAction::RunCheck { is_manual: false } = action else {
            return;
        };

        let _check_guard = self.check_mutex.lock().await;
        if self.auto_check_disabled_by_env() || !self.auto_check_enabled_for_config(None) {
            return;
        }

        // Strict lock order: acquire `UpdateCheckLock` FIRST (non-blocking) before any
        // `UpdateStateLock` acquisition or HTTP fetch.
        let runtime_dir = self.options.runtime_data_dir.clone();
        let cross_lock = match tokio::task::spawn_blocking(move || {
            UpdateCheckLock::try_acquire(&runtime_dir)
        })
        .await
        {
            Ok(Ok(Some(lock))) => lock,
            Ok(Ok(None)) => {
                tracing::debug!(
                    "sibling companion process holds update-check.lock; skipping duplicate check"
                );
                return;
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %sanitize_error_message(&err.to_string()),
                    "failed acquiring update-check.lock; skipping automatic update check"
                );
                return;
            }
            Err(_) => return,
        };

        // Reload-before-check: if a sibling window just wrote a fresh check while we raced
        // for the lock, adopt its disk state and make 0 HTTP calls.
        self.reload_state_from_disk_if_changed(false).await;
        let still_due = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now_ms = self.clock.wall_now_ms();
            let upgrading = inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading);
            !upgrading
                && inner.scheduler.is_due(&inner.state, now_ms)
                && !inner.scheduler.is_in_backoff(&inner.state, now_ms)
        };
        if !still_due {
            drop(cross_lock);
            return;
        }

        self.execute_fetch_and_commit(false).await;
        drop(cross_lock);
    }

    pub async fn check_if_due(&self) {
        self.drive_trigger(CheckTrigger::Heartbeat).await;
    }

    /// Manual user-initiated check (`POST /_api/check_update`).
    ///
    /// Remains enabled when `config.check_for_updates == Some(false)` (only blocked by
    /// `AGY_COMPANION_NO_UPDATE_CHECK` / `CI`), bypasses `UpdateCheckLock`, preempts any
    /// pending wake-grace or transient retry wait immediately, and honors manual cooldown.
    pub async fn check_update_manual(&self) -> UpdateStatusSnapshot {
        if self.auto_check_disabled_by_env() {
            return self.get_status();
        }

        let _check_guard = self.check_mutex.lock().await;
        self.reload_state_from_disk_if_changed(false).await;

        let wall_now_ms = self.clock.wall_now_ms();
        let mono_now = self.clock.mono_now();

        let config_auto = self
            .cached_config_auto_check_enabled
            .load(Ordering::Acquire);
        let action = {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let inner = &mut *guard;
            if inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading)
            {
                inner.last_manual_cooldown_remaining_secs = None;
                return self.build_snapshot_from_inner(inner, false, config_auto, None);
            }
            let action = inner.scheduler.evaluate(
                CheckTrigger::Manual,
                &mut inner.state,
                wall_now_ms,
                mono_now,
            );
            match action {
                SchedulerAction::ManualCooldown { remaining_secs } => {
                    inner.last_manual_cooldown_remaining_secs = Some(remaining_secs);
                    return self.build_snapshot_from_inner(
                        inner,
                        false,
                        config_auto,
                        Some(remaining_secs),
                    );
                }
                SchedulerAction::RunCheck { is_manual: true } => {
                    inner.last_manual_cooldown_remaining_secs = None;
                    action
                }
                _ => return self.build_snapshot_from_inner(inner, false, config_auto, None),
            }
        };
        debug_assert!(matches!(
            action,
            SchedulerAction::RunCheck { is_manual: true }
        ));

        // Wake the background loop so any cancelled wake-grace/retry sleep drops immediately.
        self.nudge_notify.notify_one();

        self.execute_fetch_and_commit(true).await;
        self.get_status()
    }

    async fn execute_fetch_and_commit(&self, is_manual: bool) {
        let channel = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.state.install_channel
        };
        let check_channel = self.effective_check_channel(channel);
        let if_none_match = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            conditional_etag_for_channel(&inner.state, check_channel).map(str::to_string)
        };

        self.checking.store(true, Ordering::Release);
        let _checking_guard = CheckingGuard(&self.checking);

        let fetch_wall_ms = self.clock.wall_now_ms();
        let fetch_result = self
            .fetcher
            .fetch_latest(check_channel, if_none_match.as_deref(), fetch_wall_ms)
            .await;

        let wall_now_ms = self.clock.wall_now_ms();
        let mono_now = self.clock.mono_now();

        match fetch_result {
            Ok(FetchVersionOutcome::Modified {
                latest_version,
                etag,
            }) => {
                let (state_to_save, discovered_new, cleared_failed_started_at) = {
                    let mut guard = self
                        .inner
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let inner = &mut *guard;
                    if inner.state.install_channel != channel {
                        return;
                    }
                    let prev_latest = inner.state.latest_version.clone();
                    inner.scheduler.record_success_200_for_channel(
                        &mut inner.state,
                        check_channel,
                        latest_version.clone(),
                        etag.as_deref(),
                        wall_now_ms,
                        mono_now,
                        is_manual,
                    );
                    let cleared_failed_started_at = inner
                        .state
                        .last_upgrade
                        .as_ref()
                        .filter(|u| u.outcome == UpgradeOutcome::Failed)
                        .map(|u| u.started_at_ms);
                    if cleared_failed_started_at.is_some() {
                        inner.state.last_upgrade = None;
                    }
                    inner.last_logged_error_key = None;
                    let discovered =
                        version_is_newer(&latest_version, &self.options.current_version)
                            && prev_latest.as_deref() != Some(latest_version.as_str());
                    (inner.state.clone(), discovered, cleared_failed_started_at)
                };

                if discovered_new {
                    tracing::info!(
                        channel = %channel,
                        check_channel = %check_channel,
                        current_version = %self.options.current_version,
                        latest_version = %latest_version,
                        "discovered newer agy-companion release"
                    );
                }
                self.commit_state_patch_locked(state_to_save, channel, cleared_failed_started_at)
                    .await;
            }
            Ok(FetchVersionOutcome::NotModified { etag }) => {
                let state_to_save = {
                    let mut guard = self
                        .inner
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let inner = &mut *guard;
                    if inner.state.install_channel != channel {
                        return;
                    }
                    inner.scheduler.record_success_304_for_channel(
                        &mut inner.state,
                        check_channel,
                        etag.as_deref(),
                        wall_now_ms,
                        mono_now,
                        is_manual,
                    );
                    inner.last_logged_error_key = None;
                    inner.state.clone()
                };
                tracing::info!(
                    channel = %channel,
                    check_channel = %check_channel,
                    "update check returned 304 Not Modified; cache refreshed"
                );
                self.commit_state_patch_locked(state_to_save, channel, None)
                    .await;
            }
            Err(fetch_err) => {
                let (state_to_save, retry_after) = {
                    let mut guard = self
                        .inner
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let inner = &mut *guard;
                    if inner.state.install_channel != channel {
                        return;
                    }
                    let outcome = inner.scheduler.record_failure(
                        &mut inner.state,
                        fetch_err.kind,
                        &fetch_err.message,
                        wall_now_ms,
                        mono_now,
                        is_manual,
                    );
                    let err_key = (inner.state.consecutive_errors, inner.state.backoff_kind);
                    if outcome.should_persist && inner.last_logged_error_key != Some(err_key) {
                        inner.last_logged_error_key = Some(err_key);
                        tracing::warn!(
                            channel = %channel,
                            kind = ?fetch_err.kind,
                            consecutive_errors = inner.state.consecutive_errors,
                            backoff_until_ms = ?outcome.backoff_until_ms,
                            error = %sanitize_error_message(&fetch_err.message),
                            "update check failed; applying persisted backoff"
                        );
                    } else if let Some(delay) = outcome.retry_after {
                        tracing::info!(
                            channel = %channel,
                            retry_in_secs = delay.as_secs(),
                            error = %sanitize_error_message(&fetch_err.message),
                            "transient update check failure; scheduling in-memory retry"
                        );
                    }
                    let patch = if outcome.should_persist {
                        Some(inner.state.clone())
                    } else {
                        None
                    };
                    (patch, outcome.retry_after)
                };

                if let Some(patch) = state_to_save {
                    self.commit_state_patch_locked(patch, channel, None).await;
                }
                if retry_after.is_some() {
                    self.nudge_notify.notify_one();
                }
            }
        }
    }

    pub async fn fetch_latest_version(&self, channel: InstallChannel) -> Result<String, String> {
        let wall_now_ms = self.clock.wall_now_ms();
        match self.fetcher.fetch_latest(channel, None, wall_now_ms).await {
            Ok(FetchVersionOutcome::Modified { latest_version, .. }) => Ok(latest_version),
            Ok(FetchVersionOutcome::NotModified { .. }) => {
                Err("unexpected 304 Not Modified without If-None-Match".to_string())
            }
            Err(err) => Err(err.message),
        }
    }

    pub fn spawn_background_loop(
        self: &Arc<Self>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let manager = Arc::clone(self);
        let startup_delay = self.options.startup_delay;
        let heartbeat_interval = self.options.heartbeat_interval;
        let reconcile_interval = self.options.window_b_reconcile_interval;

        tokio::spawn(async move {
            if !startup_delay.is_zero() {
                let stopped_early = tokio::select! {
                    _ = async { let _ = shutdown.wait_for(|&stopped| stopped).await; } => true,
                    _ = tokio::time::sleep(startup_delay) => false,
                };
                if stopped_early {
                    return;
                }
            } else if *shutdown.borrow() {
                return;
            }

            manager.refresh_cached_runtime_metadata().await;
            manager.drive_trigger(CheckTrigger::Startup).await;

            let mut heartbeat = tokio::time::interval(heartbeat_interval);
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Consume the immediate first tick so the next heartbeat fires after `heartbeat_interval`.
            heartbeat.tick().await;

            loop {
                let scheduled_delay = manager
                    .next_scheduled_mono()
                    .map(|target| target.saturating_sub(manager.clock.mono_now()));
                let needs_reconcile = manager.needs_external_upgrade_reconcile();

                enum LoopEvent {
                    Shutdown,
                    Heartbeat,
                    Nudge,
                    ScheduledTimer,
                    ReconcileUpgrade,
                }

                let event = tokio::select! {
                    _ = async { let _ = shutdown.wait_for(|&stopped| stopped).await; } => LoopEvent::Shutdown,
                    _ = heartbeat.tick() => LoopEvent::Heartbeat,
                    _ = manager.nudge_notify.notified() => LoopEvent::Nudge,
                    _ = async {
                        match scheduled_delay {
                            Some(delay) => tokio::time::sleep(delay).await,
                            None => std::future::pending::<()>().await,
                        }
                    }, if scheduled_delay.is_some() => LoopEvent::ScheduledTimer,
                    _ = tokio::time::sleep(reconcile_interval), if needs_reconcile => LoopEvent::ReconcileUpgrade,
                };

                match event {
                    LoopEvent::Shutdown => break,
                    LoopEvent::Heartbeat => {
                        manager.refresh_cached_runtime_metadata().await;
                        if manager.needs_external_upgrade_reconcile() {
                            manager.reconcile_external_upgrade().await;
                        }
                        manager.drive_trigger(CheckTrigger::Heartbeat).await;
                    }
                    LoopEvent::Nudge => {
                        if let Some(trigger) = manager.take_pending_trigger() {
                            manager.drive_trigger(trigger).await;
                        }
                    }
                    LoopEvent::ScheduledTimer => {
                        manager.drive_trigger(CheckTrigger::ScheduledTimer).await;
                    }
                    LoopEvent::ReconcileUpgrade => {
                        manager.reconcile_external_upgrade().await;
                    }
                }
            }
        })
    }
}
