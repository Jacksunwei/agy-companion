use super::*;
use crate::update::InstallChannel;

const T0: u64 = 1_760_000_000_000; // 2025-10-09T08:53:20Z

fn deterministic_scheduler(clock: &FakeClock, jitter_bp: u16) -> UpdateScheduler {
    UpdateScheduler::with_jitter_mode(
        SchedulerConfig::default(),
        clock.wall_now_ms(),
        clock.mono_now(),
        JitterMode::FixedPermyriad(jitter_bp),
    )
}

#[test]
fn ttl_jitter_stays_within_plus_minus_ten_percent_bounds() {
    let clock = FakeClock::new(T0);

    // Min bound (0): 54m
    let mut s_min = deterministic_scheduler(&clock, 0);
    let mut st_min = UpdateState::new(InstallChannel::Npx);
    s_min.record_success_200(
        &mut st_min,
        "0.2.0".to_string(),
        Some("\"e1\""),
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    assert_eq!(st_min.next_due_at_ms, Some(T0 + 54 * 60 * 1_000));

    // Midpoint (5_000): 60m
    let mut s_mid = deterministic_scheduler(&clock, 5_000);
    let mut st_mid = UpdateState::new(InstallChannel::Npx);
    s_mid.record_success_200(
        &mut st_mid,
        "0.2.0".to_string(),
        None,
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    assert_eq!(st_mid.next_due_at_ms, Some(T0 + 60 * 60 * 1_000));

    // Max bound (10_000): 66m
    let mut s_max = deterministic_scheduler(&clock, 10_000);
    let mut st_max = UpdateState::new(InstallChannel::Npx);
    s_max.record_success_200(
        &mut st_max,
        "0.2.0".to_string(),
        None,
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    assert_eq!(st_max.next_due_at_ms, Some(T0 + 66 * 60 * 1_000));

    // Random mode stays strictly inside [54m, 66m] across samples.
    let mut s_rand = UpdateScheduler::new(
        SchedulerConfig::default(),
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    let mut st_rand = UpdateState::new(InstallChannel::Direct);
    for _ in 0..32 {
        s_rand.record_success_200(
            &mut st_rand,
            "0.2.0".to_string(),
            None,
            clock.wall_now_ms(),
            clock.mono_now(),
            false,
        );
        let due = st_rand.next_due_at_ms.unwrap();
        assert!((T0 + 54 * 60 * 1_000..=T0 + 66 * 60 * 1_000).contains(&due));
    }

    // Legacy v1 migrated state (next_due_at_ms == None) falls back to checked_at_ms + 1h.
    let mut legacy_v1 = UpdateState::new(InstallChannel::Uvx);
    legacy_v1.checked_at_ms = Some(T0);
    legacy_v1.next_due_at_ms = None;
    assert!(!s_mid.is_due(&legacy_v1, T0 + 59 * 60 * 1_000));
    assert!(s_mid.is_due(&legacy_v1, T0 + 60 * 60 * 1_000));
}

#[test]
fn eight_hour_unix_sleep_detects_wake_arms_grace_and_runs_check() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 0); // wake grace = 5s, ttl = 54m
    let mut state = UpdateState::new(InstallChannel::Npx);

    // Initial check succeeds.
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Startup,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: false }
    );
    sched.record_success_200(
        &mut state,
        "0.1.0".to_string(),
        Some("\"v1\""),
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );

    // Work awake for 5m, then sleep 8h on Unix (monotonic clock pauses).
    clock.advance_awake(Duration::from_secs(5 * 60));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Heartbeat,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Idle
    );

    clock.sleep_unix(Duration::from_secs(8 * 3_600));
    let action = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    assert!(matches!(
        sched.last_observation(),
        ClockObservation::SleepWakeUnix { .. }
    ));
    assert_eq!(
        action,
        SchedulerAction::Wait {
            delay: Duration::from_secs(5),
            until_mono: Duration::from_secs(5 * 60 + 5),
        }
    );

    // A UiWake arriving during wake-grace coalesces without resetting the timer.
    clock.advance_awake(Duration::from_secs(2));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::UiWake,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Wait {
            delay: Duration::from_secs(3),
            until_mono: Duration::from_secs(5 * 60 + 5),
        }
    );

    // UiOnline caps remaining wake-grace to <= 2s (online_grace_cap).
    assert_eq!(
        sched.evaluate(
            CheckTrigger::UiOnline,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Wait {
            delay: Duration::from_secs(2),
            until_mono: Duration::from_secs(5 * 60 + 4),
        }
    );

    // Once wake-grace expires, check runs immediately.
    clock.advance_awake(Duration::from_secs(2));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::ScheduledTimer,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: false }
    );
}

