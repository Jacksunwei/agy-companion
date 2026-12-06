use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::DateTime;

use crate::update::{
    CheckBackoffKind, InstallChannel, LastUpgradeRecord, UPDATE_STATE_SCHEMA_VERSION, UpdateState,
    UpgradeOutcome, sanitize_etag,
};

pub const DEFAULT_CHECK_TTL: Duration = Duration::from_secs(3_600);
pub const DEFAULT_CHECK_TTL_JITTER_PERCENT: u8 = 10;
pub const DEFAULT_CLOCK_SKEW_TOLERANCE: Duration = Duration::from_secs(5 * 60);
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
pub const DEFAULT_UNIX_WAKE_DRIFT_THRESHOLD: Duration = Duration::from_secs(120);
pub const DEFAULT_S0IX_DUAL_JUMP_THRESHOLD: Duration = Duration::from_secs(180);
pub const DEFAULT_BACKWARD_NTP_JUMP_THRESHOLD: Duration = Duration::from_secs(60);
pub const DEFAULT_WAKE_GRACE_BASE: Duration = Duration::from_secs(5);
pub const DEFAULT_WAKE_GRACE_MAX_JITTER: Duration = Duration::from_secs(3);
pub const DEFAULT_ONLINE_GRACE_CAP: Duration = Duration::from_secs(2);
pub const DEFAULT_WAKE_EPISODE_COOLDOWN: Duration = Duration::from_secs(120);
pub const DEFAULT_MIN_AUTO_ATTEMPT_GAP: Duration = Duration::from_secs(60);
pub const DEFAULT_TRANSIENT_RETRY_LADDER: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(45),
];
pub const DEFAULT_RETRY_JITTER_PERCENT: u8 = 20;
pub const DEFAULT_TRANSIENT_OFFLINE_COOLDOWN: Duration = Duration::from_secs(15 * 60);
pub const DEFAULT_UPSTREAM_BACKOFF_LADDER: [Duration; 5] = [
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
    Duration::from_secs(3 * 60 * 60),
    Duration::from_secs(6 * 60 * 60),
];
pub const DEFAULT_RATE_LIMIT_MIN: Duration = Duration::from_secs(60);
pub const DEFAULT_RATE_LIMIT_MAX: Duration = Duration::from_secs(24 * 60 * 60);
pub const DEFAULT_RATE_LIMIT_FALLBACK: Duration = Duration::from_secs(60 * 60);
pub const DEFAULT_MANUAL_COOLDOWN: Duration = Duration::from_secs(60);
pub const DEFAULT_MANUAL_ERROR_COOLDOWN: Duration = Duration::from_secs(5);
pub const MAX_CHECK_ERROR_CHARS: usize = 200;

/// Injectable dual-clock abstraction separating wall-clock UTC time from process-local
/// monotonic elapsed time so sleep/wake and NTP jumps can be tested deterministically.
pub trait Clock: Send + Sync {
    /// Current UTC wall-clock timestamp in epoch milliseconds.
    fn wall_now_ms(&self) -> u64;
    /// Monotonic elapsed duration since an arbitrary process-local origin.
    fn mono_now(&self) -> Duration;
}

/// Production dual-clock backed by `SystemTime::now()` and a fixed `Instant` origin.
#[derive(Debug, Clone)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn wall_now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }

    fn mono_now(&self) -> Duration {
        self.origin.elapsed()
    }
}

#[derive(Debug)]
struct FakeClockState {
    wall_ms: u64,
    mono: Duration,
}

/// Deterministic dual-clock test double shared across `companion-core` and `companion-cli`.
#[derive(Debug)]
pub struct FakeClock {
    state: Mutex<FakeClockState>,
}

impl FakeClock {
    pub fn new(initial_wall_ms: u64) -> Self {
        Self::with_mono(initial_wall_ms, Duration::ZERO)
    }

    pub fn with_mono(initial_wall_ms: u64, initial_mono: Duration) -> Self {
        Self {
            state: Mutex::new(FakeClockState {
                wall_ms: initial_wall_ms,
                mono: initial_mono,
            }),
        }
    }

    /// Advances both wall clock and monotonic clock together (normal awake execution).
    pub fn advance_awake(&self, delta: Duration) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let delta_ms = duration_to_ms_u64(delta);
        st.wall_ms = st.wall_ms.saturating_add(delta_ms);
        st.mono = st.mono.saturating_add(delta);
    }

    /// Simulates macOS (`CLOCK_UPTIME_RAW`), Linux (`CLOCK_MONOTONIC`), or Windows
    /// Hibernate (S4) sleep: wall clock advances while monotonic clock stays paused.
    pub fn sleep_unix(&self, delta: Duration) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let delta_ms = duration_to_ms_u64(delta);
        st.wall_ms = st.wall_ms.saturating_add(delta_ms);
    }

    /// Simulates Windows Modern Standby (S0ix) sleep: both wall clock and QPC monotonic
    /// clock advance across the suspend gap without intermediate awake ticks.
    pub fn sleep_windows_s0ix(&self, delta: Duration) {
        self.advance_awake(delta);
    }

    /// Simulates an NTP or RTC wall-clock jump (positive or negative) without changing
    /// monotonic elapsed time.
    pub fn jump_wall(&self, delta_ms: i64) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if delta_ms >= 0 {
            st.wall_ms = st.wall_ms.saturating_add(delta_ms as u64);
        } else {
            let mag = delta_ms.unsigned_abs();
            st.wall_ms = st.wall_ms.saturating_sub(mag);
        }
    }

    /// Sets the wall clock directly (e.g., CMOS reset to epoch) without touching monotonic time.
    pub fn set_wall_ms(&self, wall_ms: u64) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.wall_ms = wall_ms;
    }
}

impl Clock for FakeClock {
    fn wall_now_ms(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .wall_ms
    }

