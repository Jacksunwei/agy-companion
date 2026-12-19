use std::io::ErrorKind;
use std::time::{Duration, Instant};

use companion_providers::LoopbackProxyClient;
use companion_proxy::ProxyError;

use crate::CliError;
use crate::daemon::{
    PendingPortStartupLock, PortStartupLockAttempt, PortStartupLockGuard,
    STARTUP_LOCK_POLL_INTERVAL, STARTUP_LOCK_TIMEOUT,
};

pub(super) const REPLACE_STALE_BIND_POLL_INTERVAL: Duration = Duration::from_millis(10);
pub(super) const REPLACE_STALE_BIND_TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const REPLACE_STALE_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
pub(super) const REPLACE_STALE_HEALTH_RETRY_TIMEOUT: Duration = Duration::from_millis(1_500);
pub(super) const REPLACE_STALE_HEALTH_PER_PROBE_TIMEOUT: Duration = Duration::from_millis(750);
pub(super) const REPLACE_STALE_HEALTH_RETRY_INTERVAL: Duration = Duration::from_millis(25);

pub(super) enum StartupLockOutcome {
    Acquired(PortStartupLockGuard),
    ExitClean,
}

pub(super) async fn acquire_port_startup_lock<F>(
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
pub(super) async fn acquire_port_startup_lock_with_timeout<F>(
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

pub(super) enum ReplaceStaleHealthProbe {
    Companion(companion_core::HealthResponse),
    NotCompanion,
    Shutdown,
}

pub(super) async fn probe_stale_companion_health<F>(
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
