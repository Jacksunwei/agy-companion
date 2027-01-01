use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ring::digest::{Context as DigestContext, SHA256};
use tokio::task::AbortHandle;

pub(crate) const MAX_QUOTA_ERROR_CHARS: usize = 256;

/// SHA-256 fingerprint over `(secret, normalized_base_url)` using length-prefixed framing.
/// Never stores raw API keys or secrets in memory caches or logs (C3 / S2).
pub(crate) fn compute_binding_fingerprint(secret: &str, normalized_base_url: &str) -> [u8; 32] {
    let mut ctx = DigestContext::new(&SHA256);
    ctx.update(&(secret.len() as u64).to_le_bytes());
    ctx.update(secret.as_bytes());
    ctx.update(&(normalized_base_url.len() as u64).to_le_bytes());
    ctx.update(normalized_base_url.as_bytes());
    let digest = ctx.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

pub(crate) fn normalize_binding_base_url(base_url: &str) -> &str {
    base_url.trim().trim_end_matches('/')
}

pub(crate) fn sanitize_quota_error(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter_map(|c| {
            if matches!(c, '\r' | '\n' | '\t') {
                Some(' ')
            } else if c.is_control() {
                None
            } else {
                Some(c)
            }
        })
        .collect();
    cleaned.trim().chars().take(MAX_QUOTA_ERROR_CHARS).collect()
}

#[derive(Debug, Clone)]
pub(crate) struct SwrQuotaSnapshot<T> {
    pub(crate) value: Option<T>,
    pub(crate) fetched_at_ms: Option<u64>,
    pub(crate) next_allowed_poll_at_ms: u64,
    pub(crate) last_error: Option<String>,
    pub(crate) last_attempt_at_ms: Option<u64>,
    pub(crate) refreshing: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SwrQuotaL2Record<T> {
    pub(crate) value: Option<T>,
    pub(crate) fetched_at_ms: Option<u64>,
    pub(crate) next_allowed_poll_at_ms: u64,
    pub(crate) last_error: Option<String>,
    pub(crate) last_attempt_at_ms: Option<u64>,
}

struct SwrQuotaSlotState<T> {
    binding_fingerprint: Option<[u8; 32]>,
    value: Option<T>,
    fetched_at_ms: Option<u64>,
    next_allowed_poll_at_ms: u64,
    last_error: Option<String>,
    last_attempt_at_ms: Option<u64>,
    refreshing: bool,
    generation: u64,
    in_flight: Option<AbortHandle>,
    hydrated_l2: bool,
    last_logged_error_kind: Option<&'static str>,
}

impl<T> Default for SwrQuotaSlotState<T> {
    fn default() -> Self {
        Self {
            binding_fingerprint: None,
            value: None,
            fetched_at_ms: None,
            next_allowed_poll_at_ms: 0,
            last_error: None,
            last_attempt_at_ms: None,
            refreshing: false,
            generation: 0,
            in_flight: None,
            hydrated_l2: false,
            last_logged_error_kind: None,
        }
    }
}

/// Concrete in-memory L1 stale-while-revalidate slot owned by `CompanionUiServer`.
/// Shared by `get_settings_snapshot`, background polls, `test_connection`, and `save_settings`.
pub(crate) struct SwrQuotaSlot<T> {
    single_flight: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<SwrQuotaSlotState<T>>,
}

pub(crate) struct SwrRefreshResetGuard<T> {
    slot: Arc<SwrQuotaSlot<T>>,
    generation: u64,
}

impl<T> Drop for SwrRefreshResetGuard<T> {
    fn drop(&mut self) {
        let mut state = self.slot.lock_state();
        if state.generation == self.generation {
            state.refreshing = false;
            state.in_flight = None;
        }
    }
}

impl<T> SwrQuotaSlot<T> {
    pub(crate) fn new() -> Self {
        Self {
            single_flight: Arc::new(tokio::sync::Mutex::new(())),
            state: Mutex::new(SwrQuotaSlotState::default()),
        }
    }

    pub(crate) fn single_flight(&self) -> &Arc<tokio::sync::Mutex<()>> {
        &self.single_flight
    }

    fn lock_state(&self) -> MutexGuard<'_, SwrQuotaSlotState<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clear_data_fields(state: &mut SwrQuotaSlotState<T>) {
        state.value = None;
        state.fetched_at_ms = None;
        state.next_allowed_poll_at_ms = 0;
        state.last_error = None;
        state.last_attempt_at_ms = None;
    }

    fn bump_generation_and_abort(state: &mut SwrQuotaSlotState<T>) -> u64 {
        state.generation = state.generation.wrapping_add(1);
        state.refreshing = false;
        if let Some(handle) = state.in_flight.take() {
            handle.abort();
        }
        state.generation
    }

    /// Resets the poll cooldown for the current binding so the next refresh runs immediately,
    /// preserving any last-known value while revalidating (SWR).
    pub(crate) fn reset_cooldown(&self) {
        let mut state = self.lock_state();
        state.next_allowed_poll_at_ms = 0;
    }

    /// Clears all L1 state, aborts any in-flight refresh, and bumps `generation`.
    pub(crate) fn invalidate_and_clear(&self) -> u64 {
        let mut state = self.lock_state();
        let next_gen = Self::bump_generation_and_abort(&mut state);
        state.binding_fingerprint = None;
        state.hydrated_l2 = false;
        state.last_logged_error_kind = None;
        Self::clear_data_fields(&mut state);
        next_gen
    }

    /// Ensures the slot is bound to `fingerprint`.
    /// Returns `(binding_changed, needs_l2_hydration)`.
    pub(crate) fn ensure_binding(&self, fingerprint: [u8; 32]) -> (bool, bool) {
        let mut state = self.lock_state();
        if state.binding_fingerprint == Some(fingerprint) {
            return (false, !state.hydrated_l2);
        }
        let had_previous = state.binding_fingerprint.is_some();
        Self::bump_generation_and_abort(&mut state);
        Self::clear_data_fields(&mut state);
        state.binding_fingerprint = Some(fingerprint);
        state.hydrated_l2 = false;
        state.last_logged_error_kind = None;
        (had_previous, true)
    }

    /// Hydrates L1 once from L2 if the binding still matches and no newer L1 value exists.
    pub(crate) fn hydrate_from_l2(
        &self,
        fingerprint: [u8; 32],
        record: Option<SwrQuotaL2Record<T>>,
    ) {
        let mut state = self.lock_state();
        if state.binding_fingerprint != Some(fingerprint) || state.hydrated_l2 {
            return;
        }
        state.hydrated_l2 = true;
        state.last_logged_error_kind = None;
        if let Some(record) = record {
            let incoming_is_newer = match (record.fetched_at_ms, state.fetched_at_ms) {
                (Some(incoming), Some(existing)) => incoming >= existing,
                (Some(_), None) => true,
                (None, _) => state.value.is_none(),
            };
            if incoming_is_newer {
                state.value = record.value;
                state.fetched_at_ms = record.fetched_at_ms;
            }
            if state.last_attempt_at_ms.is_none() {
                state.last_attempt_at_ms = record.last_attempt_at_ms;
                state.last_error = record.last_error.map(|e| sanitize_quota_error(&e));
                state.next_allowed_poll_at_ms = state
                    .next_allowed_poll_at_ms
                    .max(record.next_allowed_poll_at_ms);
            }
        }
    }

    /// Logs an L2 or poll error at `warn!` on state transition and `debug!` thereafter,
    /// recording only `{ provider, error_kind }` (never secrets, raw URLs, or bodies).
    pub(crate) fn log_error_transition(&self, provider: &'static str, error_kind: &'static str) {
        let is_transition = {
            let mut state = self.lock_state();
            if state.last_logged_error_kind == Some(error_kind) {
                false
            } else {
                state.last_logged_error_kind = Some(error_kind);
                true
            }
        };
        if is_transition {
            tracing::warn!(provider, error_kind, "quota cache operation failed");
        } else {
            tracing::debug!(provider, error_kind, "quota cache operation failed");
        }
    }

    /// Returns `Some(generation)` when a background refresh should start right now for the
    /// currently bound fingerprint.
    pub(crate) fn begin_refresh_current(&self, now_ms: u64) -> Option<([u8; 32], u64)> {
        let mut state = self.lock_state();
        let fingerprint = state.binding_fingerprint?;
        if state.refreshing || now_ms < state.next_allowed_poll_at_ms {
            return None;
        }
        state.refreshing = true;
        Some((fingerprint, state.generation))
    }

    pub(crate) fn is_refreshing(&self) -> bool {
        self.lock_state().refreshing
    }

    pub(crate) fn is_generation_current(&self, fingerprint: [u8; 32], generation: u64) -> bool {
        let state = self.lock_state();
        state.binding_fingerprint == Some(fingerprint) && state.generation == generation
    }

    pub(crate) fn attach_abort_handle(&self, generation: u64, handle: AbortHandle) {
        let mut state = self.lock_state();
        if state.generation == generation && state.refreshing {
            state.in_flight = Some(handle);
        } else {
            drop(state);
            handle.abort();
        }
    }

    pub(crate) fn refresh_reset_guard(
        self: &Arc<Self>,
        generation: u64,
    ) -> SwrRefreshResetGuard<T> {
        SwrRefreshResetGuard {
            slot: Arc::clone(self),
            generation,
        }
    }

    /// Records a successful quota observation into L1 if the binding (and optional generation)
    /// still match. Returns `true` if applied.
    pub(crate) fn apply_success(
        &self,
        fingerprint: [u8; 32],
        generation: Option<u64>,
        value: T,
        fetched_at_ms: u64,
        next_allowed_poll_at_ms: u64,
    ) -> bool {
        let mut state = self.lock_state();
        if state.binding_fingerprint != Some(fingerprint) {
            return false;
        }
        if let Some(expected_gen) = generation
            && state.generation != expected_gen
        {
            return false;
        }
        if let Some(existing_ts) = state.fetched_at_ms
            && fetched_at_ms < existing_ts
        {
            return false;
        }
        state.value = Some(value);
        state.fetched_at_ms = Some(fetched_at_ms);
        state.next_allowed_poll_at_ms = next_allowed_poll_at_ms;
        state.last_error = None;
        state.last_attempt_at_ms = Some(fetched_at_ms);
        state.hydrated_l2 = true;
        state.last_logged_error_kind = None;
        true
    }

    /// Records a transient error while **preserving** the last known L1 snapshot (`value` and
    /// `fetched_at_ms`). Returns `true` if applied.
    pub(crate) fn apply_transient_error(
        &self,
        fingerprint: [u8; 32],
        generation: Option<u64>,
        attempt_at_ms: u64,
        next_allowed_poll_at_ms: u64,
        error: &str,
    ) -> bool {
        let mut state = self.lock_state();
        if state.binding_fingerprint != Some(fingerprint) {
            return false;
        }
        if let Some(expected_gen) = generation
            && state.generation != expected_gen
        {
            return false;
        }
        state.last_error = Some(sanitize_quota_error(error));
        state.last_attempt_at_ms = Some(attempt_at_ms);
        state.next_allowed_poll_at_ms = next_allowed_poll_at_ms;
        state.hydrated_l2 = true;
        true
    }

    /// Clears L1 cached value on terminal auth error (HTTP `401`), bumps `generation`, and
    /// records the sanitized auth error + cooldown so UI polls don't hammer the revoked key.
    /// Pass `abort_in_flight = false` when called from the in-flight refresh task itself so it
    /// does not self-abort before finishing L2 write-through.
    pub(crate) fn clear_on_auth_error(
        &self,
        fingerprint: [u8; 32],
        generation: Option<u64>,
        attempt_at_ms: u64,
        next_allowed_poll_at_ms: u64,
        error: &str,
        abort_in_flight: bool,
    ) -> bool {
        let mut state = self.lock_state();
        if state.binding_fingerprint != Some(fingerprint) {
            return false;
        }
        if let Some(expected_gen) = generation
            && state.generation != expected_gen
        {
            return false;
        }
        if abort_in_flight {
            Self::bump_generation_and_abort(&mut state);
        } else {
            state.generation = state.generation.wrapping_add(1);
            state.refreshing = false;
            state.in_flight = None;
        }
        state.value = None;
        state.fetched_at_ms = None;
        state.last_error = Some(sanitize_quota_error(error));
        state.last_attempt_at_ms = Some(attempt_at_ms);
        state.next_allowed_poll_at_ms = next_allowed_poll_at_ms;
        state.hydrated_l2 = true;
        true
    }

    pub(crate) fn snapshot(&self, fingerprint: [u8; 32]) -> Option<SwrQuotaSnapshot<T>>
    where
        T: Clone,
    {
        let state = self.lock_state();
        if state.binding_fingerprint != Some(fingerprint) {
            return None;
        }
        Some(SwrQuotaSnapshot {
            value: state.value.clone(),
            fetched_at_ms: state.fetched_at_ms,
            next_allowed_poll_at_ms: state.next_allowed_poll_at_ms,
            last_error: state.last_error.clone(),
            last_attempt_at_ms: state.last_attempt_at_ms,
            refreshing: state.refreshing,
        })
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.lock_state().generation
    }
}