    fn mono_now(&self) -> Duration {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .mono
    }
}

/// Controls how `UpdateScheduler` samples jitter ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JitterMode {
    /// Production mode: OS CSPRNG (`getrandom`) uniform sampling.
    #[default]
    Random,
    /// Deterministic mode selecting a fixed point in `[0, 10_000]` across `[min, max]`
    /// (`0` = minimum bound, `5_000` = exact midpoint, `10_000` = maximum bound).
    FixedPermyriad(u16),
}

/// Tunable policy parameters for `UpdateScheduler`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerConfig {
    pub check_ttl: Duration,
    pub check_ttl_jitter_percent: u8,
    pub clock_skew_tolerance: Duration,
    pub unix_wake_drift_threshold: Duration,
    pub s0ix_dual_jump_threshold: Duration,
    pub backward_ntp_jump_threshold: Duration,
    pub wake_grace_base: Duration,
    pub wake_grace_max_jitter: Duration,
    pub online_grace_cap: Duration,
    pub wake_episode_cooldown: Duration,
    pub min_auto_attempt_gap: Duration,
    pub transient_retry_ladder: Vec<Duration>,
    pub retry_jitter_percent: u8,
    pub transient_offline_cooldown: Duration,
    pub upstream_backoff_ladder: Vec<Duration>,
    pub rate_limit_min: Duration,
    pub rate_limit_max: Duration,
    pub rate_limit_fallback: Duration,
    pub manual_cooldown: Duration,
    pub manual_error_cooldown: Duration,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            check_ttl: DEFAULT_CHECK_TTL,
            check_ttl_jitter_percent: DEFAULT_CHECK_TTL_JITTER_PERCENT,
            clock_skew_tolerance: DEFAULT_CLOCK_SKEW_TOLERANCE,
            unix_wake_drift_threshold: DEFAULT_UNIX_WAKE_DRIFT_THRESHOLD,
            s0ix_dual_jump_threshold: DEFAULT_S0IX_DUAL_JUMP_THRESHOLD,
            backward_ntp_jump_threshold: DEFAULT_BACKWARD_NTP_JUMP_THRESHOLD,
            wake_grace_base: DEFAULT_WAKE_GRACE_BASE,
            wake_grace_max_jitter: DEFAULT_WAKE_GRACE_MAX_JITTER,
            online_grace_cap: DEFAULT_ONLINE_GRACE_CAP,
            wake_episode_cooldown: DEFAULT_WAKE_EPISODE_COOLDOWN,
            min_auto_attempt_gap: DEFAULT_MIN_AUTO_ATTEMPT_GAP,
            transient_retry_ladder: DEFAULT_TRANSIENT_RETRY_LADDER.to_vec(),
            retry_jitter_percent: DEFAULT_RETRY_JITTER_PERCENT,
            transient_offline_cooldown: DEFAULT_TRANSIENT_OFFLINE_COOLDOWN,
            upstream_backoff_ladder: DEFAULT_UPSTREAM_BACKOFF_LADDER.to_vec(),
            rate_limit_min: DEFAULT_RATE_LIMIT_MIN,
            rate_limit_max: DEFAULT_RATE_LIMIT_MAX,
            rate_limit_fallback: DEFAULT_RATE_LIMIT_FALLBACK,
            manual_cooldown: DEFAULT_MANUAL_COOLDOWN,
            manual_error_cooldown: DEFAULT_MANUAL_ERROR_COOLDOWN,
        }
    }
}

/// Classification of the latest dual-clock step observed by `UpdateScheduler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockObservation {
    Normal,
    BackwardNtpJump {
        delta_wall_ms: i128,
    },
    SleepWakeUnix {
        delta_wall_ms: i128,
        delta_mono_ms: i128,
        drift_ms: i128,
    },
    SleepWakeS0ix {
        delta_wall_ms: i128,
        delta_mono_ms: i128,
    },
}

impl ClockObservation {
    pub const fn is_sleep_wake(self) -> bool {
        matches!(
            self,
            Self::SleepWakeUnix { .. } | Self::SleepWakeS0ix { .. }
        )
    }
}

/// Event driving a pure `UpdateScheduler::evaluate` decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckTrigger {
    Startup,
    Heartbeat,
    UiActivity,
    UiWake,
    UiOnline,
    ConfigReenabled,
    ScheduledTimer,
    Manual,
}

/// Action returned by `UpdateScheduler::evaluate` for the async runtime shell to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerAction {
    /// Nothing due right now (cache fresh, persisted backoff active, or monotonic guard active).
    Idle,
    /// Wait until `until_mono` (wake-grace or intra-episode transient retry) without holding
    /// `check_mutex`.
    Wait {
        delay: Duration,
        until_mono: Duration,
    },
    /// Execute an upstream registry check now.
    RunCheck { is_manual: bool },
    /// Manual check throttled by anti-double-click / post-success cooldown.
    ManualCooldown { remaining_secs: u64 },
}

/// Classified error passed to `UpdateScheduler::record_failure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckErrorKind {
    /// DNS failure, connect error, timeout, connection reset/EOF, network unreachable.
    TransientOffline,
    /// HTTP 5xx, invalid JSON, invalid SemVer, oversized response, unexpected 3xx.
    UpstreamError,
    /// HTTP 429 or HTTP 403 rate limit, with optional parsed `Retry-After` / `X-RateLimit-Reset`.
    RateLimited { retry_after: Option<Duration> },
}

/// Disposition returned by `UpdateScheduler::record_failure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureOutcome {
    /// Whether `UpdateState` was modified and should be atomically persisted to disk.
    /// `false` during rapid in-memory transient wake retries (`5s -> 15s -> 45s`).
    pub should_persist: bool,
    /// When `Some(delay)`, schedule an in-memory retry at `until_mono` without writing disk.
    pub retry_after: Option<Duration>,
    pub retry_until_mono: Option<Duration>,
    /// Persisted wall-clock backoff deadline when `should_persist` is `true`.
    pub backoff_until_ms: Option<u64>,
}

