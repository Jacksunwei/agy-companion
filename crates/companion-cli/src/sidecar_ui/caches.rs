use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use companion_core::SessionUsage;
use companion_providers::{LsClient, LsError};
use companion_ui::{
    AntigravitySubscription, AntigravitySubscriptionState, CompanionUiServer, OllamaBalanceStatus,
    SettingsSnapshot,
};
use tokio::task::AbortHandle;

/// Short-lived cache for the DB-backed session totals.
///
/// The panel polls every 10 s and a focus change can ask twice in a tick; the TTL only
/// coalesces those bursts. It deliberately does **not** clamp values: a total that falls is
/// a scope bug and must be visible, not averaged away. Entries are per conversation id and
/// bounded, so a long-lived sidecar cannot accumulate them.
pub(super) struct SessionUsageCache {
    ui: Arc<CompanionUiServer>,
    ttl: Duration,
    state: Mutex<SessionUsageCacheState>,
}

#[derive(Default)]
struct SessionUsageCacheState {
    entries: HashMap<String, CachedSessionUsage>,
}

struct CachedSessionUsage {
    fetched_at: Instant,
    value: Option<SessionUsage>,
}

const SESSION_USAGE_TTL: Duration = Duration::from_secs(2);
const MAX_SESSION_USAGE_CACHE_ENTRIES: usize = 64;

impl SessionUsageCache {
    pub(super) fn new(ui: Arc<CompanionUiServer>) -> Self {
        Self::with_ttl(ui, SESSION_USAGE_TTL)
    }

    pub(super) fn with_ttl(ui: Arc<CompanionUiServer>, ttl: Duration) -> Self {
        Self {
            ui,
            ttl,
            state: Mutex::new(SessionUsageCacheState::default()),
        }
    }

    /// Cached totals for `conversation_id`, computing them on a miss.
    ///
    /// A read failure is logged and cached as `None` for the same TTL — the UI labels it
    /// "unavailable", and a broken log must not turn every 10 s poll into another failed
    /// open. No value is ever derived from the fold here.
    pub(super) async fn get(&self, conversation_id: &str) -> Option<SessionUsage> {
        if let Some(cached) = self.fresh(conversation_id) {
            return cached;
        }

        let value = match self.ui.get_session_usage(conversation_id).await {
            Ok(value) => value,
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    conversation_id,
                    "session usage query failed; reporting the log as unavailable"
                );
                None
            }
        };

        self.store(conversation_id, value.clone());
        value
    }

    fn fresh(&self, conversation_id: &str) -> Option<Option<SessionUsage>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .entries
            .get(conversation_id)
            .filter(|entry| entry.fetched_at.elapsed() < self.ttl)
            .map(|entry| entry.value.clone())
    }

    fn store(&self, conversation_id: &str, value: Option<SessionUsage>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.entries.len() >= MAX_SESSION_USAGE_CACHE_ENTRIES {
            state
                .entries
                .retain(|_, entry| entry.fetched_at.elapsed() < self.ttl);
            if state.entries.len() >= MAX_SESSION_USAGE_CACHE_ENTRIES {
                state.entries.clear();
            }
        }
        state.entries.insert(
            conversation_id.to_string(),
            CachedSessionUsage {
                fetched_at: Instant::now(),
                value,
            },
        );
    }
}

pub(super) struct OllamaBalanceCache {
    ui: Arc<CompanionUiServer>,
    single_flight: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<OllamaBalanceCacheState>,
}

#[derive(Default)]
struct OllamaBalanceCacheState {
    generation: u64,
    refreshing: bool,
    in_flight: Option<AbortHandle>,
}

struct RefreshResetGuard {
    cache: Arc<OllamaBalanceCache>,
    generation: u64,
}

