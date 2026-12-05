use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use companion_core::fs_safe::{self, OpenRegularMode, SymlinkPolicy};
use companion_core::{
    InstallChannel, LastUpgradeRecord, UpdateState, UpdateStateLock, UpgradeOutcome,
    save_update_state, write_atomic_secure,
};
use companion_ui::UpdateStatusSnapshot;
use serde::{Deserialize, Serialize};

use super::runner::{build_upgrade_command, compute_can_one_click, missing_upgrade_runners_label};
use super::{
    DEFAULT_CLOCK_SKEW_TOLERANCE, LoadedDiskState, UpdateManager, UpdateManagerOptions,
    apply_reloaded_disk_state, duration_to_ms_u64, infer_default_channel,
    load_disk_state_with_recovery, sanitize_error_message, version_is_newer,
    version_reached_target,
};

pub const UPGRADE_LOCK_FILENAME: &str = "upgrade.lock";
pub const UPGRADE_LOG_FILENAME: &str = "upgrade.log";
pub const MAX_UPGRADE_LOCK_BYTES: u64 = 4096;

const UPGRADE_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Grace window before a sibling window declares an external `Upgrading` run dead after
/// seeing an exited child PID; exceeds Window A's `UPGRADE_POLL_INTERVAL` + disk commit
/// so Window B never races a just-exited zombie child and falsely marks a succeeded upgrade failed.
const EXTERNAL_UPGRADE_DEAD_LOCK_GRACE: Duration = Duration::from_millis(250);

const MAX_UPGRADE_LOG_HINT_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpgradeLockInfo {
    pub pid: u32,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_token: Option<String>,
}

pub(super) fn read_upgrade_lock(path: &Path) -> Option<UpgradeLockInfo> {
    let raw = match fs_safe::read_regular_file_utf8_bounded(
        path,
        MAX_UPGRADE_LOCK_BYTES,
        SymlinkPolicy::Reject,
    ) {
        Ok(Some((raw, _))) => raw,
        _ => return None,
    };
    serde_json::from_str(&raw).ok()
}

pub(super) fn write_upgrade_lock(path: &Path, info: &UpgradeLockInfo) -> Result<(), String> {
    let mut payload =
        serde_json::to_string_pretty(info).map_err(|err| format!("serialize lock: {err}"))?;
    payload.push('\n');
    write_atomic_secure(path, payload.as_bytes()).map_err(|err| format!("write lock: {err}"))
}

fn remove_upgrade_lock(path: &Path) {
    let _ = fs::remove_file(path);
}

pub(super) fn is_upgrade_lock_active(
    lock: &UpgradeLockInfo,
    now_ms: u64,
    max_wall_age_ms: u64,
    inspect_pid: impl Fn(u32) -> Option<crate::process::WatchedProcessIdentity>,
) -> bool {
    if lock.pid <= 1 || lock.pid > i32::MAX as u32 {
        return false;
    }
    // Check OS process liveness and start_token identity FIRST to defeat PID recycling
    // regardless of wall-clock skew.
    let Some(live) = inspect_pid(lock.pid) else {
        return false;
    };
    let identity_verified = match (&lock.start_token, &live.start_token) {
        (Some(expected), Some(actual)) if expected != actual => return false,
        (Some(_), Some(_)) => true,
        _ => false,
    };
    let skew_ms = duration_to_ms_u64(DEFAULT_CLOCK_SKEW_TOLERANCE);
    if !identity_verified && lock.started_at_ms > now_ms.saturating_add(skew_ms) {
        return false;
    }
    if now_ms.saturating_sub(lock.started_at_ms) > max_wall_age_ms {
        return false;
    }
    true
}

fn default_inspect_pid(pid: u32) -> Option<crate::process::WatchedProcessIdentity> {
    crate::process::snapshot_watched_process(pid)
}

struct LocalUpgradeWaiterGuard<'a>(&'a AtomicBool);