/// Pure Sans-I/O sleep-resilient update check scheduler.
#[derive(Debug, Clone)]
pub struct UpdateScheduler {
    config: SchedulerConfig,
    jitter_mode: JitterMode,
    prev_wall_ms: u64,
    prev_mono: Duration,
    last_observation: ClockObservation,
    last_auto_attempt_mono: Option<Duration>,
    last_manual_check_mono: Option<Duration>,
    last_manual_check_succeeded: bool,
    active_wake_episode: bool,
    last_wake_episode_mono: Option<Duration>,
    transient_retry_attempt: usize,
    pending_wake_until_mono: Option<Duration>,
    pending_retry_at_mono: Option<Duration>,
}

impl UpdateScheduler {
    pub fn new(config: SchedulerConfig, initial_wall_ms: u64, initial_mono: Duration) -> Self {
        Self::with_jitter_mode(config, initial_wall_ms, initial_mono, JitterMode::Random)
    }

    pub fn with_jitter_mode(
        config: SchedulerConfig,
        initial_wall_ms: u64,
        initial_mono: Duration,
        jitter_mode: JitterMode,
    ) -> Self {
        Self {
            config,
            jitter_mode,
            prev_wall_ms: initial_wall_ms,
            prev_mono: initial_mono,
            last_observation: ClockObservation::Normal,
            last_auto_attempt_mono: None,
            last_manual_check_mono: None,
            last_manual_check_succeeded: false,
            active_wake_episode: false,
            last_wake_episode_mono: None,
            transient_retry_attempt: 0,
            pending_wake_until_mono: None,
            pending_retry_at_mono: None,
        }
    }

    pub fn config(&self) -> &SchedulerConfig {
        &self.config
    }

    pub fn last_observation(&self) -> ClockObservation {
        self.last_observation
    }

    pub fn is_wake_episode_active(&self) -> bool {
        self.active_wake_episode
    }

    pub fn next_scheduled_mono(&self) -> Option<Duration> {
        self.pending_retry_at_mono.or(self.pending_wake_until_mono)
    }

    /// Cancels any pending wake-grace or in-memory retry timer (e.g., when auto-checks are
    /// turned off in Settings -> Advanced).
    pub fn cancel_pending_timers(&mut self) {
        self.pending_wake_until_mono = None;
        self.pending_retry_at_mono = None;
        self.active_wake_episode = false;
        self.transient_retry_attempt = 0;
    }

    /// Unconditionally clamps abnormally far-future persisted deadlines caused by backward
    /// NTP/RTC/CMOS clock jumps (whether live or while the app was closed).
    ///
    /// Returns `true` if any timestamp in `state` was clamped.
    pub fn clamp_future_timestamps(&self, state: &mut UpdateState, wall_now_ms: u64) -> bool {
        let mut changed = false;
        let ttl_ms = duration_to_ms_u64(self.config.check_ttl);
        let skew_ms = duration_to_ms_u64(self.config.clock_skew_tolerance);
        let max_ttl_with_jitter_ms = max_jittered_ms(ttl_ms, self.config.check_ttl_jitter_percent);
        let max_allowed_next_due = wall_now_ms
            .saturating_add(max_ttl_with_jitter_ms)
            .saturating_add(skew_ms);

        if state
            .next_due_at_ms
            .is_some_and(|due| due > max_allowed_next_due)
        {
            state.next_due_at_ms = Some(wall_now_ms.saturating_add(ttl_ms));
            changed = true;
        }

        let max_backoff_ms = duration_to_ms_u64(self.config.rate_limit_max);
        let max_allowed_backoff = wall_now_ms
            .saturating_add(max_backoff_ms)
            .saturating_add(skew_ms);
        if state
            .backoff_until_ms
            .is_some_and(|until| until > max_allowed_backoff)
        {
            let clamped_cooldown = duration_to_ms_u64(self.config.transient_offline_cooldown);
            state.backoff_until_ms = Some(wall_now_ms.saturating_add(clamped_cooldown));
            changed = true;
        }

        changed
    }

    /// Returns `true` when the cached check is missing, in the future beyond skew tolerance,
    /// or past its effective due deadline (`next_due_at_ms` or legacy `checked_at_ms + ttl`).
    pub fn is_due(&self, state: &UpdateState, wall_now_ms: u64) -> bool {
        let Some(checked_at_ms) = state.checked_at_ms else {
            return true;
        };
        let skew_ms = duration_to_ms_u64(self.config.clock_skew_tolerance);
        if checked_at_ms > wall_now_ms.saturating_add(skew_ms) {
            return true;
        }
        let ttl_ms = duration_to_ms_u64(self.config.check_ttl);
        let effective_due_ms = state
            .next_due_at_ms
            .unwrap_or_else(|| checked_at_ms.saturating_add(ttl_ms));
        wall_now_ms >= effective_due_ms
    }

    pub fn is_in_backoff(&self, state: &UpdateState, wall_now_ms: u64) -> bool {
        state
            .backoff_until_ms
            .is_some_and(|until| wall_now_ms < until)
    }

