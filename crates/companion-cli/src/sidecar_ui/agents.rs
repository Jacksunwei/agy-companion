use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::response::Response;
use companion_core::AgentProviderId;
use companion_providers::agents::{
    AgentHarnessRuntimeStatus, AgentProvidersStatus, AgentRuntimeEnv,
};
use companion_ui::{
    CompanionUiServer, LoginAgentProviderArgs, SettingsSnapshot, SetupGrokBuildRuntimeArgs,
    TestAgentProviderArgs,
};
use http::{HeaderMap, StatusCode};
use tokio::sync::Notify;

use super::{SidecarUiState, api_error, api_ok, reject_invalid_api_request};

pub(super) const AGENT_PROVIDERS_STATUS_TTL: Duration = Duration::from_secs(60);
pub(super) const AGENT_PROVIDERS_COLD_WAIT: Duration = Duration::from_millis(100);

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[derive(Default)]
struct AgentProvidersCacheState {
    value: Option<AgentProvidersStatus>,
    fetched_at: Option<Instant>,
    generation: u64,
    refreshing: bool,
}

struct AgentRefreshResetGuard {
    cache: Arc<AgentProvidersStatusCache>,
    generation: u64,
    armed: bool,
}

impl AgentRefreshResetGuard {
    fn new(cache: Arc<AgentProvidersStatusCache>, generation: u64) -> Self {
        Self {
            cache,
            generation,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for AgentRefreshResetGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.cache.lock_state();
            if state.generation == self.generation {
                state.refreshing = false;
            }
            self.cache.notify.notify_waiters();
        }
    }
}

struct LoginFlightGuard<'a> {
    cache: &'a AgentProvidersStatusCache,
    provider: AgentProviderId,
}

impl Drop for LoginFlightGuard<'_> {
    fn drop(&mut self) {
        let mut set = self
            .cache
            .login_in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        set.remove(&self.provider);
    }
}

pub(crate) struct AgentProvidersStatusCache {
    ui: Arc<CompanionUiServer>,
    ttl: Duration,
    cold_wait: Duration,
    runtime_env: Option<AgentRuntimeEnv>,
    state: Mutex<AgentProvidersCacheState>,
    login_in_flight: Mutex<HashSet<AgentProviderId>>,
    notify: Arc<Notify>,
}

impl AgentProvidersStatusCache {
    pub(super) fn new(ui: Arc<CompanionUiServer>) -> Self {
        Self {
            ui,
            ttl: AGENT_PROVIDERS_STATUS_TTL,
            cold_wait: AGENT_PROVIDERS_COLD_WAIT,
            runtime_env: None,
            state: Mutex::new(AgentProvidersCacheState::default()),
            login_in_flight: Mutex::new(HashSet::new()),
            notify: Arc::new(Notify::new()),
        }
    }

    #[cfg(test)]
    pub(super) fn with_ttl_and_env(
        ui: Arc<CompanionUiServer>,
        ttl: Duration,
        cold_wait: Duration,
        env: AgentRuntimeEnv,
    ) -> Self {
        Self {
            ui,
            ttl,
            cold_wait,
            runtime_env: Some(env),
            state: Mutex::new(AgentProvidersCacheState::default()),
            login_in_flight: Mutex::new(HashSet::new()),
            notify: Arc::new(Notify::new()),
        }
    }