#[test]
fn twelve_hour_windows_s0ix_dual_jump_detects_wake_and_runs_single_check() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 5_000); // wake grace = 6.5s, ttl = 60m
    let mut state = UpdateState::new(InstallChannel::Direct);

    sched.record_success_200(
        &mut state,
        "0.1.0".to_string(),
        Some("\"gh-1\""),
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );

    // Windows Modern Standby: both wall and mono advance +12h across the gap.
    clock.sleep_windows_s0ix(Duration::from_secs(12 * 3_600));
    let action = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    assert!(matches!(
        sched.last_observation(),
        ClockObservation::SleepWakeS0ix { .. }
    ));
    assert_eq!(
        action,
        SchedulerAction::Wait {
            delay: Duration::from_millis(6_500),
            until_mono: Duration::from_secs(12 * 3_600) + Duration::from_millis(6_500),
        }
    );

    clock.advance_awake(Duration::from_millis(6_500));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::ScheduledTimer,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: false }
    );
}

#[test]
fn short_ten_minute_lid_close_with_fresh_cache_makes_zero_checks() {
    for is_s0ix in [false, true] {
        let clock = FakeClock::new(T0);
        let mut sched = deterministic_scheduler(&clock, 5_000); // ttl = 60m
        let mut state = UpdateState::new(InstallChannel::Uvx);

        sched.record_success_200(
            &mut state,
            "0.1.0".to_string(),
            Some("\"pypi-1\""),
            clock.wall_now_ms(),
            clock.mono_now(),
            false,
        );

        // Cache is 15m old, then laptop closes lid for 10m (total 25m < 60m TTL).
        clock.advance_awake(Duration::from_secs(15 * 60));
        assert_eq!(
            sched.evaluate(
                CheckTrigger::Heartbeat,
                &mut state,
                clock.wall_now_ms(),
                clock.mono_now()
            ),
            SchedulerAction::Idle
        );

        if is_s0ix {
            clock.sleep_windows_s0ix(Duration::from_secs(10 * 60));
        } else {
            clock.sleep_unix(Duration::from_secs(10 * 60));
        }

        assert_eq!(
            sched.evaluate(
                CheckTrigger::Heartbeat,
                &mut state,
                clock.wall_now_ms(),
                clock.mono_now()
            ),
            SchedulerAction::Idle,
            "short lid close with fresh cache must make 0 checks (s0ix={is_s0ix})"
        );
        assert!(sched.last_observation().is_sleep_wake());
        assert_eq!(sched.next_scheduled_mono(), None);
    }
}

#[test]
fn dark_wake_transient_retry_ladder_and_persisted_offline_cooldown_cleared_on_wake() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 5_000); // exact midpoint: 5s, 15s, 45s
    let mut state = UpdateState::new(InstallChannel::Npx);
    state.checked_at_ms = Some(T0 - 2 * 3_600 * 1_000);
    state.next_due_at_ms = Some(T0 - 3_600 * 1_000);
    state.latest_version = Some("0.1.5".to_string());

    // Move mono forward past initial gap and simulate Dark Wake after 3h sleep.
    clock.advance_awake(Duration::from_secs(5 * 60));
    let _ = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    // Reset state to due + simulate sleep wake.
    state.checked_at_ms = Some(T0);
    state.next_due_at_ms = Some(T0 + 3_600 * 1_000);
    clock.sleep_unix(Duration::from_secs(3 * 3_600));

    let wake_action = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    let SchedulerAction::Wait { delay: grace, .. } = wake_action else {
        panic!("expected wake grace wait, got {wake_action:?}");
    };
    clock.advance_awake(grace);
    assert_eq!(
        sched.evaluate(
            CheckTrigger::ScheduledTimer,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: false }
    );

    // 3 in-memory retries: 5s -> 15s -> 45s with ZERO disk writes and preserved latest_version.
    for expected_delay in [
        Duration::from_secs(5),
        Duration::from_secs(15),
        Duration::from_secs(45),
    ] {
        let outcome = sched.record_failure(
            &mut state,
            CheckErrorKind::TransientOffline,
            "dns lookup failed",
            clock.wall_now_ms(),
            clock.mono_now(),
            false,
        );
        assert!(!outcome.should_persist, "rapid retries must not write disk");
        assert_eq!(outcome.retry_after, Some(expected_delay));
        assert_eq!(state.latest_version.as_deref(), Some("0.1.5"));
        assert_eq!(state.backoff_until_ms, None);

        clock.advance_awake(expected_delay);
        assert_eq!(
            sched.evaluate(
                CheckTrigger::ScheduledTimer,
                &mut state,
                clock.wall_now_ms(),
                clock.mono_now()
            ),
            SchedulerAction::RunCheck { is_manual: false }
        );
    }

    // 4th attempt fails -> episode exhausted -> persists 15m TransientOffline cooldown.
    let exhausted = sched.record_failure(
        &mut state,
        CheckErrorKind::TransientOffline,
        "network unreachable",
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    assert!(exhausted.should_persist);
    assert_eq!(exhausted.retry_after, None);
    assert_eq!(state.backoff_kind, Some(CheckBackoffKind::TransientOffline));
    assert_eq!(
        state.backoff_until_ms,
        Some(clock.wall_now_ms() + 15 * 60 * 1_000)
    );
    assert_eq!(state.consecutive_errors, 1);
    assert_eq!(state.latest_version.as_deref(), Some("0.1.5"));
    assert_eq!(
        state.last_check_error.as_deref(),
        Some("network unreachable")
    );

    // Normal heartbeat during 15m cooldown stays Idle.
    clock.advance_awake(Duration::from_secs(60));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Heartbeat,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Idle
    );

    // Later user opens lid (past 120s wake-episode cooldown) -> TransientOffline cleared!
    clock.sleep_unix(Duration::from_secs(5 * 60));
    let resumed = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    assert!(matches!(resumed, SchedulerAction::Wait { .. }));
    assert_eq!(state.backoff_until_ms, None);
    assert_eq!(state.backoff_kind, None);
}