    fn observe_clock(&mut self, wall_now_ms: u64, mono_now: Duration) -> ClockObservation {
        let delta_wall_ms = i128::from(wall_now_ms) - i128::from(self.prev_wall_ms);
        let delta_mono_ms = mono_now.saturating_sub(self.prev_mono).as_millis() as i128;
        let drift_ms = delta_wall_ms - delta_mono_ms;

        self.prev_wall_ms = wall_now_ms;
        self.prev_mono = mono_now;

        let backward_threshold = self.config.backward_ntp_jump_threshold.as_millis() as i128;
        let unix_drift_threshold = self.config.unix_wake_drift_threshold.as_millis() as i128;
        let s0ix_threshold = self.config.s0ix_dual_jump_threshold.as_millis() as i128;

        let obs = if delta_wall_ms < -backward_threshold {
            ClockObservation::BackwardNtpJump { delta_wall_ms }
        } else if drift_ms > unix_drift_threshold {
            ClockObservation::SleepWakeUnix {
                delta_wall_ms,
                delta_mono_ms,
                drift_ms,
            }
        } else if delta_wall_ms > s0ix_threshold && delta_mono_ms > s0ix_threshold {
            ClockObservation::SleepWakeS0ix {
                delta_wall_ms,
                delta_mono_ms,
            }
        } else {
            ClockObservation::Normal
        };

        self.last_observation = obs;
        obs
    }

    fn remaining_auto_attempt_gap(&self, mono_now: Duration) -> Duration {
        let Some(last) = self.last_auto_attempt_mono else {
            return Duration::ZERO;
        };
        let elapsed = mono_now.saturating_sub(last);
        self.config.min_auto_attempt_gap.saturating_sub(elapsed)
    }

    fn wake_episode_cooldown_elapsed(&self, mono_now: Duration) -> bool {
        self.last_wake_episode_mono
            .is_none_or(|last| mono_now.saturating_sub(last) >= self.config.wake_episode_cooldown)
    }

    fn sample_ttl_ms(&self) -> u64 {
        let base_ms = duration_to_ms_u64(self.config.check_ttl);
        sample_symmetric_jitter_ms(
            base_ms,
            self.config.check_ttl_jitter_percent,
            self.jitter_mode,
        )
    }

    fn sample_wake_grace(&self, cap: Option<Duration>) -> Duration {
        let min_ms = duration_to_ms_u64(self.config.wake_grace_base);
        let max_ms = min_ms.saturating_add(duration_to_ms_u64(self.config.wake_grace_max_jitter));
        let sampled = Duration::from_millis(sample_range_ms(min_ms, max_ms, self.jitter_mode));
        match cap {
            Some(max_grace) => sampled.min(max_grace),
            None => sampled,
        }
    }

    fn sample_retry_delay(&self, base: Duration) -> Duration {
        let base_ms = duration_to_ms_u64(base);
        Duration::from_millis(sample_symmetric_jitter_ms(
            base_ms,
            self.config.retry_jitter_percent,
            self.jitter_mode,
        ))
    }

    /// Evaluates what action to take for `trigger` at `(wall_now_ms, mono_now)`.
    pub fn evaluate(
        &mut self,
        trigger: CheckTrigger,
        state: &mut UpdateState,
        wall_now_ms: u64,
        mono_now: Duration,
    ) -> SchedulerAction {
        // Unconditionally guard against future timestamps from backward NTP/RTC jumps.
        self.clamp_future_timestamps(state, wall_now_ms);

        // 1. Explicit manual checks bypass wake-grace and persisted backoff, honoring only
        //    the short/normal manual cooldown. Do NOT call observe_clock here so a manual
        //    cooldown hit right after OS sleep does not swallow the pending sleep-wake delta.
        if trigger == CheckTrigger::Manual {
            if let Some(last_mono) = self.last_manual_check_mono {
                let cooldown = if self.last_manual_check_succeeded {
                    self.config.manual_cooldown
                } else {
                    self.config.manual_error_cooldown
                };
                let elapsed = mono_now.saturating_sub(last_mono);
                if elapsed < cooldown {
                    let remaining = cooldown - elapsed;
                    let remaining_secs = remaining
                        .as_secs()
                        .saturating_add(u64::from(remaining.subsec_nanos() > 0))
                        .max(1);
                    return SchedulerAction::ManualCooldown { remaining_secs };
                }
            }
            self.cancel_pending_timers();
            return SchedulerAction::RunCheck { is_manual: true };
        }

        // 2. Observe dual-clock step.
        let obs = self.observe_clock(wall_now_ms, mono_now);
        let clock_wake = obs.is_sleep_wake();
        let ui_online = trigger == CheckTrigger::UiOnline;
        let ui_wake = matches!(trigger, CheckTrigger::UiWake | CheckTrigger::UiOnline);

        // 3. Active intra-episode transient retry timer takes precedence and is NEVER reset
        //    by subsequent wake signals or NTP flaps.
        if let Some(mut retry_at) = self.pending_retry_at_mono {
            if ui_online {
                let capped = mono_now.saturating_add(self.config.online_grace_cap);
                if capped < retry_at {
                    retry_at = capped;
                    self.pending_retry_at_mono = Some(retry_at);
                }
            }
            if mono_now >= retry_at {
                self.pending_retry_at_mono = None;
                if !self.is_due(state, wall_now_ms) || self.is_in_backoff(state, wall_now_ms) {
                    self.cancel_pending_timers();
                    return SchedulerAction::Idle;
                }
                self.last_auto_attempt_mono = Some(mono_now);
                return SchedulerAction::RunCheck { is_manual: false };
            }
            return SchedulerAction::Wait {
                delay: retry_at.saturating_sub(mono_now),
                until_mono: retry_at,
            };
        }

        // 4. Active wake-grace timer coalesces additional wakes without resetting or extending
        //    (and UiOnline caps remaining wake-grace to <= online_grace_cap).
        if let Some(mut wake_at) = self.pending_wake_until_mono {
            if ui_online {
                let capped = mono_now.saturating_add(self.config.online_grace_cap);
                if capped < wake_at {
                    wake_at = capped;
                    self.pending_wake_until_mono = Some(wake_at);
                }
            }
            if mono_now >= wake_at {
                self.pending_wake_until_mono = None;
                if !self.is_due(state, wall_now_ms) || self.is_in_backoff(state, wall_now_ms) {
                    self.active_wake_episode = false;
                    return SchedulerAction::Idle;
                }
                let remaining_gap = self.remaining_auto_attempt_gap(mono_now);
                if !remaining_gap.is_zero() {
                    let until = mono_now.saturating_add(remaining_gap);
                    self.pending_wake_until_mono = Some(until);
                    return SchedulerAction::Wait {
                        delay: remaining_gap,
                        until_mono: until,
                    };
                }
                self.last_auto_attempt_mono = Some(mono_now);
                return SchedulerAction::RunCheck { is_manual: false };
            }
            return SchedulerAction::Wait {
                delay: wake_at.saturating_sub(mono_now),
                until_mono: wake_at,
            };
        }

        // 5. Handle fresh sleep-wake / UI-wake / UI-online events.
        if clock_wake || ui_wake {
            let cooldown_ok = self.wake_episode_cooldown_elapsed(mono_now);
            let mut cleared_transient_offline = false;

            if state.backoff_kind == Some(CheckBackoffKind::TransientOffline)
                && !self.active_wake_episode
                && (ui_online || cooldown_ok)
            {
                state.backoff_until_ms = None;
                state.backoff_kind = None;
                cleared_transient_offline = true;
            }

            // Gate on due check: waking from a short lid close with a fresh cache makes 0 checks.
            if !self.is_due(state, wall_now_ms) && !cleared_transient_offline {
                return SchedulerAction::Idle;
            }

            // Never override UpstreamError, RateLimited, or cooldown-protected TransientOffline.
            if self.is_in_backoff(state, wall_now_ms) {
                return SchedulerAction::Idle;
            }

            // Block new wake episodes while the 120s wake-episode cooldown is active
            // (unless explicit browser online reconnect arrived).
            if !cooldown_ok && !ui_online {
                return SchedulerAction::Idle;
            }

            let grace = if ui_online {
                self.sample_wake_grace(Some(self.config.online_grace_cap))
            } else {
                self.sample_wake_grace(None)
            };
            let remaining_gap = self.remaining_auto_attempt_gap(mono_now);
            let delay = grace.max(remaining_gap);
            let until = mono_now.saturating_add(delay);

            self.pending_wake_until_mono = Some(until);
            self.active_wake_episode = true;
            self.last_wake_episode_mono = Some(mono_now);
            self.transient_retry_attempt = 0;

            return SchedulerAction::Wait {
                delay,
                until_mono: until,
            };
        }

        // 6. Normal awake tick / startup / UI activity / config re-enabled.
        if self.is_in_backoff(state, wall_now_ms) {
            return SchedulerAction::Idle;
        }
        if !self.is_due(state, wall_now_ms) {
            return SchedulerAction::Idle;
        }
        if !self.remaining_auto_attempt_gap(mono_now).is_zero() {
            return SchedulerAction::Idle;
        }

        self.last_auto_attempt_mono = Some(mono_now);
        SchedulerAction::RunCheck { is_manual: false }
    }