impl Drop for RefreshResetGuard {
    fn drop(&mut self) {
        let mut state = self.cache.lock_state();
        if state.generation == self.generation {
            state.refreshing = false;
            state.in_flight = None;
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

impl OllamaBalanceCache {
    pub(super) fn new(ui: Arc<CompanionUiServer>) -> Self {
        Self {
            ui,
            single_flight: Arc::new(tokio::sync::Mutex::new(())),
            state: Mutex::new(OllamaBalanceCacheState::default()),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, OllamaBalanceCacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn invalidate(&self) {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.refreshing = false;
        if let Some(handle) = state.in_flight.take() {
            handle.abort();
        }
    }

    pub(super) fn overlay(self: &Arc<Self>, snapshot: &mut SettingsSnapshot) {
        if !snapshot.config.providers.ollama.api_key_configured {
            snapshot.ollama_balance = None;
            return;
        }
        let now_ms = current_epoch_ms();
        let due = match snapshot.ollama_balance.as_ref() {
            Some(status) => now_ms >= status.next_allowed_poll_at_ms,
            None => true,
        };

        let mut state = self.lock_state();
        if !state.refreshing && due {
            state.refreshing = true;
            let generation = state.generation;
            let cache = Arc::clone(self);
            let handle = tokio::spawn(async move {
                let _guard = RefreshResetGuard {
                    cache: Arc::clone(&cache),
                    generation,
                };
                let _flight = cache.single_flight.lock().await;
                let still_current = cache.lock_state().generation == generation;
                if !still_current {
                    return;
                }
                cache.ui.poll_ollama_balance_if_due().await;
            });
            state.in_flight = Some(handle.abort_handle());
        }

        if state.refreshing {
            match snapshot.ollama_balance.as_mut() {
                Some(bal) => bal.refreshing = true,
                None => {
                    snapshot.ollama_balance = Some(OllamaBalanceStatus {
                        refreshing: true,
                        ..Default::default()
                    });
                }
            }
        }
    }
}

/// Panel polls `get_settings` every few seconds; quota buckets move on 5h/weekly windows,
/// so one LS round-trip per minute is plenty.
const ANTIGRAVITY_SUBSCRIPTION_TTL: Duration = Duration::from_secs(60);
/// Shorter retry window after transient LS outages or unauthenticated responses.
const ANTIGRAVITY_SUBSCRIPTION_ERROR_TTL: Duration = Duration::from_secs(15);

enum SubscriptionLookupError {
    Unauthenticated,
    Transient,
}

/// Stale-while-revalidate TTL cache for the LS subscription lookup. Readers never wait on the
/// LS in `get()`: they get the last value + state (or `(None, Some(Loading))` when cold) while
/// at most one background refresh runs per TTL. `get_or_refresh_bounded()` allows bounded cold
/// hydration for `GET /_bridge/v1/ls-snapshot`. Transient errors preserve a previously loaded value;
/// unauthenticated responses clear it and surface `Unavailable` for `error_ttl`.
pub(super) struct AntigravitySubscriptionCache {
    client: LsClient,
    ttl: Duration,
    error_ttl: Duration,
    notify: Arc<tokio::sync::Notify>,
    state: Mutex<SubscriptionCacheState>,
}

#[derive(Default)]
struct SubscriptionCacheState {
    value: Option<AntigravitySubscription>,
    fetched_at_ms: Option<u64>,
    last_failed: bool,
    refreshing: bool,
}

pub(super) struct SubscriptionRefreshResetGuard {
    cache: Arc<AntigravitySubscriptionCache>,
    armed: bool,
}

impl SubscriptionRefreshResetGuard {
    pub(super) fn new(cache: Arc<AntigravitySubscriptionCache>) -> Self {
        Self { cache, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SubscriptionRefreshResetGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.cache.lock_state();
            state.refreshing = false;
            drop(state);
            self.cache.notify.notify_waiters();
        }
    }
}

impl AntigravitySubscriptionCache {
    pub(super) fn new(client: LsClient) -> Self {
        Self::with_ttls(
            client,
            ANTIGRAVITY_SUBSCRIPTION_TTL,
            ANTIGRAVITY_SUBSCRIPTION_ERROR_TTL,
        )
    }

    pub(super) fn with_ttls(client: LsClient, ttl: Duration, error_ttl: Duration) -> Self {
        Self {
            client,
            ttl,
            error_ttl,
            notify: Arc::new(tokio::sync::Notify::new()),
            state: Mutex::new(SubscriptionCacheState::default()),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, SubscriptionCacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn observed_at_utc(&self) -> Option<u64> {
        self.lock_state().fetched_at_ms.map(|ms| ms / 1_000)
    }

    #[cfg(test)]
    pub(super) fn fetched_at_ms(&self) -> Option<u64> {
        self.lock_state().fetched_at_ms
    }

    #[cfg(test)]
    pub(super) fn set_fetched_at_ms_for_test(&self, ms: Option<u64>) {
        self.lock_state().fetched_at_ms = ms;
    }

    #[cfg(test)]
    pub(super) fn is_refreshing(&self) -> bool {
        self.lock_state().refreshing
    }

    #[cfg(test)]
    pub(super) fn arm_refresh_guard_for_test(self: &Arc<Self>) -> SubscriptionRefreshResetGuard {
        self.lock_state().refreshing = true;
        SubscriptionRefreshResetGuard::new(Arc::clone(self))
    }

    fn is_stale_at(&self, state: &SubscriptionCacheState, now_ms: u64) -> bool {
        let active_ttl = if state.last_failed {
            self.error_ttl
        } else {
            self.ttl
        };
        !state
            .fetched_at_ms
            .is_some_and(|at_ms| is_epoch_fresh(at_ms, now_ms, active_ttl))
    }

    fn current_from_state(
        state: &SubscriptionCacheState,
    ) -> (
        Option<AntigravitySubscription>,
        Option<AntigravitySubscriptionState>,
    ) {
        match state.value.clone() {
            Some(sub) => (Some(sub), Some(AntigravitySubscriptionState::Ready)),
            None if state.fetched_at_ms.is_none() => {
                (None, Some(AntigravitySubscriptionState::Loading))
            }
            None if state.last_failed => (None, Some(AntigravitySubscriptionState::Unavailable)),
            None => (None, None),
        }
    }

    fn apply_fetch_result(
        &self,
        fresh: Result<Option<AntigravitySubscription>, SubscriptionLookupError>,
        guard: &mut SubscriptionRefreshResetGuard,
    ) -> (
        Option<AntigravitySubscription>,
        Option<AntigravitySubscriptionState>,
    ) {
        let finish_ms = current_epoch_ms();
        let mut state = self.lock_state();
        match fresh {
            Ok(Some(sub)) => {
                state.value = Some(sub);
                state.last_failed = false;
            }
            Ok(None) => {
                state.value = None;
                state.last_failed = false;
            }
            Err(SubscriptionLookupError::Unauthenticated) => {
                state.value = None;
                state.last_failed = true;
            }
            Err(SubscriptionLookupError::Transient) => {
                state.last_failed = true;
            }
        }
        state.fetched_at_ms = Some(finish_ms);
        state.refreshing = false;
        guard.disarm();
        let snapshot = Self::current_from_state(&state);
        drop(state);
        self.notify.notify_waiters();
        snapshot
    }

    pub(super) fn get(
        self: &Arc<Self>,
    ) -> (
        Option<AntigravitySubscription>,
        Option<AntigravitySubscriptionState>,
    ) {
        let now_ms = current_epoch_ms();
        let (spawn_guard, current) = {
            let mut state = self.lock_state();
            let stale = self.is_stale_at(&state, now_ms);
            let spawn_guard = if stale && !state.refreshing {
                state.refreshing = true;
                Some(SubscriptionRefreshResetGuard::new(Arc::clone(self)))
            } else {
                None
            };
            let current = Self::current_from_state(&state);
            (spawn_guard, current)
        };
        if let Some(mut guard) = spawn_guard {
            let cache = Arc::clone(self);
            tokio::spawn(async move {
                let fresh = cache.fetch().await;
                let _ = cache.apply_fetch_result(fresh, &mut guard);
            });
        }
        current
    }

    pub(super) async fn get_or_refresh_bounded(
        self: &Arc<Self>,
        timeout: Duration,
    ) -> (
        Option<AntigravitySubscription>,
        Option<AntigravitySubscriptionState>,
    ) {
        let now_ms = current_epoch_ms();
        enum Action {
            Fresh(
                (
                    Option<AntigravitySubscription>,
                    Option<AntigravitySubscriptionState>,
                ),
            ),
            Fetch(SubscriptionRefreshResetGuard),
            WaitInFlight,
        }

        let action = {
            let mut state = self.lock_state();
            if !self.is_stale_at(&state, now_ms) {
                Action::Fresh(Self::current_from_state(&state))
            } else if !state.refreshing {
                state.refreshing = true;
                Action::Fetch(SubscriptionRefreshResetGuard::new(Arc::clone(self)))
            } else {
                Action::WaitInFlight
            }
        };

        match action {
            Action::Fresh(snapshot) => snapshot,
            Action::Fetch(mut guard) => match tokio::time::timeout(timeout, self.fetch()).await {
                Ok(fresh) => self.apply_fetch_result(fresh, &mut guard),
                Err(_) => {
                    drop(guard);
                    Self::current_from_state(&self.lock_state())
                }
            },
            Action::WaitInFlight => {
                let notified = self.notify.notified();
                let _ = tokio::time::timeout(timeout, notified).await;
                Self::current_from_state(&self.lock_state())
            }
        }
    }

    async fn fetch(&self) -> Result<Option<AntigravitySubscription>, SubscriptionLookupError> {
        let (status, quota) = tokio::join!(
            self.client.get_user_status(),
            self.client.retrieve_user_quota_summary()
        );
        match (status, quota) {
            (Ok(status), Ok(quota)) => Ok(AntigravitySubscription::from_ls(&status, &quota)),
            // Fixed messages keep any LS-derived detail, emails, or tokens out of logs.
            (Err(LsError::Unauthenticated { .. }), _)
            | (_, Err(LsError::Unauthenticated { .. })) => {
                tracing::debug!("Antigravity subscription lookup unauthenticated");
                Err(SubscriptionLookupError::Unauthenticated)
            }
            _ => {
                tracing::debug!("Antigravity subscription lookup failed");
                Err(SubscriptionLookupError::Transient)
            }
        }
    }
}