impl Drop for LocalUpgradeWaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) fn reconcile_startup_upgrade(
    state: &mut UpdateState,
    options: &UpdateManagerOptions,
    state_path: &Path,
    wall_now_ms: u64,
) -> bool {
    let mut reconciled_upgraded = false;
    let lock_path = options.runtime_data_dir.join(UPGRADE_LOCK_FILENAME);
    let max_wall_age_ms = duration_to_ms_u64(options.upgrade_hard_wall_timeout);

    if let Some(ref mut last) = state.last_upgrade
        && last.outcome == UpgradeOutcome::Upgrading
    {
        if version_reached_target(&options.current_version, &last.target_version) {
            last.outcome = UpgradeOutcome::Succeeded;
            last.finished_at_ms = Some(wall_now_ms);
            last.error = None;
            reconciled_upgraded = true;
            remove_upgrade_lock(&lock_path);
            if let Ok(_state_lock) = UpdateStateLock::acquire(&options.runtime_data_dir) {
                let _ = save_update_state(state_path, state);
            }
        } else {
            let lock_active = read_upgrade_lock(&lock_path).is_some_and(|lock| {
                is_upgrade_lock_active(&lock, wall_now_ms, max_wall_age_ms, default_inspect_pid)
            });
            if !lock_active {
                last.outcome = UpgradeOutcome::Failed;
                last.finished_at_ms = Some(wall_now_ms);
                last.error = Some(sanitize_error_message("previous upgrade did not complete"));
                remove_upgrade_lock(&lock_path);
                if let Ok(_state_lock) = UpdateStateLock::acquire(&options.runtime_data_dir) {
                    let _ = save_update_state(state_path, state);
                }
            }
        }
    }

    reconciled_upgraded
}

impl UpdateManager {
    pub(super) async fn reconcile_external_upgrade(&self) {
        if self.local_upgrade_waiter_active.load(Ordering::Acquire) {
            return;
        }

        let state_path = self.state_path();
        let lock_path = self.lock_path();
        let wall_now_ms = self.clock.wall_now_ms();
        let max_wall_age_ms = duration_to_ms_u64(self.options.upgrade_hard_wall_timeout);
        let default_channel = infer_default_channel(self.options.default_channel_override);
        let exe_override = self.options.executable_override.clone();

        let prev_channel = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.state.install_channel
        };

        let probe = tokio::task::spawn_blocking(move || {
            // Read upgrade.lock BEFORE update-state.json so we can never observe a removed
            // lock paired with a pre-commit `Upgrading` state (writer commits terminal state
            // to update-state.json BEFORE removing upgrade.lock).
            let lock_active = read_upgrade_lock(&lock_path).is_some_and(|lock| {
                is_upgrade_lock_active(&lock, wall_now_ms, max_wall_age_ms, default_inspect_pid)
            });
            let stamp = fs_safe::inspect_file_stamp(&state_path);
            let loaded = load_disk_state_with_recovery(&state_path, default_channel);
            let new_can_one_click = match &loaded {
                LoadedDiskState::Loaded(s) | LoadedDiskState::Recovered { state: s, .. }
                    if s.install_channel != prev_channel =>
                {
                    Some(compute_can_one_click(s.install_channel, &exe_override))
                }
                _ => None,
            };
            (stamp, loaded, lock_active, new_can_one_click)
        })
        .await;

        let Ok((stamp, loaded, lock_active, new_can_one_click)) = probe else {
            return;
        };

        let mono_now = self.clock.mono_now();
        let mut persist_patch: Option<(UpdateState, InstallChannel)> = None;
        {
            let mut guard = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let inner = &mut *guard;
            inner.state_stamp = stamp;

            if let LoadedDiskState::Loaded(mut disk_state) = loaded {
                inner
                    .scheduler
                    .clamp_future_timestamps(&mut disk_state, wall_now_ms);
                apply_reloaded_disk_state(inner, disk_state, new_can_one_click);
            }

            if let Some(ref mut last) = inner.state.last_upgrade
                && last.outcome == UpgradeOutcome::Upgrading
            {
                if version_reached_target(&self.options.current_version, &last.target_version) {
                    last.outcome = UpgradeOutcome::Succeeded;
                    last.finished_at_ms = Some(wall_now_ms);
                    last.error = None;
                    inner.reconciled_upgraded = true;
                    inner.external_upgrade_lock_missing_since = None;
                    persist_patch = Some((inner.state.clone(), inner.state.install_channel));
                } else if lock_active {
                    inner.external_upgrade_lock_missing_since = None;
                } else {
                    let first_missing = *inner
                        .external_upgrade_lock_missing_since
                        .get_or_insert(mono_now);
                    if mono_now.saturating_sub(first_missing) >= EXTERNAL_UPGRADE_DEAD_LOCK_GRACE {
                        last.outcome = UpgradeOutcome::Failed;
                        last.finished_at_ms = Some(wall_now_ms);
                        last.error =
                            Some(sanitize_error_message("previous upgrade did not complete"));
                        inner.reconciled_upgraded = false;
                        inner.external_upgrade_lock_missing_since = None;
                        persist_patch = Some((inner.state.clone(), inner.state.install_channel));
                    }
                }
            } else {
                inner.external_upgrade_lock_missing_since = None;
            }
        }