    /// Updates `state` and internal cooldowns after a `200 OK` upstream version check.
    pub fn record_success_200(
        &mut self,
        state: &mut UpdateState,
        latest_version: String,
        etag: Option<&str>,
        wall_now_ms: u64,
        mono_now: Duration,
        is_manual: bool,
    ) {
        let check_channel = state.install_channel;
        self.record_success_200_for_channel(
            state,
            check_channel,
            latest_version,
            etag,
            wall_now_ms,
            mono_now,
            is_manual,
        );
    }

    /// Updates `state` and internal cooldowns after a `200 OK` upstream version check,
    /// scoping `etag_channel` to the actual upstream `check_channel` that served the ETag.
    #[allow(clippy::too_many_arguments)]
    pub fn record_success_200_for_channel(
        &mut self,
        state: &mut UpdateState,
        check_channel: InstallChannel,
        latest_version: String,
        etag: Option<&str>,
        wall_now_ms: u64,
        mono_now: Duration,
        is_manual: bool,
    ) {
        let ttl_ms = self.sample_ttl_ms();
        state.schema_version = UPDATE_STATE_SCHEMA_VERSION;
        state.checked_at_ms = Some(wall_now_ms);
        state.next_due_at_ms = Some(wall_now_ms.saturating_add(ttl_ms));
        state.latest_version = Some(latest_version);
        let clean_etag = etag.and_then(sanitize_etag);
        state.etag_channel = clean_etag.as_ref().map(|_| check_channel);
        state.etag = clean_etag;
        state.last_attempt_at_ms = Some(wall_now_ms);
        state.backoff_until_ms = None;
        state.backoff_kind = None;
        state.consecutive_errors = 0;
        state.last_check_error = None;

        self.finish_success_bookkeeping(mono_now, is_manual);
    }

    /// Updates `state` and internal cooldowns after a `304 Not Modified` response.
    ///
    /// Preserves `latest_version`, refreshes `checked_at_ms` and jittered `next_due_at_ms`,
    /// updates `etag` if a newer valid header was returned, and clears all error/backoff fields.
    pub fn record_success_304(
        &mut self,
        state: &mut UpdateState,
        new_etag: Option<&str>,
        wall_now_ms: u64,
        mono_now: Duration,
        is_manual: bool,
    ) {
        let check_channel = state.install_channel;
        self.record_success_304_for_channel(
            state,
            check_channel,
            new_etag,
            wall_now_ms,
            mono_now,
            is_manual,
        );
    }