#[test]
fn ntp_backward_jump_two_hours_and_three_years_clamps_unconditionally() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 5_000);

    // 1. Backward -3y jump while app was closed (startup load: delta_wall == 0).
    let three_years_ms = 3 * 365 * 86_400 * 1_000u64;
    let mut loaded_from_future = UpdateState {
        schema_version: UPDATE_STATE_SCHEMA_VERSION,
        install_channel: InstallChannel::Direct,
        checked_at_ms: Some(T0 + three_years_ms),
        next_due_at_ms: Some(T0 + three_years_ms + 3_600 * 1_000),
        backoff_until_ms: Some(T0 + three_years_ms + 15 * 60 * 1_000),
        backoff_kind: Some(CheckBackoffKind::UpstreamError),
        ..UpdateState::new(InstallChannel::Direct)
    };
    assert!(sched.clamp_future_timestamps(&mut loaded_from_future, T0));
    assert_eq!(loaded_from_future.next_due_at_ms, Some(T0 + 3_600 * 1_000));
    assert_eq!(
        loaded_from_future.backoff_until_ms,
        Some(T0 + 15 * 60 * 1_000)
    );
    // checked_at_ms is > wall + 5m so is_due is true once backoff expires.
    assert!(sched.is_due(&loaded_from_future, T0));

    // 2. Live backward -2h NTP jump is NOT classified as SleepWake and clamps deadlines.
    let mut live_state = UpdateState::new(InstallChannel::Npx);
    sched.record_success_200(
        &mut live_state,
        "0.1.0".to_string(),
        None,
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    clock.advance_awake(Duration::from_secs(2 * 60));
    clock.jump_wall(-(2 * 3_600 * 1_000));
    let now_after_jump = clock.wall_now_ms();
    let action = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut live_state,
        now_after_jump,
        clock.mono_now(),
    );
    assert!(matches!(
        sched.last_observation(),
        ClockObservation::BackwardNtpJump { .. }
    ));
    assert!(!sched.last_observation().is_sleep_wake());
    // next_due_at_ms (T0 + 1h) was > (T0 - 2h + 71m), so it was clamped to now + 1h.
    assert_eq!(
        live_state.next_due_at_ms,
        Some(now_after_jump + 3_600 * 1_000)
    );
    // checked_at_ms (T0) is > now + 5m, and mono gap >= 60s, so check runs immediately!
    assert_eq!(action, SchedulerAction::RunCheck { is_manual: false });
}