        if let Some((patch, channel)) = persist_patch {
            let lock_path = self.lock_path();
            let _ = tokio::task::spawn_blocking(move || remove_upgrade_lock(&lock_path)).await;
            self.commit_state_patch_locked(patch, channel, None).await;
        }
    }

    pub async fn start_upgrade(self: &Arc<Self>) -> UpdateStatusSnapshot {
        let _guard = self.upgrade_mutex.lock().await;

        // Only env kill-switch blocks start_upgrade; config.check_for_updates == Some(false)
        // disables automatic background checks only.
        if self.auto_check_disabled_by_env() {
            return self.get_status();
        }

        self.reload_state_from_disk_if_changed(false).await;

        let now_ms = self.clock.wall_now_ms();
        let max_wall_age_ms = duration_to_ms_u64(self.options.upgrade_hard_wall_timeout);
        let lock_path = self.lock_path();

        // Check cross-process upgrade lock off the async worker thread.
        let lock_probe = {
            let lp = lock_path.clone();
            tokio::task::spawn_blocking(move || {
                let lock = read_upgrade_lock(&lp);
                let active = lock.as_ref().is_some_and(|l| {
                    is_upgrade_lock_active(l, now_ms, max_wall_age_ms, default_inspect_pid)
                });
                if lock.is_some() && !active {
                    remove_upgrade_lock(&lp);
                }
                (lock, active)
            })
            .await
            .unwrap_or((None, false))
        };

        // Idempotency: if already upgrading in-memory OR active cross-process lock exists,
        // return Upgrading and wake the background loop so Window B enters 2s fast-reconcile.
        let config_auto = self
            .cached_config_auto_check_enabled
            .load(Ordering::Acquire);
        {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner
                .state
                .last_upgrade
                .as_ref()
                .is_some_and(|u| u.outcome == UpgradeOutcome::Upgrading)
            {
                let snap = self.build_snapshot_from_inner(&inner, false, config_auto, None);
                drop(inner);
                self.nudge_notify.notify_one();
                return snap;
            }
            if let (Some(lock), true) = lock_probe {
                let target = inner
                    .state
                    .latest_version
                    .clone()
                    .unwrap_or_else(|| self.options.current_version.clone());
                inner.state.last_upgrade = Some(LastUpgradeRecord {
                    target_version: target,
                    started_at_ms: lock.started_at_ms,
                    finished_at_ms: None,
                    outcome: UpgradeOutcome::Upgrading,
                    error: None,
                });
                inner.reconciled_upgraded = false;
                let snap = self.build_snapshot_from_inner(&inner, false, config_auto, None);
                drop(inner);
                self.nudge_notify.notify_one();
                return snap;
            }
        }

        // Guard: Refuse missing/non-newer `latest_version` cleanly WITHOUT writing a
        // bogus `LastUpgradeRecord`.
        let (channel, target_version) = {
            let inner = self
                .inner
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ch = inner.state.install_channel;
            let Some(latest) = inner
                .state
                .latest_version
                .as_deref()
                .filter(|lv| version_is_newer(lv, &self.options.current_version))
            else {
                let mut snap = self.build_snapshot_from_inner(&inner, false, config_auto, None);
                snap.error = Some(sanitize_error_message(
                    "No newer version available — check for updates first",
                ));
                return snap;
            };
            (ch, latest.to_string())
        };

        let Some((runner_channel, resolved_exe)) = self.resolve_upgrade_plan_for_channel(channel)
        else {
            return self
                .record_upgrade_failure(
                    &target_version,
                    now_ms,
                    format!(
                        "one-click upgrade unavailable: {} not found on PATH",
                        missing_upgrade_runners_label(channel)
                    ),
                )
                .await;
        };

        // Ensure runtime data dir exists securely and open truncated 0600 upgrade.log.
        if let Err(err) = fs_safe::ensure_dir_no_symlink(&self.options.runtime_data_dir, 0o700) {
            return self
                .record_upgrade_failure(
                    &target_version,
                    now_ms,
                    format!("failed to prepare runtime directory: {err}"),
                )
                .await;
        }

        let log_path = self.log_path();
        let (log_stdout, log_stderr) = match open_truncated_upgrade_log(&log_path) {
            Ok(pair) => pair,
            Err(err) => {
                return self
                    .record_upgrade_failure(
                        &target_version,
                        now_ms,
                        format!("failed to open upgrade log: {err}"),
                    )
                    .await;
            }
        };

        let inherited_path = std::env::var_os("PATH");
        let mut cmd = build_upgrade_command(
            &resolved_exe,
            runner_channel,
            &self.options.config_path,
            &self.options.runtime_data_dir,
            inherited_path.as_deref(),
            std::env::vars_os(),
        );
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_stdout))
            .stderr(Stdio::from(log_stderr));

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                return self
                    .record_upgrade_failure(
                        &target_version,
                        now_ms,
                        format!("failed to spawn upgrade command: {err}"),
                    )
                    .await;
            }
        };

        let child_pid = child.id();
        let start_token = crate::process::snapshot_watched_process(child_pid)
            .and_then(|identity| identity.start_token);
        let lock_info = UpgradeLockInfo {
            pid: child_pid,
            started_at_ms: now_ms,
            start_token,
        };
        if let Err(err) = write_upgrade_lock(&lock_path, &lock_info) {
            tracing::warn!(error = %sanitize_error_message(&err), "failed to write upgrade.lock");
        }

        let state_to_save = {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.reconciled_upgraded = false;
            inner.state.last_upgrade = Some(LastUpgradeRecord {
                target_version: target_version.clone(),
                started_at_ms: now_ms,
                finished_at_ms: None,
                outcome: UpgradeOutcome::Upgrading,
                error: None,
            });
            inner.state.clone()
        };
        self.commit_state_patch_locked(state_to_save, channel, None)
            .await;

        self.local_upgrade_waiter_active
            .store(true, Ordering::Release);
        let manager = Arc::clone(self);
        let mono_budget = self.options.upgrade_timeout;
        let wall_ceiling_ms = duration_to_ms_u64(self.options.upgrade_hard_wall_timeout);
        let mono_start = self.clock.mono_now();

        tokio::spawn(async move {
            let _waiter_guard = LocalUpgradeWaiterGuard(&manager.local_upgrade_waiter_active);
            let outcome: Result<(), String> = loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        if status.success() {
                            break Ok(());
                        }
                        let base = match status.code() {
                            Some(code) => format!("upgrade command exited with status {code}"),
                            None => "upgrade command terminated by signal".to_string(),
                        };
                        let detail = match extract_upgrade_log_error_hint(&log_path) {
                            Some(hint) => format!("{base}: {hint}"),
                            None => base,
                        };
                        break Err(detail);
                    }
                    Ok(None) => {
                        let mono_elapsed = manager.clock.mono_now().saturating_sub(mono_start);
                        let wall_elapsed_ms = manager.clock.wall_now_ms().saturating_sub(now_ms);
                        if mono_elapsed >= mono_budget {
                            let _ = child.kill();
                            let _ = child.wait();
                            break Err(format!(
                                "upgrade timed out after {}s",
                                mono_budget.as_secs()
                            ));
                        }
                        if wall_elapsed_ms >= wall_ceiling_ms {
                            let _ = child.kill();
                            let _ = child.wait();
                            break Err("upgrade timed out (exceeded wall-clock limit)".to_string());
                        }
                        tokio::time::sleep(UPGRADE_POLL_INTERVAL).await;
                    }
                    Err(err) => {
                        break Err(format!("failed waiting for upgrade process: {err}"));
                    }
                }
            };

            let finished_ms = manager.clock.wall_now_ms();
            let updated_state = {
                let mut inner = manager
                    .inner
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match &outcome {
                    Ok(()) => {
                        inner.reconciled_upgraded = true;
                        inner.state.last_upgrade = Some(LastUpgradeRecord {
                            target_version: target_version.clone(),
                            started_at_ms: now_ms,
                            finished_at_ms: Some(finished_ms),
                            outcome: UpgradeOutcome::Succeeded,
                            error: None,
                        });
                    }
                    Err(reason) => {
                        inner.reconciled_upgraded = false;
                        inner.state.last_upgrade = Some(LastUpgradeRecord {
                            target_version: target_version.clone(),
                            started_at_ms: now_ms,
                            finished_at_ms: Some(finished_ms),
                            outcome: UpgradeOutcome::Failed,
                            error: Some(sanitize_error_message(reason)),
                        });
                    }
                }
                inner.state.clone()
            };

            match &outcome {
                Ok(()) => tracing::info!(
                    channel = %channel,
                    runner = %runner_channel,
                    target_version = %target_version,
                    "one-click upgrade command completed"
                ),
                Err(reason) => tracing::warn!(
                    channel = %channel,
                    runner = %runner_channel,
                    target_version = %target_version,
                    error = %sanitize_error_message(reason),
                    "one-click upgrade command failed"
                ),
            }

            // Commit terminal Succeeded/Failed state BEFORE removing upgrade.lock so sibling
            // Window B fast-reconcile never observes a missing lock with stale Upgrading state.
            manager
                .commit_state_patch_locked(updated_state, channel, None)
                .await;
            let lp = manager.lock_path();
            let _ = tokio::task::spawn_blocking(move || remove_upgrade_lock(&lp)).await;
        });

        self.get_status()
    }

    async fn record_upgrade_failure(
        &self,
        target_version: &str,
        now_ms: u64,
        reason: String,
    ) -> UpdateStatusSnapshot {
        let sanitized = sanitize_error_message(&reason);
        let (state_to_save, channel) = {
            let mut inner = self
                .inner
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.reconciled_upgraded = false;
            inner.state.last_upgrade = Some(LastUpgradeRecord {
                target_version: target_version.to_string(),
                started_at_ms: now_ms,
                finished_at_ms: Some(now_ms),
                outcome: UpgradeOutcome::Failed,
                error: Some(sanitized),
            });
            (inner.state.clone(), inner.state.install_channel)
        };
        self.commit_state_patch_locked(state_to_save, channel, None)
            .await;
        self.get_status()
    }
}

