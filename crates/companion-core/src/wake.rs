use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::update_policy::{Clock, SystemClock};

/// Wall-vs-monotonic drift threshold for detecting macOS (`CLOCK_UPTIME_RAW`), Linux
/// (`CLOCK_MONOTONIC`), or Windows Hibernate (S4) sleep/wake transitions.
pub const DEFAULT_WAKE_UNIX_DRIFT_THRESHOLD: Duration = Duration::from_secs(3);

/// Dual wall+monotonic jump threshold for detecting Windows Modern Standby (S0ix) suspend
/// transitions where QPC continues advancing alongside wall time.
pub const DEFAULT_WAKE_S0IX_JUMP_THRESHOLD: Duration = Duration::from_secs(180);

struct WakeClockState {
    last_wall_ms: u64,
    last_mono_ms: u64,
}

/// Process-local sleep/wake and long-gap epoch detector built on the dual-clock abstraction.
///
/// Tracks `(wall_ms, mono_ms)` across calls to [`Self::check_and_advance`] without spawning
/// background threads or platform wake listeners. Note that because detection runs lazily on
/// outbound requests, awake proxy inactivity exceeding `s0ix_jump_threshold` (`180s`) also
/// advances the epoch; callers should treat `wake_epoch` as a pool-eviction / long-gap epoch.
pub struct WakeDetector {
    clock: Arc<dyn Clock>,
    unix_drift_threshold_ms: u64,
    s0ix_jump_threshold_ms: u64,
    state: Mutex<WakeClockState>,
    wake_epoch: AtomicU64,
    last_wake_mono_ms: AtomicU64,
}

impl fmt::Debug for WakeDetector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WakeDetector")
            .field("wake_epoch", &self.epoch())
            .field("unix_drift_threshold_ms", &self.unix_drift_threshold_ms)
            .field("s0ix_jump_threshold_ms", &self.s0ix_jump_threshold_ms)
            .finish_non_exhaustive()
    }
}

impl Default for WakeDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl WakeDetector {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock::new()))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self::with_clock_and_thresholds(
            clock,
            DEFAULT_WAKE_UNIX_DRIFT_THRESHOLD,
            DEFAULT_WAKE_S0IX_JUMP_THRESHOLD,
        )
    }

    pub fn with_clock_and_thresholds(
        clock: Arc<dyn Clock>,
        unix_drift_threshold: Duration,
        s0ix_jump_threshold: Duration,
    ) -> Self {
        let initial_wall_ms = clock.wall_now_ms();
        let initial_mono_ms = duration_to_ms_u64(clock.mono_now());
        Self {
            clock,
            unix_drift_threshold_ms: duration_to_ms_u64(unix_drift_threshold),
            s0ix_jump_threshold_ms: duration_to_ms_u64(s0ix_jump_threshold),
            state: Mutex::new(WakeClockState {
                last_wall_ms: initial_wall_ms,
                last_mono_ms: initial_mono_ms,
            }),
            wake_epoch: AtomicU64::new(0),
            last_wake_mono_ms: AtomicU64::new(0),
        }
    }

    /// Samples the dual clock and advances the wake epoch if either a Unix/macOS/S4 sleep drift
    /// (`wall_delta - mono_delta > unix_drift_threshold`) or a Windows S0ix dual jump
    /// (`wall_delta > s0ix_jump_threshold && mono_delta > s0ix_jump_threshold`) occurred.
    pub fn check_and_advance(&self) -> u64 {
        let mut prev = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now_wall_ms = self.clock.wall_now_ms();
        let now_mono_ms = duration_to_ms_u64(self.clock.mono_now());

        let wall_delta_ms = i128::from(now_wall_ms) - i128::from(prev.last_wall_ms);
        let mono_delta_ms = i128::from(now_mono_ms) - i128::from(prev.last_mono_ms);
        prev.last_wall_ms = now_wall_ms;
        prev.last_mono_ms = now_mono_ms;

        let unix_drift = (wall_delta_ms - mono_delta_ms) > i128::from(self.unix_drift_threshold_ms);
        let s0ix_jump = wall_delta_ms > i128::from(self.s0ix_jump_threshold_ms)
            && mono_delta_ms > i128::from(self.s0ix_jump_threshold_ms);

        if unix_drift || s0ix_jump {
            self.last_wake_mono_ms.store(now_mono_ms, Ordering::Release);
            self.wake_epoch.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            self.wake_epoch.load(Ordering::Acquire)
        }
    }

    /// Returns the current wake epoch without sampling the clock.
    pub fn epoch(&self) -> u64 {
        self.wake_epoch.load(Ordering::Acquire)
    }

    /// Returns `true` iff at least one wake epoch has been recorded and the monotonic elapsed
    /// time since the most recent wake is within `window`. Always returns `false` on cold start
    /// (`wake_epoch == 0`).
    pub fn is_recent_wake(&self, window: Duration) -> bool {
        if self.wake_epoch.load(Ordering::Acquire) == 0 {
            return false;
        }
        let now_mono_ms = duration_to_ms_u64(self.clock.mono_now());
        let last_wake_ms = self.last_wake_mono_ms.load(Ordering::Acquire);
        now_mono_ms.saturating_sub(last_wake_ms) <= duration_to_ms_u64(window)
    }
}