#[test]
fn ntp_forward_24h_flapping_every_31s_cannot_loop_retries_or_storm_registry() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 0); // wake grace = 5s, retry = 4s/12s/36s
    let mut state = UpdateState::new(InstallChannel::Npx);

    // Start with stale state and run initial flap at t = 31s.
    clock.advance_awake(Duration::from_secs(31));
    clock.jump_wall(24 * 3_600 * 1_000);

    let a1 = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    assert_eq!(
        a1,
        SchedulerAction::Wait {
            delay: Duration::from_secs(5),
            until_mono: Duration::from_secs(36),
        }
    );

    // Advance to t=36s -> attempt #1 fails transiently -> schedules retry #1 at t=40s.
    clock.advance_awake(Duration::from_secs(5));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::ScheduledTimer,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: false }
    );
    let r1 = sched.record_failure(
        &mut state,
        CheckErrorKind::TransientOffline,
        "offline",
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    assert!(!r1.should_persist);
    let retry1_until = r1.retry_until_mono.unwrap();

    // Another +24h NTP flap 2s later does NOT reset the active retry episode or timer!
    clock.advance_awake(Duration::from_secs(2));
    clock.jump_wall(24 * 3_600 * 1_000);
    let during_episode = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    assert_eq!(
        during_episode,
        SchedulerAction::Wait {
            delay: retry1_until.saturating_sub(clock.mono_now()),
            until_mono: retry1_until,
        }
    );

    // Exhaust all remaining retries (2, 3, and final 4th attempt).
    for _ in 0..3 {
        let wait = sched.next_scheduled_mono().unwrap() - clock.mono_now();
        clock.advance_awake(wait);
        assert_eq!(
            sched.evaluate(
                CheckTrigger::ScheduledTimer,
                &mut state,
                clock.wall_now_ms(),
                clock.mono_now()
            ),
            SchedulerAction::RunCheck { is_manual: false }
        );
        let _ = sched.record_failure(
            &mut state,
            CheckErrorKind::TransientOffline,
            "offline",
            clock.wall_now_ms(),
            clock.mono_now(),
            false,
        );
    }
    assert_eq!(state.backoff_kind, Some(CheckBackoffKind::TransientOffline));
    assert!(!sched.is_wake_episode_active());

    // Flap +24h again while still inside the 120s wake-episode cooldown (episode began at t=31s).
    // Current mono is 36 + 4 + 12 + 36 = 88s. Advance 31s -> 119s (119 - 31 = 88s < 120s).
    clock.advance_awake(Duration::from_secs(31));
    clock.jump_wall(24 * 3_600 * 1_000);
    // Set backoff_until_ms past the jumped wall clock to simulate repeated flapping before cooldown expires.
    state.backoff_until_ms = Some(clock.wall_now_ms() + 15 * 60 * 1_000);
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Heartbeat,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Idle,
        "NTP flap within 120s wake-episode cooldown must not clear TransientOffline or start a new episode"
    );
    assert_eq!(state.backoff_kind, Some(CheckBackoffKind::TransientOffline));
}

#[test]
fn status_304_preserves_version_refreshes_deadline_and_clears_errors() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 5_000);
    let mut state = UpdateState::new(InstallChannel::Direct);

    sched.record_success_200(
        &mut state,
        "0.2.0".to_string(),
        Some("W/\"etag-old\""),
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    assert_eq!(conditional_etag_for_request(&state), Some("W/\"etag-old\""));

    // Inject a prior error to prove 304 clears error/backoff state.
    state.consecutive_errors = 2;
    state.last_check_error = Some("transient".to_string());
    state.backoff_until_ms = Some(T0 + 900_000);
    state.backoff_kind = Some(CheckBackoffKind::TransientOffline);

    clock.advance_awake(Duration::from_secs(3_600));
    let t1 = clock.wall_now_ms();
    sched.record_success_304(
        &mut state,
        Some("\"etag-new\""),
        t1,
        clock.mono_now(),
        false,
    );

    assert_eq!(state.latest_version.as_deref(), Some("0.2.0"));
    assert_eq!(state.checked_at_ms, Some(t1));
    assert_eq!(state.next_due_at_ms, Some(t1 + 3_600 * 1_000));
    assert_eq!(state.etag.as_deref(), Some("\"etag-new\""));
    assert_eq!(state.etag_channel, Some(InstallChannel::Direct));
    assert_eq!(state.consecutive_errors, 0);
    assert_eq!(state.last_check_error, None);
    assert_eq!(state.backoff_until_ms, None);
    assert_eq!(state.backoff_kind, None);

    // Guard: never emit If-None-Match if latest_version is None or etag_channel mismatches.
    let mut no_ver = state.clone();
    no_ver.latest_version = None;
    assert_eq!(conditional_etag_for_request(&no_ver), None);

    let mut wrong_ch = state.clone();
    wrong_ch.etag_channel = Some(InstallChannel::Npx);
    assert_eq!(conditional_etag_for_request(&wrong_ch), None);
}