    fn try_begin_login(&self, provider: AgentProviderId) -> Option<LoginFlightGuard<'_>> {
        let mut set = self
            .login_in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !set.insert(provider) {
            return None;
        }
        Some(LoginFlightGuard {
            cache: self,
            provider,
        })
    }

    fn lock_state(&self) -> MutexGuard<'_, AgentProvidersCacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn effective_env(&self) -> AgentRuntimeEnv {
        self.runtime_env
            .clone()
            .unwrap_or_else(AgentRuntimeEnv::from_process)
    }

    pub(super) fn invalidate(&self, clear_grok_error: bool) {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.fetched_at = None;
        state.refreshing = false;
        if clear_grok_error && let Some(ref mut status) = state.value {
            status.grok_build.error = None;
            status.grok_build.authenticated = false;
            status.grok_build.auth_source = None;
            status.grok_build.account_hint = None;
            status.grok_build.plan_hint = None;
        }
    }

    pub(super) fn update_provider(
        &self,
        provider: AgentProviderId,
        status: AgentHarnessRuntimeStatus,
    ) {
        let mut state = self.lock_state();
        if let Some(ref mut all) = state.value {
            match provider {
                AgentProviderId::Codex => all.codex = status,
                AgentProviderId::Claude => all.claude = status,
                AgentProviderId::GrokBuild => all.grok_build = status,
            }
            all.checked_at_ms = current_epoch_ms();
        }
    }

    pub(super) async fn overlay(self: &Arc<Self>, snapshot: &mut SettingsSnapshot) {
        let (spawn_gen, is_cold, mut cached) = {
            let mut state = self.lock_state();
            let stale = state.fetched_at.is_none_or(|at| at.elapsed() >= self.ttl);
            let spawn_gen = if stale && !state.refreshing {
                state.refreshing = true;
                Some(state.generation)
            } else {
                None
            };
            (spawn_gen, state.value.is_none(), state.value.clone())
        };

        if let Some(generation) = spawn_gen {
            let cache = Arc::clone(self);
            tokio::spawn(async move {
                let mut guard = AgentRefreshResetGuard::new(Arc::clone(&cache), generation);
                let env = cache.effective_env();
                let res = cache.ui.probe_agent_providers_status_with_env(&env).await;
                let mut state = cache.lock_state();
                if state.generation == generation {
                    if let Ok(fresh) = res {
                        state.value = Some(fresh);
                        state.fetched_at = Some(Instant::now());
                    }
                    state.refreshing = false;
                }
                guard.disarm();
                cache.notify.notify_waiters();
            });
        }

        if is_cold && self.cold_wait > Duration::ZERO {
            let _ = tokio::time::timeout(self.cold_wait, self.notify.notified()).await;
            cached = self.lock_state().value.clone();
        }

        if let Some(mut status) = cached {
            sync_grok_auth_from_snapshot(&mut status.grok_build, snapshot);
            snapshot.agent_providers_status = Some(status);
        }
    }
}

fn sync_grok_auth_from_snapshot(
    grok_status: &mut AgentHarnessRuntimeStatus,
    snapshot: &SettingsSnapshot,
) {
    let grok_cfg = &snapshot.config.agent_providers.grok_build;
    if grok_cfg.api_key_configured {
        grok_status.authenticated = true;
        if grok_status.auth_source.is_none() {
            grok_status.auth_source = Some("grok_build_key".to_string());
        }
        if grok_status.account_hint.is_none() {
            grok_status.account_hint = grok_cfg.api_key_hint.clone();
        }
        if grok_status.plan_hint.is_none() {
            grok_status.plan_hint = Some("grok-build".to_string());
        }
    } else {
        grok_status.authenticated = false;
        grok_status.auth_source = None;
        grok_status.account_hint = None;
        grok_status.plan_hint = None;
    }
}

pub(super) async fn test_agent_provider_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: TestAgentProviderArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    let Some(provider) = args.provider else {
        return api_error(StatusCode::BAD_REQUEST, "provider is required");
    };
    let env = state.agent_providers_status.effective_env();
    match state.ui.test_agent_provider_with_env(provider, &env).await {
        Ok(payload) => {
            state
                .agent_providers_status
                .update_provider(provider, payload.status.clone());
            api_ok(&payload)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

pub(super) async fn login_agent_provider_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: LoginAgentProviderArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    let Some(provider) = args.provider else {
        return api_error(StatusCode::BAD_REQUEST, "provider is required");
    };
    if provider == AgentProviderId::GrokBuild {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Grok Build uses an API key rather than CLI sign-in.",
        );
    }
    let Some(_guard) = state.agent_providers_status.try_begin_login(provider) else {
        return api_error(
            StatusCode::CONFLICT,
            "Sign-in is already in progress for this provider.",
        );
    };
    let env = state.agent_providers_status.effective_env();
    match state.ui.login_agent_provider_with_env(provider, &env).await {
        Ok(payload) => {
            state
                .agent_providers_status
                .update_provider(provider, payload.status.clone());
            api_ok(&payload)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

pub(super) async fn setup_grok_build_runtime_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<SetupGrokBuildRuntimeArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    let env = state.agent_providers_status.effective_env();
    match state.ui.setup_grok_build_runtime_with_env(&env).await {
        Ok(payload) => {
            state
                .agent_providers_status
                .update_provider(AgentProviderId::GrokBuild, payload.status.clone());
            api_ok(&payload)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}