fn duration_to_ms_u64(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update_policy::FakeClock;

    #[test]
    fn cold_start_and_normal_awake_ticks_do_not_trigger_wake() {
        let clock = Arc::new(FakeClock::new(1_700_000_000_000));
        let detector = WakeDetector::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);

        // Cold-start safety: wake_epoch == 0 => is_recent_wake is unconditionally false.
        assert_eq!(detector.epoch(), 0);
        assert!(!detector.is_recent_wake(Duration::from_secs(60)));

        // Normal awake ticks within s0ix threshold do not advance epoch.
        for step in [
            Duration::from_millis(500),
            Duration::from_secs(10),
            Duration::from_secs(180),
        ] {
            clock.advance_awake(step);
            assert_eq!(detector.check_and_advance(), 0);
            assert!(!detector.is_recent_wake(Duration::from_secs(60)));
        }
    }

    #[test]
    fn unix_sleep_drift_advances_epoch_and_tracks_recent_wake_window() {
        let clock = Arc::new(FakeClock::new(1_700_000_000_000));
        let detector = WakeDetector::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);

        // Boundary: exact 3s drift is not strictly greater than threshold.
        clock.sleep_unix(DEFAULT_WAKE_UNIX_DRIFT_THRESHOLD);
        assert_eq!(detector.check_and_advance(), 0);

        // > 3s drift triggers wake epoch 1.
        clock.sleep_unix(Duration::from_millis(3_001));
        assert_eq!(detector.check_and_advance(), 1);
        assert_eq!(detector.epoch(), 1);
        assert!(detector.is_recent_wake(Duration::from_secs(10)));

        // Repeated check with no new sleep does not re-advance.
        assert_eq!(detector.check_and_advance(), 1);

        // Window expires after advancing monotonic time beyond window.
        clock.advance_awake(Duration::from_secs(10));
        assert!(detector.is_recent_wake(Duration::from_secs(10)));
        clock.advance_awake(Duration::from_millis(1));
        assert!(!detector.is_recent_wake(Duration::from_secs(10)));
    }

    #[test]
    fn windows_s0ix_dual_jump_advances_epoch_strictly_above_threshold() {
        let clock = Arc::new(FakeClock::new(1_700_000_000_000));
        let detector = WakeDetector::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);

        // Exact 180s dual jump does not trigger.
        clock.sleep_windows_s0ix(DEFAULT_WAKE_S0IX_JUMP_THRESHOLD);
        assert_eq!(detector.check_and_advance(), 0);

        // 181s dual jump triggers wake epoch 1.
        clock.sleep_windows_s0ix(Duration::from_secs(181));
        assert_eq!(detector.check_and_advance(), 1);
        assert!(detector.is_recent_wake(Duration::from_secs(30)));
    }

    #[test]
    fn backward_ntp_jump_is_ignored_and_subsequent_ticks_stay_stable() {
        let clock = Arc::new(FakeClock::new(1_700_000_000_000));
        let detector = WakeDetector::with_clock(Arc::clone(&clock) as Arc<dyn Clock>);

        // Backward wall-clock step (-5 minutes) must not advance epoch.
        clock.jump_wall(-300_000);
        assert_eq!(detector.check_and_advance(), 0);
        assert!(!detector.is_recent_wake(Duration::from_secs(60)));

        // Subsequent normal tick after backward jump stays at epoch 0.
        clock.advance_awake(Duration::from_secs(5));
        assert_eq!(detector.check_and_advance(), 0);
    }
}
