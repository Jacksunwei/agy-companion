use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::provider::{OpenCodeGoProvider, OpenCodeGoUsage};
use crate::ProviderError;

/// Healthy in-memory TTL for OpenCode Go `/v1/usage` snapshots.
pub const OPENCODE_GO_USAGE_TTL: Duration = Duration::from_secs(60);
/// Shorter retry window after transient OpenCode Go `/v1/usage` errors or timeouts.
pub const OPENCODE_GO_USAGE_ERROR_TTL: Duration = Duration::from_secs(15);

const DEFAULT_BOUNDED_REFRESH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeGoUsageSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<OpenCodeGoUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_utc: Option<u64>,
    pub stale: bool,
    pub last_failed: bool,
}

#[derive(Debug, Default)]
struct UsageCacheState {
    usage: Option<OpenCodeGoUsage>,
    fetched_at_ms: Option<u64>,
    last_failed: bool,
    generation: u64,
}

/// Lazy, in-memory, single-flight wall-clock TTL cache for OpenCode Go `/v1/usage` windows.
#[derive(Debug)]
pub struct OpenCodeGoUsageCache {
    ttl: Duration,
    error_ttl: Duration,
    single_flight: tokio::sync::Mutex<()>,
    state: Mutex<UsageCacheState>,
}

impl Default for OpenCodeGoUsageCache {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeGoUsageCache {
    pub fn new() -> Self {
        Self::with_ttls(OPENCODE_GO_USAGE_TTL, OPENCODE_GO_USAGE_ERROR_TTL)
    }