#[test]
fn rate_limit_403_429_clamps_60s_to_24h_and_is_not_cleared_on_wake_or_online() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 5_000);
    let mut state = UpdateState::new(InstallChannel::Direct);

    // Parsing: delta-seconds, RFC 7231 HTTP-date, X-RateLimit-Reset epoch seconds.
    assert_eq!(
        parse_rate_limit_delay(Some("120"), None, T0),
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        parse_rate_limit_delay(Some("Thu, 09 Oct 2025 09:03:20 GMT"), None, T0),
        Some(Duration::from_secs(600))
    );
    assert_eq!(
        parse_rate_limit_delay(None, Some(&((T0 / 1_000) + 1_800).to_string()), T0),
        Some(Duration::from_secs(1_800))
    );
    // Unparseable Retry-After falls back to X-RateLimit-Reset.
    assert_eq!(
        parse_rate_limit_delay(Some("invalid"), Some(&((T0 / 1_000) + 900).to_string()), T0),
        Some(Duration::from_secs(900))
    );

    // Clamping: 5s -> 60s min; 48h -> 24h max; None -> 1h fallback.
    let min_out = sched.record_failure(
        &mut state,
        CheckErrorKind::RateLimited {
            retry_after: Some(Duration::from_secs(5)),
        },
        "HTTP 429",
        T0,
        clock.mono_now(),
        false,
    );
    assert!(min_out.should_persist);
    assert_eq!(state.backoff_kind, Some(CheckBackoffKind::RateLimited));
    assert_eq!(state.backoff_until_ms, Some(T0 + 60 * 1_000));

    let max_out = sched.record_failure(
        &mut state,
        CheckErrorKind::RateLimited {
            retry_after: Some(Duration::from_secs(48 * 3_600)),
        },
        "HTTP 403 rate limited",
        T0,
        clock.mono_now(),
        false,
    );
    assert!(max_out.should_persist);
    assert_eq!(state.backoff_until_ms, Some(T0 + 24 * 3_600 * 1_000));

    let default_out = sched.record_failure(
        &mut state,
        CheckErrorKind::RateLimited { retry_after: None },
        "HTTP 429",
        T0,
        clock.mono_now(),
        false,
    );
    assert!(default_out.should_persist);
    assert_eq!(state.backoff_until_ms, Some(T0 + 3_600 * 1_000));

    // Sleep wake + UiWake + UiOnline MUST NOT clear RateLimited backoff!
    clock.advance_awake(Duration::from_secs(3 * 60));
    clock.sleep_unix(Duration::from_secs(10 * 60));
    for trigger in [
        CheckTrigger::Heartbeat,
        CheckTrigger::UiWake,
        CheckTrigger::UiOnline,
    ] {
        assert_eq!(
            sched.evaluate(trigger, &mut state, clock.wall_now_ms(), clock.mono_now()),
            SchedulerAction::Idle,
            "RateLimited backoff must survive {trigger:?}"
        );
        assert_eq!(state.backoff_kind, Some(CheckBackoffKind::RateLimited));
    }

    // UpstreamError ladder: 15m -> 30m -> 1h -> 3h -> 6h -> 6h cap, also never cleared on wake.
    let mut up_state = UpdateState::new(InstallChannel::Npx);
    for expected_mins in [15u64, 30, 60, 180, 360, 360] {
        let out = sched.record_failure(
            &mut up_state,
            CheckErrorKind::UpstreamError,
            "HTTP 503",
            T0,
            clock.mono_now(),
            false,
        );
        assert!(out.should_persist);
        assert_eq!(up_state.backoff_kind, Some(CheckBackoffKind::UpstreamError));
        assert_eq!(
            up_state.backoff_until_ms,
            Some(T0 + expected_mins * 60 * 1_000)
        );
    }
    clock.sleep_unix(Duration::from_secs(5 * 60));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Heartbeat,
            &mut up_state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Idle
    );
    assert_eq!(up_state.backoff_kind, Some(CheckBackoffKind::UpstreamError));
}

#[test]
fn manual_cooldown_is_60s_after_success_and_5s_after_error_and_preempts_wake_grace() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 0);
    let mut state = UpdateState::new(InstallChannel::Npx);

    // Manual check fails transiently -> 5s anti-double-click guard (NOT 60s), persists error.
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Manual,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: true }
    );
    let err_out = sched.record_failure(
        &mut state,
        CheckErrorKind::TransientOffline,
        "connection refused",
        clock.wall_now_ms(),
        clock.mono_now(),
        true,
    );
    assert!(err_out.should_persist);
    assert_eq!(
        state.last_check_error.as_deref(),
        Some("connection refused")
    );

    clock.advance_awake(Duration::from_secs(2));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Manual,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::ManualCooldown { remaining_secs: 3 }
    );

    clock.advance_awake(Duration::from_secs(3));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Manual,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: true }
    );

    // Manual check succeeds -> full 60s manual cooldown.
    sched.record_success_200(
        &mut state,
        "0.2.0".to_string(),
        None,
        clock.wall_now_ms(),
        clock.mono_now(),
        true,
    );
    clock.advance_awake(Duration::from_secs(10));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Manual,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::ManualCooldown { remaining_secs: 50 }
    );

    // After 60s, manual check preempts an active wake-grace timer immediately.
    clock.advance_awake(Duration::from_secs(60));
    clock.sleep_unix(Duration::from_secs(2 * 3_600));
    assert!(matches!(
        sched.evaluate(
            CheckTrigger::Heartbeat,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Wait { .. }
    ));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Manual,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: true }
    );
    assert_eq!(sched.next_scheduled_mono(), None);
}

