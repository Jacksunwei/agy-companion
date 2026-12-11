use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::response::Response;
use axum::routing::{get, post};
use companion_core::{
    AuthStore, CheckTrigger, Config, HostPlatform, InstallChannel, SessionUsage, UsageRange,
};
use companion_providers::{CodexAuthManager, LsClient};
use companion_ui::types::{GetOpenRouterKeyArgs, GetOpenRouterModelsArgs, OpenRouterMetadataCache};
use companion_ui::{
    AntigravitySubscription, CompanionUiServer, GetUsageArgs, OllamaBalanceStatus,
    SaveSettingsArgs, SettingsSnapshot, TestConnectionArgs, TestConnectionProvider,
    UiServerOptions, UpdateLifecycleState, UpdateStatusSnapshot,
};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::Deserialize;
use tokio::net::TcpListener;

use crate::CliError;
use crate::daemon::resolve_runtime_data_dir;
use crate::ls_collector::LsCollectorHandle;
use crate::reopen::{REOPEN_UNSUPPORTED_MESSAGE, ReopenManager};
use crate::update_manager::{UpdateManager, UpdateManagerOptions};

pub const SIDECAR_WEB_PORT_ENV: &str = "ANTIGRAVITY_SIDECAR_WEB_PORT";
pub const SIDECAR_UI_TOKEN_ENV: &str = "ANTIGRAVITY_SIDECAR_UI_TOKEN";
const MAX_SIDECAR_API_BODY_BYTES: usize = 64 * 1024;
const SIDECAR_TOKEN_HEADER: &str = "x-sidecar-token";
const SIDECAR_UI_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'self'; font-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarUiConfig {
    pub port: u16,
    pub token: Option<String>,
}

impl SidecarUiConfig {
    pub fn from_env() -> Option<Self> {
        let raw_port = std::env::var(SIDECAR_WEB_PORT_ENV).ok()?;
        let port: u16 = raw_port.trim().parse().ok().filter(|&p| p > 0)?;
        let token = std::env::var(SIDECAR_UI_TOKEN_ENV)
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        Some(Self { port, token })
    }
}

#[derive(Clone)]
struct SidecarUiState {
    ui: Arc<CompanionUiServer>,
    token: Option<Arc<String>>,
    ls_collector: Option<LsCollectorHandle>,
    antigravity_subscription: Option<Arc<AntigravitySubscriptionCache>>,
    ollama_balance: Arc<OllamaBalanceCache>,
    session_usage: Arc<SessionUsageCache>,
    update_manager: Option<Arc<UpdateManager>>,
    reopen_manager: Option<Arc<ReopenManager>>,
    #[cfg(test)]
    ls_refresh_platform_override: Option<HostPlatform>,
}

/// Short-lived cache for the DB-backed session totals.
///
/// The panel polls every 10 s and a focus change can ask twice in a tick; the TTL only
/// coalesces those bursts. It deliberately does **not** clamp values: a total that falls is
/// a scope bug and must be visible, not averaged away. Entries are per conversation id and
/// bounded, so a long-lived sidecar cannot accumulate them.
struct SessionUsageCache {
    ui: Arc<CompanionUiServer>,
    ttl: Duration,
    state: std::sync::Mutex<SessionUsageCacheState>,
}

#[derive(Default)]
struct SessionUsageCacheState {
    entries: std::collections::HashMap<String, CachedSessionUsage>,
}

struct CachedSessionUsage {
    fetched_at: Instant,
    value: Option<SessionUsage>,
}

const SESSION_USAGE_TTL: Duration = Duration::from_secs(2);
const MAX_SESSION_USAGE_CACHE_ENTRIES: usize = 64;

impl SessionUsageCache {
    fn new(ui: Arc<CompanionUiServer>) -> Self {
        Self::with_ttl(ui, SESSION_USAGE_TTL)
    }

    fn with_ttl(ui: Arc<CompanionUiServer>, ttl: Duration) -> Self {
        Self {
            ui,
            ttl,
            state: std::sync::Mutex::new(SessionUsageCacheState::default()),
        }
    }