    /// Updates `state` after a `304 Not Modified` response for an explicit upstream `check_channel`.
    pub fn record_success_304_for_channel(
        &mut self,
        state: &mut UpdateState,
        check_channel: InstallChannel,
        new_etag: Option<&str>,
        wall_now_ms: u64,
        mono_now: Duration,
        is_manual: bool,
    ) {
        let ttl_ms = self.sample_ttl_ms();
        state.schema_version = UPDATE_STATE_SCHEMA_VERSION;
        state.checked_at_ms = Some(wall_now_ms);
        state.next_due_at_ms = Some(wall_now_ms.saturating_add(ttl_ms));
        if let Some(clean) = new_etag.and_then(sanitize_etag) {
            state.etag = Some(clean);
            state.etag_channel = Some(check_channel);
        } else if state.etag.is_some()
            && (state.etag_channel != Some(check_channel) || state.latest_version.is_none())
        {
            state.etag = None;
            state.etag_channel = None;
        }
        state.last_attempt_at_ms = Some(wall_now_ms);
        state.backoff_until_ms = None;
        state.backoff_kind = None;
        state.consecutive_errors = 0;
        state.last_check_error = None;

        self.finish_success_bookkeeping(mono_now, is_manual);
    }

    fn finish_success_bookkeeping(&mut self, mono_now: Duration, is_manual: bool) {
        self.cancel_pending_timers();
        if is_manual {
            self.last_manual_check_mono = Some(mono_now);
            self.last_manual_check_succeeded = true;
        } else {
            self.last_auto_attempt_mono = Some(mono_now);
        }
    }

    /// Records a classified check failure, driving either in-memory transient retries
    /// (`5s -> 15s -> 45s`, zero disk writes) or persisted wall-clock backoff.
    pub fn record_failure(
        &mut self,
        state: &mut UpdateState,
        kind: CheckErrorKind,
        error_message: &str,
        wall_now_ms: u64,
        mono_now: Duration,
        is_manual: bool,
    ) -> FailureOutcome {
        if is_manual {
            self.last_manual_check_mono = Some(mono_now);
            self.last_manual_check_succeeded = false;
        } else {
            self.last_auto_attempt_mono = Some(mono_now);
        }

        let sanitized_error = sanitize_check_error(error_message);

        match kind {
            CheckErrorKind::TransientOffline => {
                // Automatic checks run the bounded in-memory retry ladder before persisting
                // the 15m offline cooldown. Manual checks report the error immediately.
                if !is_manual
                    && self.transient_retry_attempt < self.config.transient_retry_ladder.len()
                {
                    let base = self.config.transient_retry_ladder[self.transient_retry_attempt];
                    let delay = self.sample_retry_delay(base);
                    let until = mono_now.saturating_add(delay);
                    self.transient_retry_attempt += 1;
                    if !self.active_wake_episode {
                        self.active_wake_episode = true;
                        self.last_wake_episode_mono = Some(mono_now);
                    }
                    self.pending_wake_until_mono = None;
                    self.pending_retry_at_mono = Some(until);
                    return FailureOutcome {
                        should_persist: false,
                        retry_after: Some(delay),
                        retry_until_mono: Some(until),
                        backoff_until_ms: None,
                    };
                }

                // Episode exhausted (or manual transient failure): persist 15m offline cooldown
                // while preserving cached latest_version and checked_at_ms.
                self.cancel_pending_timers();
                let cooldown_ms = duration_to_ms_u64(self.config.transient_offline_cooldown);
                let until_ms = wall_now_ms.saturating_add(cooldown_ms);
                state.schema_version = UPDATE_STATE_SCHEMA_VERSION;
                state.last_attempt_at_ms = Some(wall_now_ms);
                state.consecutive_errors = state.consecutive_errors.saturating_add(1);
                state.backoff_kind = Some(CheckBackoffKind::TransientOffline);
                state.backoff_until_ms = Some(until_ms);
                state.last_check_error = Some(sanitized_error);

                FailureOutcome {
                    should_persist: true,
                    retry_after: None,
                    retry_until_mono: None,
                    backoff_until_ms: Some(until_ms),
                }
            }
            CheckErrorKind::UpstreamError => {
                self.cancel_pending_timers();
                state.schema_version = UPDATE_STATE_SCHEMA_VERSION;
                state.last_attempt_at_ms = Some(wall_now_ms);
                state.consecutive_errors = state.consecutive_errors.saturating_add(1);

                let base = if self.config.upstream_backoff_ladder.is_empty() {
                    DEFAULT_TRANSIENT_OFFLINE_COOLDOWN
                } else {
                    let idx = (state.consecutive_errors as usize)
                        .saturating_sub(1)
                        .min(self.config.upstream_backoff_ladder.len() - 1);
                    self.config.upstream_backoff_ladder[idx]
                };
                let delay = self.sample_retry_delay(base);
                let until_ms = wall_now_ms.saturating_add(duration_to_ms_u64(delay));
                state.backoff_kind = Some(CheckBackoffKind::UpstreamError);
                state.backoff_until_ms = Some(until_ms);
                state.last_check_error = Some(sanitized_error);

                FailureOutcome {
                    should_persist: true,
                    retry_after: None,
                    retry_until_mono: None,
                    backoff_until_ms: Some(until_ms),
                }
            }
            CheckErrorKind::RateLimited { retry_after } => {
                self.cancel_pending_timers();
                state.schema_version = UPDATE_STATE_SCHEMA_VERSION;
                state.last_attempt_at_ms = Some(wall_now_ms);
                state.consecutive_errors = state.consecutive_errors.saturating_add(1);

                let raw_delay = retry_after.unwrap_or(self.config.rate_limit_fallback);
                let clamped_delay =
                    raw_delay.clamp(self.config.rate_limit_min, self.config.rate_limit_max);
                let until_ms = wall_now_ms.saturating_add(duration_to_ms_u64(clamped_delay));
                state.backoff_kind = Some(CheckBackoffKind::RateLimited);
                state.backoff_until_ms = Some(until_ms);
                state.last_check_error = Some(sanitized_error);

                FailureOutcome {
                    should_persist: true,
                    retry_after: None,
                    retry_until_mono: None,
                    backoff_until_ms: Some(until_ms),
                }
            }
        }
    }
}