    pub fn with_ttls(ttl: Duration, error_ttl: Duration) -> Self {
        Self {
            ttl,
            error_ttl,
            single_flight: tokio::sync::Mutex::new(()),
            state: Mutex::new(UsageCacheState::default()),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, UsageCacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn invalidate(&self) {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.usage = None;
        state.fetched_at_ms = None;
        state.last_failed = false;
    }

    pub fn record_success(&self, usage: OpenCodeGoUsage) {
        self.record_success_at(usage, current_epoch_ms());
    }

    pub(crate) fn record_success_at(&self, usage: OpenCodeGoUsage, now_ms: u64) {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.usage = Some(usage);
        state.fetched_at_ms = Some(now_ms);
        state.last_failed = false;
    }

    pub fn record_error(&self) {
        self.record_error_at(current_epoch_ms());
    }

    pub(crate) fn record_error_at(&self, now_ms: u64) {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.fetched_at_ms = Some(now_ms);
        state.last_failed = true;
    }

    pub fn record_auth_expired(&self) {
        let now_ms = current_epoch_ms();
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.usage = None;
        state.fetched_at_ms = Some(now_ms);
        state.last_failed = true;
    }

    pub fn snapshot(&self) -> OpenCodeGoUsageSnapshot {
        self.snapshot_at(current_epoch_ms())
    }

    pub(crate) fn snapshot_at(&self, now_ms: u64) -> OpenCodeGoUsageSnapshot {
        let state = self.lock_state();
        self.snapshot_from_state(&state, now_ms)
    }

    pub async fn get_or_refresh(&self, provider: &OpenCodeGoProvider) -> OpenCodeGoUsageSnapshot {
        self.get_or_refresh_bounded(provider, DEFAULT_BOUNDED_REFRESH_TIMEOUT)
            .await
    }

    pub async fn get_or_refresh_bounded(
        &self,
        provider: &OpenCodeGoProvider,
        timeout: Duration,
    ) -> OpenCodeGoUsageSnapshot {
        let now_ms = current_epoch_ms();
        {
            let state = self.lock_state();
            if self.is_active_ttl_fresh(&state, now_ms) {
                return self.snapshot_from_state(&state, now_ms);
            }
        }

        let _flight = self.single_flight.lock().await;
        let now_after_lock = current_epoch_ms();
        let start_gen = {
            let state = self.lock_state();
            if self.is_active_ttl_fresh(&state, now_after_lock) {
                return self.snapshot_from_state(&state, now_after_lock);
            }
            state.generation
        };

        let result = tokio::time::timeout(timeout, provider.fetch_usage()).await;
        let finish_ms = current_epoch_ms();
        let mut state = self.lock_state();
        if state.generation == start_gen {
            match result {
                Ok(Ok(usage)) => {
                    state.usage = Some(usage);
                    state.fetched_at_ms = Some(finish_ms);
                    state.last_failed = false;
                }
                Ok(Err(ProviderError::NotAuthenticated(_))) => {
                    state.usage = None;
                    state.fetched_at_ms = Some(finish_ms);
                    state.last_failed = false;
                }
                Ok(Err(ProviderError::AuthExpired(_))) => {
                    state.usage = None;
                    state.fetched_at_ms = Some(finish_ms);
                    state.last_failed = true;
                }
                Ok(Err(_)) | Err(_) => {
                    state.fetched_at_ms = Some(finish_ms);
                    state.last_failed = true;
                }
            }
        }
        self.snapshot_from_state(&state, finish_ms)
    }

    fn is_active_ttl_fresh(&self, state: &UsageCacheState, now_ms: u64) -> bool {
        let active_ttl = if state.last_failed {
            self.error_ttl
        } else {
            self.ttl
        };
        state
            .fetched_at_ms
            .is_some_and(|at_ms| is_epoch_fresh(at_ms, now_ms, active_ttl))
    }

    fn snapshot_from_state(&self, state: &UsageCacheState, now_ms: u64) -> OpenCodeGoUsageSnapshot {
        let fresh_healthy = !state.last_failed
            && state
                .fetched_at_ms
                .is_some_and(|at_ms| is_epoch_fresh(at_ms, now_ms, self.ttl));
        OpenCodeGoUsageSnapshot {
            usage: state.usage.clone(),
            observed_at_utc: state.fetched_at_ms.map(|ms| ms / 1_000),
            stale: !fresh_healthy,
            last_failed: state.last_failed,
        }
    }
}

fn current_epoch_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn is_epoch_fresh(fetched_at_ms: u64, now_ms: u64, ttl: Duration) -> bool {
    let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    now_ms >= fetched_at_ms && (now_ms - fetched_at_ms) < ttl_ms
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use companion_core::{OpenCodeGoConfig, OpenCodeGoCredentials};
    use tokio::net::TcpListener;

    use super::*;
    use crate::opencode_go::OpenCodeGoUsageWindow;

    #[test]
    fn snapshot_tracks_cold_fresh_expired_and_backward_clock_jump() {
        let cache =
            OpenCodeGoUsageCache::with_ttls(Duration::from_secs(60), Duration::from_secs(15));
        let cold = cache.snapshot_at(100_000);
        assert_eq!(cold.usage, None);
        assert_eq!(cold.observed_at_utc, None);
        assert!(cold.stale);
        assert!(!cold.last_failed);

        let sample = OpenCodeGoUsage {
            rolling: Some(OpenCodeGoUsageWindow {
                status: "ok".to_string(),
                percent: 40,
                resets_at: None,
            }),
            weekly: None,
            monthly: None,
        };
        cache.record_success_at(sample.clone(), 100_000);

        let fresh = cache.snapshot_at(159_999);
        assert_eq!(fresh.usage, Some(sample.clone()));
        assert_eq!(fresh.observed_at_utc, Some(100));
        assert!(!fresh.stale);
        assert!(!fresh.last_failed);

        let expired = cache.snapshot_at(160_000);
        assert_eq!(expired.usage, Some(sample.clone()));
        assert!(expired.stale);
        assert!(!expired.last_failed);

        let backward_jump = cache.snapshot_at(99_000);
        assert!(
            backward_jump.stale,
            "backward clock jump must mark snapshot stale"
        );

        cache.record_error_at(160_000);
        let errored = cache.snapshot_at(165_000);
        assert_eq!(errored.usage, Some(sample));
        assert!(errored.stale);
        assert!(errored.last_failed);

        cache.invalidate();
        let cleared = cache.snapshot_at(165_000);
        assert_eq!(cleared.usage, None);
        assert_eq!(cleared.observed_at_utc, None);
        assert!(cleared.stale);
        assert!(!cleared.last_failed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn single_flight_caches_healthy_preserves_stale_on_error_and_respects_invalidate() {
        let hits = Arc::new(AtomicUsize::new(0));
        let mode = Arc::new(std::sync::Mutex::new("ok"));
        let hits_c = Arc::clone(&hits);
        let mode_c = Arc::clone(&mode);

        let app = Router::new().route(
            "/v1/usage",
            get(move || {
                let hits = Arc::clone(&hits_c);
                let mode = Arc::clone(&mode_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let m = *mode.lock().unwrap();
                    match m {
                        "ok" => (
                            StatusCode::OK,
                            r#"{"usage":{"rolling":{"status":"ok","percent":25},"weekly":{"status":"ok","percent":10}}}"#,
                        )
                            .into_response(),
                        "500" => (StatusCode::INTERNAL_SERVER_ERROR, "err").into_response(),
                        "401" => (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
                        _ => {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            (
                                StatusCode::OK,
                                r#"{"usage":{"rolling":{"status":"ok","percent":99}}}"#,
                            )
                                .into_response()
                        }
                    }
                }
            }),
        );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let cfg = OpenCodeGoConfig {
            base_url: format!("http://{addr}"),
            ..OpenCodeGoConfig::default()
        };
        let creds = OpenCodeGoCredentials::parse("sk-ocgo-test-123456").unwrap();
        let provider = OpenCodeGoProvider::from_config_with_credentials(
            &cfg,
            Some(creds),
            Duration::from_secs(2),
        )
        .unwrap();

        let cache = Arc::new(OpenCodeGoUsageCache::new());
        let (s1, s2, s3) = tokio::join!(
            cache.get_or_refresh_bounded(&provider, Duration::from_secs(2)),
            cache.get_or_refresh_bounded(&provider, Duration::from_secs(2)),
            cache.get_or_refresh_bounded(&provider, Duration::from_secs(2)),
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "single-flight must coalesce"
        );
        assert!(!s1.stale);
        assert!(!s1.last_failed);
        assert_eq!(
            s1.usage
                .as_ref()
                .and_then(|u| u.rolling.as_ref())
                .map(|w| w.percent),
            Some(25)
        );
        assert_eq!(s1.usage, s2.usage);
        assert_eq!(s2.usage, s3.usage);

        // Cached hit does not hit network.
        let cached = cache
            .get_or_refresh_bounded(&provider, Duration::from_secs(2))
            .await;
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(!cached.stale);

        // Force expiry via short-TTL cache, test 500 preserves prior usage with last_failed=true.
        let short =
            OpenCodeGoUsageCache::with_ttls(Duration::from_millis(1), Duration::from_secs(15));
        let ok_snap = short
            .get_or_refresh_bounded(&provider, Duration::from_secs(2))
            .await;
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(!ok_snap.stale);
        tokio::time::sleep(Duration::from_millis(5)).await;
        *mode.lock().unwrap() = "500";
        let err_snap = short
            .get_or_refresh_bounded(&provider, Duration::from_secs(2))
            .await;
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert!(err_snap.stale);
        assert!(err_snap.last_failed);
        assert_eq!(
            err_snap.usage, ok_snap.usage,
            "transient 500 must preserve stale usage"
        );

        // Timeout bounds caller cleanly.
        let timed = OpenCodeGoUsageCache::new();
        *mode.lock().unwrap() = "slow";
        let timeout_snap = timed
            .get_or_refresh_bounded(&provider, Duration::from_millis(20))
            .await;
        assert!(timeout_snap.stale);
        assert!(timeout_snap.last_failed);
        assert_eq!(timeout_snap.usage, None);

        // 401 clears any stale usage and flags last_failed.
        let auth_cache =
            OpenCodeGoUsageCache::with_ttls(Duration::from_millis(1), Duration::from_secs(15));
        auth_cache.record_success_at(ok_snap.usage.clone().unwrap(), 1);
        *mode.lock().unwrap() = "401";
        let auth_snap = auth_cache
            .get_or_refresh_bounded(&provider, Duration::from_secs(2))
            .await;
        assert!(auth_snap.stale);
        assert!(auth_snap.last_failed);
        assert_eq!(auth_snap.usage, None);

        handle.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn invalidate_while_refresh_in_flight_discards_stale_writeback() {
        use tokio::sync::Notify;

        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let started_c = Arc::clone(&started);
        let release_c = Arc::clone(&release);

        let app = Router::new().route(
            "/v1/usage",
            get(move || {
                let started = Arc::clone(&started_c);
                let release = Arc::clone(&release_c);
                async move {
                    started.notify_one();
                    release.notified().await;
                    (
                        StatusCode::OK,
                        r#"{"usage":{"rolling":{"status":"ok","percent":88}}}"#,
                    )
                }
            }),
        );
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let cfg = OpenCodeGoConfig {
            base_url: format!("http://{addr}"),
            ..OpenCodeGoConfig::default()
        };
        let creds = OpenCodeGoCredentials::parse("sk-ocgo-test-123456").unwrap();
        let provider = OpenCodeGoProvider::from_config_with_credentials(
            &cfg,
            Some(creds),
            Duration::from_secs(2),
        )
        .unwrap();

        let cache = Arc::new(OpenCodeGoUsageCache::new());
        let cache_task = Arc::clone(&cache);
        let inflight = tokio::spawn(async move {
            cache_task
                .get_or_refresh_bounded(&provider, Duration::from_secs(2))
                .await
        });

        started.notified().await;
        cache.invalidate();
        release.notify_one();

        let returned = inflight.await.unwrap();
        assert_eq!(returned.usage, None);
        assert_eq!(returned.observed_at_utc, None);
        assert!(returned.stale);
        assert!(!returned.last_failed);

        let after = cache.snapshot();
        assert_eq!(after.usage, None);
        assert_eq!(after.observed_at_utc, None);
        assert!(after.stale);
        assert!(!after.last_failed);

        server_handle.abort();
    }
}