#[test]
fn merge_update_state_preserves_disk_channel_clears_etag_and_protects_last_upgrade() {
    // 1. Disk channel changed externally (e.g. `install --channel uvx`) while local checked `npx`.
    //    Disk channel wins, stale npx version/etag are discarded, and uvx stays due!
    let disk_switched = UpdateState::new(InstallChannel::Uvx);
    let mut local_npx = UpdateState::new(InstallChannel::Npx);
    local_npx.checked_at_ms = Some(T0 + 5_000);
    local_npx.next_due_at_ms = Some(T0 + 3_605_000);
    local_npx.latest_version = Some("0.2.0".to_string());
    local_npx.etag = Some("\"npx-etag\"".to_string());
    local_npx.etag_channel = Some(InstallChannel::Npx);

    let merged = merge_update_state(Some(disk_switched), local_npx);
    assert_eq!(merged.install_channel, InstallChannel::Uvx);
    assert_eq!(merged.checked_at_ms, None);
    assert_eq!(merged.next_due_at_ms, None);
    assert_eq!(merged.latest_version, None);
    assert_eq!(merged.etag, None);
    assert_eq!(merged.etag_channel, None);

    // 2. Same channel: disk has active Upgrading record; local check completion preserves it!
    let mut disk_upgrading = UpdateState::new(InstallChannel::Npx);
    disk_upgrading.last_upgrade = Some(LastUpgradeRecord {
        target_version: "0.2.0".to_string(),
        started_at_ms: T0 + 1_000,
        finished_at_ms: None,
        outcome: UpgradeOutcome::Upgrading,
        error: None,
    });
    let mut local_check = UpdateState::new(InstallChannel::Npx);
    local_check.checked_at_ms = Some(T0 + 2_000);
    local_check.latest_version = Some("0.2.0".to_string());
    local_check.etag = Some("\"e2\"".to_string());
    local_check.etag_channel = Some(InstallChannel::Npx);

    let merged_up = merge_update_state(Some(disk_upgrading.clone()), local_check);
    assert_eq!(merged_up.latest_version.as_deref(), Some("0.2.0"));
    assert_eq!(
        merged_up.last_upgrade.as_ref().map(|u| u.outcome),
        Some(UpgradeOutcome::Upgrading)
    );

    // 3. Transitioning that exact `started_at_ms` from Upgrading -> Succeeded is allowed.
    let mut local_finish = disk_upgrading.clone();
    local_finish.last_upgrade = Some(LastUpgradeRecord {
        target_version: "0.2.0".to_string(),
        started_at_ms: T0 + 1_000,
        finished_at_ms: Some(T0 + 8_000),
        outcome: UpgradeOutcome::Succeeded,
        error: None,
    });
    let merged_done = merge_update_state(Some(disk_upgrading), local_finish);
    assert_eq!(
        merged_done.last_upgrade.as_ref().map(|u| u.outcome),
        Some(UpgradeOutcome::Succeeded)
    );

    // 4. Disk has strictly newer `started_at_ms` -> disk wins over older local `last_upgrade`.
    let mut disk_newer = UpdateState::new(InstallChannel::Npx);
    disk_newer.last_upgrade = Some(LastUpgradeRecord {
        target_version: "0.3.0".to_string(),
        started_at_ms: T0 + 50_000,
        finished_at_ms: Some(T0 + 55_000),
        outcome: UpgradeOutcome::Succeeded,
        error: None,
    });
    let mut local_older = UpdateState::new(InstallChannel::Npx);
    local_older.last_upgrade = Some(LastUpgradeRecord {
        target_version: "0.2.0".to_string(),
        started_at_ms: T0 + 10_000,
        finished_at_ms: Some(T0 + 15_000),
        outcome: UpgradeOutcome::Failed,
        error: Some("old err".to_string()),
    });
    let merged_newer = merge_update_state(Some(disk_newer), local_older);
    assert_eq!(
        merged_newer
            .last_upgrade
            .as_ref()
            .map(|u| u.target_version.as_str()),
        Some("0.3.0")
    );

    // 5. Clearing latest_version always clears etag and etag_channel.
    let mut cleared = UpdateState::new(InstallChannel::Direct);
    cleared.latest_version = None;
    cleared.etag = Some("\"orphan\"".to_string());
    cleared.etag_channel = Some(InstallChannel::Direct);
    let merged_cleared = merge_update_state(None, cleared);
    assert_eq!(merged_cleared.etag, None);
    assert_eq!(merged_cleared.etag_channel, None);

    // 6. Same channel: disk has a newer successful check while local only updates last_upgrade ->
    //    preserve disk's newer latest_version/checked_at_ms/etag alongside local's last_upgrade.
    let mut disk_fresh = UpdateState::new(InstallChannel::Npx);
    disk_fresh.checked_at_ms = Some(T0 + 20_000);
    disk_fresh.next_due_at_ms = Some(T0 + 3_620_000);
    disk_fresh.latest_version = Some("0.4.0".to_string());
    disk_fresh.etag = Some("\"fresh-etag\"".to_string());
    disk_fresh.etag_channel = Some(InstallChannel::Npx);

    let mut local_stale_with_upgrade = UpdateState::new(InstallChannel::Npx);
    local_stale_with_upgrade.checked_at_ms = Some(T0 + 1_000);
    local_stale_with_upgrade.latest_version = Some("0.2.0".to_string());
    local_stale_with_upgrade.last_upgrade = Some(LastUpgradeRecord {
        target_version: "0.4.0".to_string(),
        started_at_ms: T0 + 25_000,
        finished_at_ms: None,
        outcome: UpgradeOutcome::Upgrading,
        error: None,
    });
    let merged_fresh = merge_update_state(Some(disk_fresh), local_stale_with_upgrade);
    assert_eq!(merged_fresh.latest_version.as_deref(), Some("0.4.0"));
    assert_eq!(merged_fresh.checked_at_ms, Some(T0 + 20_000));
    assert_eq!(merged_fresh.etag.as_deref(), Some("\"fresh-etag\""));
    assert_eq!(
        merged_fresh.last_upgrade.as_ref().map(|u| u.outcome),
        Some(UpgradeOutcome::Upgrading)
    );

    // 7. Equal checked_at_ms (both None or both T0): disk's newer last_attempt_at_ms
    //    (e.g., RateLimited) is preserved rather than clobbered by an older local attempt.
    let mut disk_rate_limited = UpdateState::new(InstallChannel::Direct);
    disk_rate_limited.last_attempt_at_ms = Some(T0 + 2_000);
    disk_rate_limited.backoff_kind = Some(CheckBackoffKind::RateLimited);
    disk_rate_limited.backoff_until_ms = Some(T0 + 3_602_000);
    disk_rate_limited.consecutive_errors = 1;
    disk_rate_limited.last_check_error = Some("HTTP 429".to_string());

    let mut local_older_offline = UpdateState::new(InstallChannel::Direct);
    local_older_offline.last_attempt_at_ms = Some(T0 + 1_800);
    local_older_offline.backoff_kind = Some(CheckBackoffKind::TransientOffline);
    local_older_offline.backoff_until_ms = Some(T0 + 901_800);
    local_older_offline.consecutive_errors = 1;
    local_older_offline.last_check_error = Some("offline".to_string());
    local_older_offline.last_upgrade = Some(LastUpgradeRecord {
        target_version: "0.4.0".to_string(),
        started_at_ms: T0 + 2_500,
        finished_at_ms: None,
        outcome: UpgradeOutcome::Upgrading,
        error: None,
    });

    let merged_backoff = merge_update_state(Some(disk_rate_limited), local_older_offline);
    assert_eq!(
        merged_backoff.backoff_kind,
        Some(CheckBackoffKind::RateLimited)
    );
    assert_eq!(merged_backoff.backoff_until_ms, Some(T0 + 3_602_000));
    assert_eq!(merged_backoff.last_attempt_at_ms, Some(T0 + 2_000));
    assert_eq!(merged_backoff.last_check_error.as_deref(), Some("HTTP 429"));
    assert_eq!(
        merged_backoff.last_upgrade.as_ref().map(|u| u.outcome),
        Some(UpgradeOutcome::Upgrading)
    );
}