/// Returns the `If-None-Match` ETag header value to send for an explicit upstream
/// `check_channel`, or `None` when sending a conditional GET is unsafe (`latest_version`
/// is `None`, `etag_channel` does not match `check_channel`, or `etag` fails sanitization).
pub fn conditional_etag_for_channel(
    state: &UpdateState,
    check_channel: InstallChannel,
) -> Option<&str> {
    if state.latest_version.is_none() || state.etag_channel != Some(check_channel) {
        return None;
    }
    let etag = state.etag.as_deref()?;
    if sanitize_etag(etag).as_deref() == Some(etag) {
        Some(etag)
    } else {
        None
    }
}

/// Returns the `If-None-Match` ETag header value to send for `state.install_channel`.
pub fn conditional_etag_for_request(state: &UpdateState) -> Option<&str> {
    conditional_etag_for_channel(state, state.install_channel)
}

fn etag_channel_valid_for_install(install: InstallChannel, etag_ch: InstallChannel) -> bool {
    etag_ch == install || install.preferred_upgrade_runners().contains(&etag_ch)
}

/// Parses upstream `Retry-After` (delta-seconds or RFC 7231 / RFC 2822 HTTP-date) or
/// `X-RateLimit-Reset` (Unix epoch seconds) into a raw `Duration` relative to `wall_now_ms`.
///
/// The caller (`UpdateScheduler::record_failure`) clamps the returned duration to `[60s, 24h]`.
pub fn parse_rate_limit_delay(
    retry_after_header: Option<&str>,
    rate_limit_reset_header: Option<&str>,
    wall_now_ms: u64,
) -> Option<Duration> {
    if let Some(raw) = retry_after_header {
        let trimmed = raw.trim();
        if let Ok(secs) = trimmed.parse::<u64>() {
            return Some(Duration::from_secs(secs));
        }
        if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
            let target_ms = u64::try_from(dt.timestamp_millis().max(0)).unwrap_or(u64::MAX);
            return Some(Duration::from_millis(target_ms.saturating_sub(wall_now_ms)));
        }
    }

    if let Some(raw) = rate_limit_reset_header {
        let trimmed = raw.trim();
        if let Ok(epoch_secs) = trimmed.parse::<u64>() {
            let target_ms = epoch_secs.saturating_mul(1_000);
            return Some(Duration::from_millis(target_ms.saturating_sub(wall_now_ms)));
        }
    }

    None
}

/// Strips control characters, collapses whitespace, and truncates to `MAX_CHECK_ERROR_CHARS`.
pub fn sanitize_check_error(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_CHECK_ERROR_CHARS));
    let mut char_count = 0usize;
    let mut prev_space = true;

    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !prev_space && char_count < MAX_CHECK_ERROR_CHARS {
                cleaned.push(' ');
                char_count += 1;
                prev_space = true;
            }
        } else {
            if char_count >= MAX_CHECK_ERROR_CHARS {
                break;
            }
            cleaned.push(mapped);
            char_count += 1;
            prev_space = false;
        }
    }

    cleaned.trim().to_string()
}