    /// Cached totals for `conversation_id`, computing them on a miss.
    ///
    /// A read failure is logged and cached as `None` for the same TTL — the UI labels it
    /// "unavailable", and a broken log must not turn every 10 s poll into another failed
    /// open. No value is ever derived from the fold here.
    async fn get(&self, conversation_id: &str) -> Option<SessionUsage> {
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
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .entries
            .get(conversation_id)
            .filter(|entry| entry.fetched_at.elapsed() < self.ttl)
            .map(|entry| entry.value.clone())
    }

    fn store(&self, conversation_id: &str, value: Option<SessionUsage>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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

struct OllamaBalanceCache {
    ui: Arc<CompanionUiServer>,
    single_flight: Arc<tokio::sync::Mutex<()>>,
    state: std::sync::Mutex<OllamaBalanceCacheState>,
}

#[derive(Default)]
struct OllamaBalanceCacheState {
    generation: u64,
    refreshing: bool,
    in_flight: Option<tokio::task::AbortHandle>,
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
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

impl OllamaBalanceCache {
    fn new(ui: Arc<CompanionUiServer>) -> Self {
        Self {
            ui,
            single_flight: Arc::new(tokio::sync::Mutex::new(())),
            state: std::sync::Mutex::new(OllamaBalanceCacheState::default()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, OllamaBalanceCacheState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn invalidate(&self) {
        let mut state = self.lock_state();
        state.generation = state.generation.wrapping_add(1);
        state.refreshing = false;
        if let Some(handle) = state.in_flight.take() {
            handle.abort();
        }
    }

    fn overlay(self: &Arc<Self>, snapshot: &mut SettingsSnapshot) {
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

/// Stale-while-revalidate TTL cache for the LS subscription lookup. Readers never wait on the
/// LS: they get the last value (or `None` when cold) while at most one background refresh runs
/// per TTL. Failures are cached as `None` too, so an unreachable LS costs one timeout per TTL.
struct AntigravitySubscriptionCache {
    client: LsClient,
    state: std::sync::Mutex<SubscriptionCacheState>,
}

#[derive(Default)]
struct SubscriptionCacheState {
    value: Option<AntigravitySubscription>,
    fetched_at: Option<Instant>,
    refreshing: bool,
}

impl AntigravitySubscriptionCache {
    fn new(client: LsClient) -> Self {
        Self {
            client,
            state: std::sync::Mutex::new(SubscriptionCacheState::default()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SubscriptionCacheState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn get(self: &Arc<Self>) -> Option<AntigravitySubscription> {
        let mut state = self.lock_state();
        let stale = state
            .fetched_at
            .is_none_or(|at| at.elapsed() >= ANTIGRAVITY_SUBSCRIPTION_TTL);
        if stale && !state.refreshing {
            state.refreshing = true;
            let cache = Arc::clone(self);
            tokio::spawn(async move {
                let fresh = cache.fetch().await;
                let mut state = cache.lock_state();
                state.value = fresh;
                state.fetched_at = Some(Instant::now());
                state.refreshing = false;
            });
        }
        state.value.clone()
    }

    async fn fetch(&self) -> Option<AntigravitySubscription> {
        let (status, quota) = tokio::join!(
            self.client.get_user_status(),
            self.client.retrieve_user_quota_summary()
        );
        match (status, quota) {
            (Ok(status), Ok(quota)) => AntigravitySubscription::from_ls(&status, &quota),
            // Fixed message keeps any LS-derived detail out of logs.
            _ => {
                tracing::debug!("Antigravity subscription lookup failed");
                None
            }
        }
    }
}

fn disabled_update_snapshot() -> UpdateStatusSnapshot {
    let channel = InstallChannel::default();
    UpdateStatusSnapshot {
        state: UpdateLifecycleState::Disabled,
        channel,
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        latest_version: None,
        can_one_click_upgrade: false,
        fallback_command: channel.fallback_command().to_string(),
        checked_at_ms: None,
        error: None,
        checking: false,
        check_error: None,
        last_attempt_at_ms: None,
        manual_cooldown_remaining_secs: None,
        auto_check_enabled: false,
        auto_check_disabled_by_env: false,
    }
}

async fn apply_ls_telemetry_overlay(
    state: &SidecarUiState,
    mut snapshot: SettingsSnapshot,
    conversation_id: Option<&str>,
) -> SettingsSnapshot {
    let Some(ref collector) = state.ls_collector else {
        snapshot.ls_telemetry_active = false;
        return snapshot;
    };
    snapshot.antigravity_subscription = state
        .antigravity_subscription
        .as_ref()
        .and_then(AntigravitySubscriptionCache::get);
    if let Some(mut ls_stats) = collector.session_stats(conversation_id).await {
        if let Some(proxy_stats) = snapshot.stats.as_ref() {
            ls_stats.cloudcode = proxy_stats.cloudcode.clone();
            ls_stats.proxy_rss_bytes = proxy_stats.proxy_rss_bytes;
        }
        snapshot.stats = Some(ls_stats);
        snapshot.ls_telemetry_active = true;
    } else {
        snapshot.ls_telemetry_active = false;
    }
    snapshot
}

async fn apply_sidecar_overlays(
    state: &SidecarUiState,
    snapshot: SettingsSnapshot,
    conversation_id: Option<&str>,
) -> SettingsSnapshot {
    let mut snapshot = apply_ls_telemetry_overlay(state, snapshot, conversation_id).await;
    state.ollama_balance.overlay(&mut snapshot);
    // DB-backed totals, attached whatever the LS collector state is: the value comes from
    // `usage.db` alone, so an inactive or unauthenticated LS must not blank it. Unscoped
    // requests leave the field `None` rather than reporting some other conversation.
    if let Some(conversation_id) = conversation_id {
        snapshot.session_usage = state.session_usage.get(conversation_id).await;
    }
    if let Some(ref manager) = state.reopen_manager {
        let manager = Arc::clone(manager);
        snapshot.reopen_pending = tokio::task::spawn_blocking(move || manager.is_pending())
            .await
            .unwrap_or(false);
    }
    snapshot
}

fn save_settings_affects_catalog(settings: &SaveSettingsArgs) -> bool {
    settings.cloudcode.is_some()
        || settings.account_plan.is_some()
        || settings.providers.as_ref().is_some_and(|p| {
            p.gemini.is_some()
                || p.codex.is_some()
                || p.ollama.is_some()
                || p.openrouter.as_ref().is_some_and(|o| {
                    o.api_key.is_some() || o.base_url.is_some() || o.enabled_models.is_some()
                })
        })
}

fn effective_ls_refresh_platform(state: &SidecarUiState, platform: HostPlatform) -> HostPlatform {
    #[cfg(test)]
    {
        state.ls_refresh_platform_override.unwrap_or(platform)
    }
    #[cfg(not(test))]
    {
        let _ = state;
        platform
    }
}

async fn force_refresh_ls_catalog_if_ready(
    state: &SidecarUiState,
    platform: HostPlatform,
    proxy_reachable: bool,
    hybrid_active: bool,
) -> bool {
    if effective_ls_refresh_platform(state, platform) != HostPlatform::Macos {
        return false;
    }
    if !proxy_reachable || !hybrid_active {
        return false;
    }
    let Some(ref collector) = state.ls_collector else {
        return false;
    };
    match collector.ls_client().refresh_available_models().await {
        Ok(()) => {
            tracing::debug!("force-refreshed Antigravity LS model catalog");
            true
        }
        Err(err) => {
            tracing::debug!(
                error = %err,
                "failed to force-refresh Antigravity LS model catalog; falling back to standard reminder"
            );
            false
        }
    }
}

async fn try_force_refresh_ls_catalog(state: &SidecarUiState, snapshot: &mut SettingsSnapshot) {
    if force_refresh_ls_catalog_if_ready(
        state,
        snapshot.platform,
        snapshot.proxy.reachable,
        snapshot.launcher_integration.hybrid_active,
    )
    .await
    {
        snapshot.ls_catalog_refreshed = true;
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyHttpArgs {}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationIdHttpArgs {
    #[serde(default)]
    conversation_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetSettingsHttpArgs {
    #[serde(default)]
    conversation_id: Option<String>,
    #[serde(default)]
    wake: Option<bool>,
    #[serde(default)]
    online: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetUpdateStatusHttpArgs {
    #[serde(default)]
    wake: Option<bool>,
    #[serde(default)]
    online: Option<bool>,
}

fn ui_poll_trigger(wake: Option<bool>, online: Option<bool>) -> CheckTrigger {
    if online == Some(true) {
        CheckTrigger::UiOnline
    } else if wake == Some(true) {
        CheckTrigger::UiWake
    } else {
        CheckTrigger::UiActivity
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompleteCodexLoginHttpArgs {
    callback_input: String,
    #[serde(default)]
    conversation_id: Option<String>,
}

fn parse_save_settings_http_args(
    body: &[u8],
) -> Result<(Option<String>, SaveSettingsArgs), String> {
    let mut map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(body).map_err(|err| format!("invalid request: {err}"))?;
    let conversation_id = match map.remove("conversation_id") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s),
        Some(_) => return Err("invalid request: conversation_id must be a string".to_string()),
    };
    let settings: SaveSettingsArgs = serde_json::from_value(serde_json::Value::Object(map))
        .map_err(|err| format!("invalid request: {err}"))?;
    Ok((conversation_id, settings))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetLauncherHttpArgs {
    enabled: bool,
    #[serde(default)]
    conversation_id: Option<String>,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn verify_token(state: &SidecarUiState, headers: &HeaderMap) -> bool {
    let Some(expected) = state.token.as_deref() else {
        return true;
    };
    let Some(provided) = headers
        .get(SIDECAR_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

fn json_response(status: StatusCode, body: serde_json::Value) -> Response {
    let mut resp = Response::new(Body::from(body.to_string()));
    *resp.status_mut() = status;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    json_response(
        status,
        serde_json::json!({
            "ok": false,
            "error": message.into(),
        }),
    )
}

fn api_ok<T: serde::Serialize>(payload: &T) -> Response {
    match serde_json::to_value(payload) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to serialize response: {err}"),
        ),
    }
}

async fn index_handler(State(state): State<SidecarUiState>) -> Response {
    match state.ui.load_ui_html().await {
        Ok(html) => {
            if let Some(ref manager) = state.update_manager {
                manager.acknowledge_panel_loaded();
            }
            let mut resp = Response::new(Body::from(html));
            *resp.status_mut() = StatusCode::OK;
            let headers = resp.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(SIDECAR_UI_CSP),
            );
            resp
        }
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

fn reject_invalid_api_request(state: &SidecarUiState, headers: &HeaderMap) -> Option<Response> {
    if !verify_token(state, headers) {
        return Some(api_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|ct| ct.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return Some(api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        ));
    }
    None
}

async fn get_settings_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: GetSettingsHttpArgs = if body.is_empty() {
        GetSettingsHttpArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    if let Some(ref manager) = state.update_manager {
        manager.nudge_if_due(ui_poll_trigger(args.wake, args.online));
    }
    match state
        .ui
        .get_settings_snapshot(args.conversation_id.as_deref())
        .await
    {
        Ok(snapshot) => {
            let overlaid =
                apply_sidecar_overlays(&state, snapshot, args.conversation_id.as_deref()).await;
            api_ok(&overlaid)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn get_usage_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: GetUsageArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    let range: UsageRange = args.range.into();
    match state.ui.get_usage_summary(range).await {
        Ok(summary) => api_ok(&summary),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn save_settings_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let (conversation_id, settings) = match parse_save_settings_http_args(&body) {
        Ok(parsed) => parsed,
        Err(msg) => return api_error(StatusCode::BAD_REQUEST, msg),
    };
    let check_for_updates = settings.check_for_updates;
    let affects_catalog = save_settings_affects_catalog(&settings);
    let ollama_mutated = settings
        .providers
        .as_ref()
        .and_then(|p| p.ollama.as_ref())
        .is_some_and(|o| o.api_key.is_some() || o.base_url.is_some());
    match state
        .ui
        .save_settings_snapshot(settings, conversation_id.as_deref())
        .await
    {
        Ok(mut snapshot) => {
            if ollama_mutated {
                state.ollama_balance.invalidate();
            }
            // Notify UpdateManager only after config.json persisted cleanly so rejected saves
            // never mutate in-memory state and re-enabled background checks never race stale disk.
            if let (Some(enabled), Some(manager)) =
                (check_for_updates, state.update_manager.as_ref())
            {
                manager.notify_config_auto_check_changed(enabled);
                if snapshot.update.is_some() {
                    snapshot.update = Some(manager.get_status());
                }
            }
            let mut overlaid =
                apply_sidecar_overlays(&state, snapshot, conversation_id.as_deref()).await;
            if affects_catalog {
                try_force_refresh_ls_catalog(&state, &mut overlaid).await;
            }
            api_ok(&overlaid)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn get_openrouter_models_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: GetOpenRouterModelsArgs = if body.is_empty() {
        GetOpenRouterModelsArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    match state.ui.get_openrouter_models(args).await {
        Ok(result) => api_ok(&result),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn get_openrouter_key_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: GetOpenRouterKeyArgs = if body.is_empty() {
        GetOpenRouterKeyArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    match state.ui.get_openrouter_key(args).await {
        Ok(result) => api_ok(&result),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn test_connection_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: TestConnectionArgs = if body.is_empty() {
        TestConnectionArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    if args.provider == TestConnectionProvider::Ollama {
        state.ollama_balance.invalidate();
    }
    match state.ui.test_connection_payload(args.provider).await {
        Ok(payload) => api_ok(&payload),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn get_opencode_go_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<EmptyHttpArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    match state.ui.get_opencode_go_status().await {
        Ok(payload) => api_ok(&payload),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn save_opencode_go_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: companion_ui::SaveOpenCodeGoArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    let catalog_mutated = args.api_key.is_some() || args.enabled_models.is_some();
    match state.ui.save_opencode_go(args).await {
        Ok(mut payload) => {
            if catalog_mutated
                && effective_ls_refresh_platform(&state, HostPlatform::current())
                    == HostPlatform::Macos
                && state.ls_collector.is_some()
                && let Ok(snapshot) = state.ui.get_settings_snapshot(None).await
            {
                payload.ls_catalog_refreshed = force_refresh_ls_catalog_if_ready(
                    &state,
                    snapshot.platform,
                    snapshot.proxy.reachable,
                    snapshot.launcher_integration.hybrid_active,
                )
                .await;
            }
            api_ok(&payload)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn test_opencode_go_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<EmptyHttpArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    match state.ui.test_opencode_go().await {
        Ok(payload) => api_ok(&payload),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn start_codex_login_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<EmptyHttpArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    match state.ui.start_codex_login().await {
        Ok(payload) => api_ok(&payload),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn cancel_codex_login_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: ConversationIdHttpArgs = if body.is_empty() {
        ConversationIdHttpArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    match state
        .ui
        .cancel_codex_login_snapshot(args.conversation_id.as_deref())
        .await
    {
        Ok(snapshot) => {
            let overlaid =
                apply_sidecar_overlays(&state, snapshot, args.conversation_id.as_deref()).await;
            api_ok(&overlaid)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn complete_codex_login_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: CompleteCodexLoginHttpArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    match state
        .ui
        .complete_codex_login_snapshot(&args.callback_input, args.conversation_id.as_deref())
        .await
    {
        Ok(snapshot) => {
            let mut overlaid =
                apply_sidecar_overlays(&state, snapshot, args.conversation_id.as_deref()).await;
            try_force_refresh_ls_catalog(&state, &mut overlaid).await;
            api_ok(&overlaid)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn disconnect_codex_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: ConversationIdHttpArgs = if body.is_empty() {
        ConversationIdHttpArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    match state
        .ui
        .disconnect_codex_snapshot(args.conversation_id.as_deref())
        .await
    {
        Ok(snapshot) => {
            let mut overlaid =
                apply_sidecar_overlays(&state, snapshot, args.conversation_id.as_deref()).await;
            try_force_refresh_ls_catalog(&state, &mut overlaid).await;
            api_ok(&overlaid)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn set_launcher_integration_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: SetLauncherHttpArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    match state
        .ui
        .set_launcher_integration_snapshot(args.enabled, args.conversation_id.as_deref())
        .await
    {
        Ok(snapshot) => {
            let overlaid =
                apply_sidecar_overlays(&state, snapshot, args.conversation_id.as_deref()).await;
            api_ok(&overlaid)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn get_update_status_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: GetUpdateStatusHttpArgs = if body.is_empty() {
        GetUpdateStatusHttpArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    let snapshot = match state.update_manager.as_ref() {
        Some(manager) => {
            manager.nudge_if_due(ui_poll_trigger(args.wake, args.online));
            manager.get_status()
        }
        None => disabled_update_snapshot(),
    };
    api_ok(&snapshot)
}

async fn check_update_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<EmptyHttpArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    let snapshot = match state.update_manager.as_ref() {
        Some(manager) => manager.check_update_manual().await,
        None => disabled_update_snapshot(),
    };
    api_ok(&snapshot)
}

async fn start_upgrade_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<EmptyHttpArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    let snapshot = match state.update_manager.as_ref() {
        Some(manager) => manager.start_upgrade().await,
        None => disabled_update_snapshot(),
    };
    api_ok(&snapshot)
}

async fn handle_reopen_action(
    state: SidecarUiState,
    headers: HeaderMap,
    body: axum::body::Bytes,
    action: fn(&ReopenManager) -> Result<(), String>,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: ConversationIdHttpArgs = if body.is_empty() {
        ConversationIdHttpArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    let Some(ref manager) = state.reopen_manager else {
        return api_error(StatusCode::BAD_REQUEST, REOPEN_UNSUPPORTED_MESSAGE);
    };
    let manager = Arc::clone(manager);
    match tokio::task::spawn_blocking(move || action(&manager)).await {
        Ok(Ok(())) => {}
        Ok(Err(msg)) => return api_error(StatusCode::BAD_REQUEST, msg),
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("reopen task failed: {err}"),
            );
        }
    }
    match state
        .ui
        .get_settings_snapshot(args.conversation_id.as_deref())
        .await
    {
        Ok(snapshot) => {
            let overlaid =
                apply_sidecar_overlays(&state, snapshot, args.conversation_id.as_deref()).await;
            api_ok(&overlaid)
        }
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn reopen_with_companion_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    handle_reopen_action(state, headers, body, ReopenManager::start).await
}

async fn cancel_reopen_with_companion_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    handle_reopen_action(state, headers, body, ReopenManager::cancel).await
}

pub fn build_sidecar_ui_router(ui: Arc<CompanionUiServer>, token: Option<String>) -> Router {
    build_sidecar_ui_router_with_ls_and_update(ui, token, None, None)
}

pub fn build_sidecar_ui_router_with_ls(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    ls_collector: Option<LsCollectorHandle>,
) -> Router {
    build_sidecar_ui_router_with_ls_and_update(ui, token, ls_collector, None)
}

pub fn build_sidecar_ui_router_with_ls_and_update(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    ls_collector: Option<LsCollectorHandle>,
    update_manager: Option<Arc<UpdateManager>>,
) -> Router {
    build_sidecar_ui_router_with_reopen(ui, token, ls_collector, update_manager, None)
}

pub(crate) fn build_sidecar_ui_router_with_reopen(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    ls_collector: Option<LsCollectorHandle>,
    update_manager: Option<Arc<UpdateManager>>,
    reopen_manager: Option<Arc<ReopenManager>>,
) -> Router {
    build_sidecar_ui_router_inner(
        ui,
        token,
        ls_collector,
        update_manager,
        reopen_manager,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) fn build_sidecar_ui_router_with_ls_platform_override(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    ls_collector: Option<LsCollectorHandle>,
    platform_override: Option<HostPlatform>,
) -> Router {
    build_sidecar_ui_router_inner(ui, token, ls_collector, None, None, platform_override)
}

fn build_sidecar_ui_router_inner(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    ls_collector: Option<LsCollectorHandle>,
    update_manager: Option<Arc<UpdateManager>>,
    reopen_manager: Option<Arc<ReopenManager>>,
    #[cfg(test)] ls_refresh_platform_override: Option<HostPlatform>,
) -> Router {
    let ollama_balance = Arc::new(OllamaBalanceCache::new(Arc::clone(&ui)));
    let session_usage = Arc::new(SessionUsageCache::new(Arc::clone(&ui)));
    let state = SidecarUiState {
        ui,
        token: token.map(Arc::new),
        antigravity_subscription: ls_collector
            .as_ref()
            .map(|c| Arc::new(AntigravitySubscriptionCache::new(c.ls_client().clone()))),
        ollama_balance,
        session_usage,
        ls_collector,
        update_manager,
        reopen_manager,
        #[cfg(test)]
        ls_refresh_platform_override,
    };
    Router::new()
        .route("/", get(index_handler))
        .route("/_api/get_settings", post(get_settings_handler))
        .route("/_api/get_usage", post(get_usage_handler))
        .route("/_api/save_settings", post(save_settings_handler))
        .route("/_api/test_connection", post(test_connection_handler))
        .route(
            "/_api/get_openrouter_models",
            post(get_openrouter_models_handler),
        )
        .route("/_api/get_openrouter_key", post(get_openrouter_key_handler))
        .route(
            "/_api/set_launcher_integration",
            post(set_launcher_integration_handler),
        )
        .route("/_api/get_opencode_go", post(get_opencode_go_handler))
        .route("/_api/save_opencode_go", post(save_opencode_go_handler))
        .route("/_api/test_opencode_go", post(test_opencode_go_handler))
        .route("/_api/start_codex_login", post(start_codex_login_handler))
        .route("/_api/cancel_codex_login", post(cancel_codex_login_handler))
        .route(
            "/_api/complete_codex_login",
            post(complete_codex_login_handler),
        )
        .route("/_api/disconnect_codex", post(disconnect_codex_handler))
        .route("/_api/get_update_status", post(get_update_status_handler))
        .route("/_api/check_update", post(check_update_handler))
        .route("/_api/start_upgrade", post(start_upgrade_handler))
        .route(
            "/_api/reopen_with_companion",
            post(reopen_with_companion_handler),
        )
        .route(
            "/_api/cancel_reopen_with_companion",
            post(cancel_reopen_with_companion_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_SIDECAR_API_BODY_BYTES))
        .with_state(state)
}

pub async fn bind_and_spawn_sidecar_ui<F>(
    config_path: PathBuf,
    sidecar_cfg: SidecarUiConfig,
    shutdown: F,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    bind_and_spawn_sidecar_ui_with_auth_and_ls(config_path, sidecar_cfg, None, None, None, shutdown)
        .await
}

pub async fn bind_and_spawn_sidecar_ui_with_ls<F>(
    config_path: PathBuf,
    sidecar_cfg: SidecarUiConfig,
    ls_collector: Option<LsCollectorHandle>,
    shutdown: F,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    bind_and_spawn_sidecar_ui_with_auth_and_ls(
        config_path,
        sidecar_cfg,
        None,
        None,
        ls_collector,
        shutdown,
    )
    .await
}

pub async fn bind_and_spawn_sidecar_ui_with_auth_and_ls<F>(
    config_path: PathBuf,
    sidecar_cfg: SidecarUiConfig,
    auth_store: Option<Arc<dyn AuthStore>>,
    codex_auth: Option<Arc<CodexAuthManager>>,
    ls_collector: Option<LsCollectorHandle>,
    shutdown: F,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    bind_and_spawn_sidecar_ui_with_auth_ls_and_openrouter_cache(
        config_path,
        sidecar_cfg,
        auth_store,
        codex_auth,
        ls_collector,
        None,
        shutdown,
    )
    .await
}

pub async fn bind_and_spawn_sidecar_ui_with_auth_ls_and_openrouter_cache<F>(
    config_path: PathBuf,
    sidecar_cfg: SidecarUiConfig,
    auth_store: Option<Arc<dyn AuthStore>>,
    codex_auth: Option<Arc<CodexAuthManager>>,
    ls_collector: Option<LsCollectorHandle>,
    openrouter_metadata_cache: Option<OpenRouterMetadataCache>,
    shutdown: F,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let (update_manager, reopen_manager) = {
        let cfg = Config::load_or_default(&config_path).unwrap_or_default();
        match resolve_runtime_data_dir(&cfg) {
            Ok(runtime_data_dir) => {
                let opts =
                    UpdateManagerOptions::for_paths(config_path.clone(), runtime_data_dir.clone());
                let update_manager = match UpdateManager::new(opts) {
                    Ok(mgr) => Some(Arc::new(mgr)),
                    Err(err) => {
                        tracing::debug!(error = %err, "failed to initialize UpdateManager");
                        None
                    }
                };
                let reopen_manager =
                    ReopenManager::for_current_process(&runtime_data_dir, config_path.clone())
                        .map(Arc::new);
                if reopen_manager.is_none() {
                    tracing::debug!("failed to initialize ReopenManager");
                }
                (update_manager, reopen_manager)
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "failed to resolve runtime data dir for sidecar managers"
                );
                (None, None)
            }
        }
    };

    // The Settings card lists the live OpenCode Go catalog.
    companion_providers::enable_opencode_go_catalog_refresh();
    let mut ui_options = UiServerOptions::default();
    if let Some(store) = auth_store {
        ui_options = ui_options.with_auth_store_override(store);
    }
    if let Some(manager) = codex_auth {
        ui_options = ui_options.with_codex_auth_override(manager);
    }
    if let Some(ref upd) = update_manager {
        let upd_for_snapshot = Arc::clone(upd);
        ui_options = ui_options.with_update_status_provider(Arc::new(move |cfg| {
            Some(upd_for_snapshot.snapshot_for_config(cfg))
        }));
    }
    if let Some(agy_projects_dir) = companion_core::default_agy_projects_dir() {
        ui_options = ui_options.with_agy_projects_dir(agy_projects_dir);
    }
    if let Some(cache) = openrouter_metadata_cache {
        ui_options = ui_options.with_openrouter_metadata_cache(cache);
    }
    let ui = Arc::new(CompanionUiServer::with_options(config_path, ui_options)?);
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), sidecar_cfg.port);
    let listener = TcpListener::bind(addr).await?;
    let bound_addr = listener.local_addr()?;
    if bound_addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "sidecar UI listener must bind to 127.0.0.1",
        )));
    }
    let (update_shutdown_tx, update_shutdown_rx) = tokio::sync::watch::channel(false);
    let update_loop_handle = update_manager
        .as_ref()
        .map(|mgr| mgr.spawn_background_loop(update_shutdown_rx));

    let router = build_sidecar_ui_router_with_reopen(
        ui,
        sidecar_cfg.token,
        ls_collector,
        update_manager,
        reopen_manager,
    );
    tracing::info!(
        addr = %bound_addr,
        "agy-companion sidecar Web UI listening"
    );
    let handle = tokio::spawn(async move {
        let shutdown_with_notify = async move {
            shutdown.await;
            let _ = update_shutdown_tx.send(true);
        };
        if let Err(err) = axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_with_notify)
            .await
        {
            tracing::warn!(error = %err, "sidecar Web UI server exited with error");
        }
        if let Some(bg) = update_loop_handle {
            bg.abort();
        }
    });
    Ok((bound_addr, handle))
}

#[cfg(test)]
mod tests;