#[test]
fn manual_cooldown_after_sleep_does_not_swallow_sleep_wake_observation() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 0);
    let mut state = UpdateState::new(InstallChannel::Npx);

    // Run a manual check that fails transiently, persisting a 15m TransientOffline backoff
    // and arming the 5s manual error cooldown.
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Manual,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: true }
    );
    let _ = sched.record_failure(
        &mut state,
        CheckErrorKind::TransientOffline,
        "offline",
        clock.wall_now_ms(),
        clock.mono_now(),
        true,
    );
    assert_eq!(state.backoff_kind, Some(CheckBackoffKind::TransientOffline));

    // Sleep 10m on Unix (mono pauses at 0s -> still within 5s manual cooldown, wall +10m < 15m backoff).
    clock.sleep_unix(Duration::from_secs(10 * 60));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Manual,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::ManualCooldown { remaining_secs: 5 }
    );

    // Next heartbeat MUST still observe SleepWakeUnix and clear TransientOffline backoff!
    let wake_action = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    );
    assert!(matches!(
        sched.last_observation(),
        ClockObservation::SleepWakeUnix { .. }
    ));
    assert!(matches!(wake_action, SchedulerAction::Wait { .. }));
    assert_eq!(state.backoff_kind, None);
    assert_eq!(state.backoff_until_ms, None);
}