/// Merges a freshly reloaded on-disk `UpdateState` with a local patch before saving under
/// `UpdateStateLock`.
///
/// Invariants:
/// 1. **Channel wins from disk:** If `disk.install_channel != local_patch.install_channel`,
///    discard `local_patch`'s channel-scoped check fields (they belonged to the old channel),
///    preserve `disk`'s channel (clearing mismatched `etag`/`etag_channel`), and merge
///    `last_upgrade`.
/// 2. **Freshness preservation on same channel:** If `disk` has a strictly newer successful
///    check (`disk.checked_at_ms > local_patch.checked_at_ms`), preserve `disk`'s newer
///    version/etag/checked_at/next_due fields rather than clobbering them with a stale patch.
/// 3. **`last_upgrade` precedence:** Preserve `disk.last_upgrade` if it has a newer
///    `started_at_ms` or an active `Upgrading` record (unless `local_patch` transitions that
///    same `started_at_ms` to `Succeeded`/`Failed`).
/// 4. **ETag hygiene:** Always clear `etag` and `etag_channel` whenever `latest_version` is
///    `None`, `etag_channel != Some(install_channel)`, or `etag` fails sanitization.
pub fn merge_update_state(disk: Option<UpdateState>, local_patch: UpdateState) -> UpdateState {
    let mut merged = match disk {
        None => local_patch,
        Some(disk) => {
            if disk.install_channel != local_patch.install_channel {
                // External channel switch wins; discard stale check results from the old channel.
                let merged_upgrade =
                    merge_last_upgrade(disk.last_upgrade, local_patch.last_upgrade);
                UpdateState {
                    schema_version: UPDATE_STATE_SCHEMA_VERSION,
                    install_channel: disk.install_channel,
                    checked_at_ms: disk.checked_at_ms,
                    next_due_at_ms: disk.next_due_at_ms,
                    latest_version: disk.latest_version,
                    etag: disk.etag,
                    etag_channel: disk.etag_channel,
                    last_attempt_at_ms: disk.last_attempt_at_ms,
                    backoff_until_ms: disk.backoff_until_ms,
                    backoff_kind: disk.backoff_kind,
                    consecutive_errors: disk.consecutive_errors,
                    last_check_error: disk.last_check_error,
                    last_upgrade: merged_upgrade,
                }
            } else {
                let merged_upgrade =
                    merge_last_upgrade(disk.last_upgrade.clone(), local_patch.last_upgrade.clone());
                let disk_checked_newer = match (disk.checked_at_ms, local_patch.checked_at_ms) {
                    (Some(d), Some(l)) => d > l,
                    (Some(_), None) => true,
                    _ => false,
                };
                let disk_attempt_newer =
                    match (disk.last_attempt_at_ms, local_patch.last_attempt_at_ms) {
                        (Some(d), Some(l)) => d > l,
                        (Some(_), None) => true,
                        _ => false,
                    };

                if disk_checked_newer {
                    // Disk has a newer successful check than our patch. Preserve its
                    // version/check metadata; only keep local_patch's error/backoff fields if
                    // local_patch represents a strictly newer failed attempt than both disk's
                    // check and disk's latest attempt.
                    let local_attempt_newer =
                        match (local_patch.last_attempt_at_ms, disk.checked_at_ms) {
                            (Some(la), Some(dc)) => la > dc && !disk_attempt_newer,
                            _ => false,
                        };
                    if local_attempt_newer {
                        UpdateState {
                            schema_version: UPDATE_STATE_SCHEMA_VERSION,
                            install_channel: disk.install_channel,
                            checked_at_ms: disk.checked_at_ms,
                            next_due_at_ms: disk.next_due_at_ms,
                            latest_version: disk.latest_version,
                            etag: disk.etag,
                            etag_channel: disk.etag_channel,
                            last_attempt_at_ms: local_patch.last_attempt_at_ms,
                            backoff_until_ms: local_patch.backoff_until_ms,
                            backoff_kind: local_patch.backoff_kind,
                            consecutive_errors: local_patch.consecutive_errors,
                            last_check_error: local_patch.last_check_error,
                            last_upgrade: merged_upgrade,
                        }
                    } else {
                        UpdateState {
                            schema_version: UPDATE_STATE_SCHEMA_VERSION,
                            last_upgrade: merged_upgrade,
                            ..disk
                        }
                    }
                } else if disk.checked_at_ms == local_patch.checked_at_ms && disk_attempt_newer {
                    // Same checked_at_ms (e.g., both None or both T0), but disk recorded a newer
                    // attempt/backoff (such as RateLimited) -> preserve disk's check/backoff state.
                    UpdateState {
                        schema_version: UPDATE_STATE_SCHEMA_VERSION,
                        last_upgrade: merged_upgrade,
                        ..disk
                    }
                } else {
                    UpdateState {
                        schema_version: UPDATE_STATE_SCHEMA_VERSION,
                        last_upgrade: merged_upgrade,
                        ..local_patch
                    }
                }
            }
        }
    };

    // Enforce universal post-merge schema and ETag invariants.
    merged.schema_version = UPDATE_STATE_SCHEMA_VERSION;
    let valid_etag = merged.latest_version.is_some()
        && merged
            .etag_channel
            .is_some_and(|ch| etag_channel_valid_for_install(merged.install_channel, ch))
        && merged
            .etag
            .as_deref()
            .is_some_and(|e| sanitize_etag(e).as_deref() == Some(e));
    if !valid_etag {
        merged.etag = None;
        merged.etag_channel = None;
    }

    merged
}

fn merge_last_upgrade(
    disk: Option<LastUpgradeRecord>,
    local: Option<LastUpgradeRecord>,
) -> Option<LastUpgradeRecord> {
    match (disk, local) {
        (None, None) => None,
        (Some(d), None) => Some(d),
        (None, Some(l)) => Some(l),
        (Some(d), Some(l)) => {
            if d.started_at_ms == l.started_at_ms {
                if d.outcome == UpgradeOutcome::Upgrading && l.outcome != UpgradeOutcome::Upgrading
                {
                    // Transitioning the same upgrade run to Succeeded/Failed.
                    Some(l)
                } else if l.outcome == UpgradeOutcome::Upgrading
                    && d.outcome != UpgradeOutcome::Upgrading
                {
                    // Never regress a terminal upgrade back to Upgrading.
                    Some(d)
                } else {
                    Some(l)
                }
            } else if d.started_at_ms > l.started_at_ms {
                // Disk recorded a strictly newer upgrade run.
                Some(d)
            } else if d.outcome == UpgradeOutcome::Upgrading
                && l.outcome != UpgradeOutcome::Upgrading
            {
                // Preserve disk's active Upgrading record unless transitioning that same run.
                Some(d)
            } else {
                Some(l)
            }
        }
    }
}

fn duration_to_ms_u64(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn max_jittered_ms(base_ms: u64, jitter_percent: u8) -> u64 {
    let pct = u128::from(jitter_percent.min(100));
    let base = u128::from(base_ms);
    let delta = (base * pct) / 100;
    u64::try_from(base.saturating_add(delta)).unwrap_or(u64::MAX)
}

fn sample_symmetric_jitter_ms(base_ms: u64, jitter_percent: u8, mode: JitterMode) -> u64 {
    let pct = u128::from(jitter_percent.min(100));
    let base = u128::from(base_ms);
    let delta = (base * pct) / 100;
    let min_ms = u64::try_from(base.saturating_sub(delta)).unwrap_or(0);
    let max_ms = u64::try_from(base.saturating_add(delta)).unwrap_or(u64::MAX);
    sample_range_ms(min_ms, max_ms, mode)
}

fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    if getrandom::fill(&mut buf).is_ok() {
        u64::from_le_bytes(buf)
    } else {
        u64::MAX / 2
    }
}

fn sample_range_ms(min_ms: u64, max_ms: u64, mode: JitterMode) -> u64 {
    if max_ms <= min_ms {
        return min_ms;
    }
    let span = u128::from(max_ms - min_ms);
    let offset = match mode {
        JitterMode::Random => {
            let r = u128::from(random_u64());
            (r % (span + 1)) as u64
        }
        JitterMode::FixedPermyriad(bp) => {
            let clamped = u128::from(bp.min(10_000));
            ((span * clamped) / 10_000) as u64
        }
    };
    min_ms.saturating_add(offset)
}

#[cfg(test)]
mod tests;