fn open_truncated_upgrade_log(path: &Path) -> Result<(fs::File, fs::File), String> {
    let (file, _) =
        fs_safe::open_verified_regular_file_0600(path, OpenRegularMode::ReadWriteCreate)
            .map_err(|err| err.to_string())?;
    file.set_len(0).map_err(|err| err.to_string())?;
    let stderr_file = file.try_clone().map_err(|err| err.to_string())?;
    Ok((file, stderr_file))
}

/// Reads a bounded prefix/tail of `upgrade.log` via `fs_safe` (symlink-safe) and
/// extracts a single concise, sanitized diagnostic line for non-zero exit errors.
fn extract_upgrade_log_error_hint(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};

    if !path.exists() {
        return None;
    }
    let (mut file, meta) =
        fs_safe::open_verified_regular_file_0600(path, OpenRegularMode::ReadWriteCreate).ok()?;
    let len = meta.len();
    if len == 0 {
        return None;
    }
    if len > MAX_UPGRADE_LOG_HINT_BYTES as u64 {
        let _ = file.seek(SeekFrom::End(-(MAX_UPGRADE_LOG_HINT_BYTES as i64)));
    }
    let mut buf = Vec::new();
    let _ = file
        .take(MAX_UPGRADE_LOG_HINT_BYTES as u64)
        .read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);

    let is_safe_line = |line: &str| {
        !line.contains("AIza")
            && !line.to_ascii_lowercase().contains("bearer ")
            && !line.to_ascii_lowercase().contains("x-sidecar-token")
    };

    // Prefer an explicit error line (`Error: ...`, `npm error ...`, `error: ...`)
    // before falling back to the last non-stack-frame line.
    let mut chosen: Option<&str> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !is_safe_line(trimmed) {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("error:")
            || lower.starts_with("npm err!")
            || lower.starts_with("npm error")
            || lower.starts_with("fatal:")
        {
            chosen = Some(trimmed);
            break;
        }
    }
    if chosen.is_none() {
        chosen = text.lines().rev().map(str::trim).find(|line| {
            !line.is_empty()
                && is_safe_line(line)
                && !line.starts_with("at ")
                && !line.starts_with("Node.js v")
                && *line != "^"
                && *line != "}"
                && *line != "{"
        });
    }

    let cleaned = sanitize_error_message(chosen?);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}