#[test]
fn awake_heartbeat_retry_episode_updates_last_wake_episode_mono_cooldown() {
    let clock = FakeClock::new(T0);
    let mut sched = deterministic_scheduler(&clock, 5_000); // exact midpoint: 5s, 15s, 45s
    let mut state = UpdateState::new(InstallChannel::Npx);

    // Wake episode #1 at t = 0 succeeds, recording last_wake_episode_mono = Some(0).
    clock.sleep_unix(Duration::from_secs(2 * 3_600));
    let SchedulerAction::Wait { delay, .. } = sched.evaluate(
        CheckTrigger::Heartbeat,
        &mut state,
        clock.wall_now_ms(),
        clock.mono_now(),
    ) else {
        panic!("expected wake grace");
    };
    clock.advance_awake(delay);
    assert_eq!(
        sched.evaluate(
            CheckTrigger::ScheduledTimer,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: false }
    );
    sched.record_success_200(
        &mut state,
        "0.1.0".to_string(),
        None,
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );

    // Advance awake 1h via normal 60s heartbeats (past TTL and far past t=0's 120s cooldown)
    // so the 60th normal awake heartbeat triggers an immediate check without a sleep-wake.
    for _ in 0..59 {
        clock.advance_awake(Duration::from_secs(60));
        assert_eq!(
            sched.evaluate(
                CheckTrigger::Heartbeat,
                &mut state,
                clock.wall_now_ms(),
                clock.mono_now()
            ),
            SchedulerAction::Idle
        );
    }
    clock.advance_awake(Duration::from_secs(60));
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Heartbeat,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::RunCheck { is_manual: false }
    );
    assert_eq!(sched.last_observation(), ClockObservation::Normal);

    // Exhaust the 4-attempt transient retry ladder starting from this awake heartbeat (~65s).
    for _ in 0..3 {
        let out = sched.record_failure(
            &mut state,
            CheckErrorKind::TransientOffline,
            "offline",
            clock.wall_now_ms(),
            clock.mono_now(),
            false,
        );
        assert!(!out.should_persist);
        clock.advance_awake(out.retry_after.unwrap());
        assert_eq!(
            sched.evaluate(
                CheckTrigger::ScheduledTimer,
                &mut state,
                clock.wall_now_ms(),
                clock.mono_now()
            ),
            SchedulerAction::RunCheck { is_manual: false }
        );
    }
    let exhausted = sched.record_failure(
        &mut state,
        CheckErrorKind::TransientOffline,
        "offline",
        clock.wall_now_ms(),
        clock.mono_now(),
        false,
    );
    assert!(exhausted.should_persist);
    assert_eq!(state.backoff_kind, Some(CheckBackoffKind::TransientOffline));

    // 5s later (only ~70s after the awake retry episode started, < 120s cooldown), an NTP
    // +24h forward flap must NOT clear TransientOffline using stale t=0 wake_episode_mono.
    clock.advance_awake(Duration::from_secs(5));
    clock.jump_wall(24 * 3_600 * 1_000);
    state.backoff_until_ms = Some(clock.wall_now_ms() + 15 * 60 * 1_000);
    assert_eq!(
        sched.evaluate(
            CheckTrigger::Heartbeat,
            &mut state,
            clock.wall_now_ms(),
            clock.mono_now()
        ),
        SchedulerAction::Idle
    );
    assert_eq!(state.backoff_kind, Some(CheckBackoffKind::TransientOffline));
}

#[test]
fn sanitize_check_error_strips_controls_and_caps_at_200_chars() {
    let noisy = format!("line1\r\n\t\x1b[31merr\0detail {}", "x".repeat(300));
    let cleaned = sanitize_check_error(&noisy);
    assert!(cleaned.chars().count() <= MAX_CHECK_ERROR_CHARS);
    assert!(!cleaned.chars().any(|c| c.is_control()));
    assert!(cleaned.starts_with("line1"));
}
