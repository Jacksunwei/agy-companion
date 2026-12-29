use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::response::Response;
use axum::routing::{get, post};
use companion_core::{AuthStore, CheckTrigger, Config, HostPlatform, InstallChannel, UsageRange};
use companion_providers::{CodexAuthManager, LocalOllamaCatalogCache};
use companion_ui::types::{
    GetOllamaLocalModelsArgs, GetOpenRouterKeyArgs, GetOpenRouterModelsArgs, HostSurface,
    OpenRouterMetadataCache,
};
use companion_ui::{
    CompanionUiServer, GetUsageArgs, SaveSettingsArgs, SettingsSnapshot, TestConnectionArgs,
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

mod caches;
#[cfg(feature = "dev-debug")]
mod dev_debug;
pub(crate) mod ls_snapshot;
pub mod surface;
use caches::{AntigravitySubscriptionCache, SessionUsageCache};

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
    bridge_token: Option<Arc<String>>,
    started_at_ms: u64,
    auth_store: Option<Arc<dyn AuthStore>>,
    ls_collector: Option<LsCollectorHandle>,
    antigravity_subscription: Option<Arc<AntigravitySubscriptionCache>>,
    session_usage: Arc<SessionUsageCache>,
    update_manager: Option<Arc<UpdateManager>>,
    reopen_manager: Option<Arc<ReopenManager>>,
    host_surface: HostSurface,
    #[cfg(test)]
    ls_refresh_platform_override: Option<HostPlatform>,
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
        snapshot.antigravity_subscription = None;
        snapshot.antigravity_subscription_state = None;
        return snapshot;
    };
    let (subscription, subscription_state) = state
        .antigravity_subscription
        .as_ref()
        .map(AntigravitySubscriptionCache::get)
        .unwrap_or((None, None));
    snapshot.antigravity_subscription = subscription;
    snapshot.antigravity_subscription_state = subscription_state;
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
    snapshot.host_surface = state.host_surface;
    state.ui.schedule_ollama_balance_refresh(&mut snapshot);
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
                || p.ollama_local.is_some()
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

fn supports_ls_catalog_refresh(platform: HostPlatform, host_surface: HostSurface) -> bool {
    matches!(platform, HostPlatform::Macos | HostPlatform::Linux)
        || host_surface == HostSurface::HubSidecar
}

async fn force_refresh_ls_catalog_if_ready(
    state: &SidecarUiState,
    platform: HostPlatform,
    proxy_reachable: bool,
    hybrid_active: bool,
) -> bool {
    if !supports_ls_catalog_refresh(
        effective_ls_refresh_platform(state, platform),
        state.host_surface,
    ) {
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
            tracing::info!("force-refreshed Antigravity LS model catalog");
            true
        }
        Err(err) => {
            tracing::info!(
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

pub(super) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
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

pub(super) fn json_response(status: StatusCode, body: serde_json::Value) -> Response {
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

pub(super) fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    json_response(
        status,
        serde_json::json!({
            "ok": false,
            "error": message.into(),
        }),
    )
}

pub(super) fn api_ok<T: serde::Serialize>(payload: &T) -> Response {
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
    match state
        .ui
        .save_settings_snapshot(settings, conversation_id.as_deref())
        .await
    {
        Ok(mut snapshot) => {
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
    match state.ui.test_connection_payload(args.provider).await {
        Ok(payload) => api_ok(&payload),
        Err(msg) => api_error(StatusCode::BAD_REQUEST, msg),
    }
}

async fn get_ollama_local_models_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(resp) = reject_invalid_api_request(&state, &headers) {
        return resp;
    }
    let args: GetOllamaLocalModelsArgs = if body.is_empty() {
        GetOllamaLocalModelsArgs::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
            }
        }
    };
    match state.ui.get_ollama_local_models(args).await {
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
            if catalog_mutated && state.ls_collector.is_some() {
                let (platform, proxy_reachable, hybrid_active) =
                    state.ui.ls_refresh_readiness().await;
                payload.ls_catalog_refreshed = force_refresh_ls_catalog_if_ready(
                    &state,
                    platform,
                    proxy_reachable,
                    hybrid_active,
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
    build_sidecar_ui_router_with_surface(
        ui,
        token,
        ls_collector,
        update_manager,
        reopen_manager,
        HostSurface::DesktopSidecar,
    )
}

pub(crate) fn build_sidecar_ui_router_with_surface(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    ls_collector: Option<LsCollectorHandle>,
    update_manager: Option<Arc<UpdateManager>>,
    reopen_manager: Option<Arc<ReopenManager>>,
    host_surface: HostSurface,
) -> Router {
    build_sidecar_ui_router_inner(
        ui,
        token,
        None,
        ls_snapshot::current_epoch_ms(),
        None,
        ls_collector,
        update_manager,
        reopen_manager,
        host_surface,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) fn build_sidecar_ui_router_with_token(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    bridge_token: Option<String>,
    started_at_ms: u64,
    auth_store: Option<Arc<dyn AuthStore>>,
    ls_collector: Option<LsCollectorHandle>,
) -> Router {
    build_sidecar_ui_router_inner(
        ui,
        token,
        bridge_token,
        started_at_ms,
        auth_store,
        ls_collector,
        None,
        None,
        HostSurface::DesktopSidecar,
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
    build_sidecar_ui_router_with_ls_platform_and_surface(
        ui,
        token,
        ls_collector,
        platform_override,
        HostSurface::DesktopSidecar,
    )
}

#[cfg(test)]
pub(crate) fn build_sidecar_ui_router_with_ls_platform_and_surface(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    ls_collector: Option<LsCollectorHandle>,
    platform_override: Option<HostPlatform>,
    host_surface: HostSurface,
) -> Router {
    build_sidecar_ui_router_inner(
        ui,
        token,
        None,
        ls_snapshot::current_epoch_ms(),
        None,
        ls_collector,
        None,
        None,
        host_surface,
        platform_override,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_sidecar_ui_router_inner(
    ui: Arc<CompanionUiServer>,
    token: Option<String>,
    bridge_token: Option<String>,
    started_at_ms: u64,
    auth_store: Option<Arc<dyn AuthStore>>,
    ls_collector: Option<LsCollectorHandle>,
    update_manager: Option<Arc<UpdateManager>>,
    reopen_manager: Option<Arc<ReopenManager>>,
    host_surface: HostSurface,
    #[cfg(test)] ls_refresh_platform_override: Option<HostPlatform>,
) -> Router {
    let session_usage = Arc::new(SessionUsageCache::new(Arc::clone(&ui)));
    let state = SidecarUiState {
        ui,
        token: token.map(Arc::new),
        bridge_token: bridge_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .map(Arc::new),
        started_at_ms,
        auth_store,
        antigravity_subscription: ls_collector
            .as_ref()
            .map(|c| Arc::new(AntigravitySubscriptionCache::new(c.ls_client().clone()))),
        session_usage,
        ls_collector,
        update_manager,
        reopen_manager: reopen_manager.filter(|_| host_surface == HostSurface::DesktopSidecar),
        host_surface,
        #[cfg(test)]
        ls_refresh_platform_override,
    };
    let router = Router::new()
        .route("/", get(index_handler))
        .route(
            "/_bridge/v1/ls-snapshot",
            get(ls_snapshot::ls_snapshot_handler),
        )
        .route("/_api/get_settings", post(get_settings_handler))
        .route("/_api/get_usage", post(get_usage_handler))
        .route("/_api/save_settings", post(save_settings_handler))
        .route("/_api/test_connection", post(test_connection_handler))
        .route(
            "/_api/get_ollama_local_models",
            post(get_ollama_local_models_handler),
        )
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
        );
    #[cfg(feature = "dev-debug")]
    let router = router
        .route(
            "/_api/get_debug_config",
            post(dev_debug::get_debug_config_handler),
        )
        .route(
            "/_api/set_debug_config",
            post(dev_debug::set_debug_config_handler),
        );
    router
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
    bind_and_spawn_sidecar_ui_with_caches(
        config_path,
        sidecar_cfg,
        auth_store,
        codex_auth,
        ls_collector,
        openrouter_metadata_cache,
        None,
        shutdown,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn bind_and_spawn_sidecar_ui_with_caches<F>(
    config_path: PathBuf,
    sidecar_cfg: SidecarUiConfig,
    auth_store: Option<Arc<dyn AuthStore>>,
    codex_auth: Option<Arc<CodexAuthManager>>,
    ls_collector: Option<LsCollectorHandle>,
    openrouter_metadata_cache: Option<OpenRouterMetadataCache>,
    local_ollama_catalog: Option<Arc<LocalOllamaCatalogCache>>,
    shutdown: F,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let host_surface = tokio::task::spawn_blocking(surface::detect_sidecar_host_surface)
        .await
        .unwrap_or(HostSurface::DesktopSidecar);

    let (runtime_data_dir, update_manager, reopen_manager) = {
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
                let reopen_manager = if host_surface == HostSurface::DesktopSidecar {
                    let mgr =
                        ReopenManager::for_current_process(&runtime_data_dir, config_path.clone())
                            .map(Arc::new);
                    if mgr.is_none() {
                        tracing::debug!("failed to initialize ReopenManager");
                    }
                    mgr
                } else {
                    None
                };
                (Some(runtime_data_dir), update_manager, reopen_manager)
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "failed to resolve runtime data dir for sidecar managers"
                );
                (None, None, None)
            }
        }
    };

    // The Settings card lists the live OpenCode Go catalog.
    companion_providers::enable_opencode_go_catalog_refresh();
    let mut ui_options = UiServerOptions::default();
    if let Some(ref store) = auth_store {
        ui_options = ui_options.with_auth_store_override(Arc::clone(store));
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
    if let Some(cache) = local_ollama_catalog {
        ui_options = ui_options.with_local_ollama_catalog(cache);
    }
    let ui = Arc::new(CompanionUiServer::with_options(config_path, ui_options)?);
    let bridge_token = companion_core::generate_bearer_token()
        .map_err(|err| CliError::Io(std::io::Error::other(err.to_string())))?;
    let started_at_ms = ls_snapshot::current_epoch_ms();
    let ls_address = ls_collector
        .as_ref()
        .map(|c| ls_snapshot::format_ls_endpoint(c.ls_client().endpoint()));

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), sidecar_cfg.port);
    let listener = TcpListener::bind(addr).await?;
    let bound_addr = listener.local_addr()?;
    if bound_addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "sidecar UI listener must bind to 127.0.0.1",
        )));
    }

    let snapshot_guard = if let Some(dir) = runtime_data_dir {
        let snapshot_info = ls_snapshot::SidecarSnapshotDiscoveryInfo {
            schema_version: 1,
            pid: std::process::id(),
            port: bound_addr.port(),
            token: bridge_token.clone(),
            ls_address,
            started_at_ms,
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        match tokio::task::spawn_blocking(
            move || -> Result<ls_snapshot::SidecarSnapshotGuard, CliError> {
                ls_snapshot::cleanup_stale_sidecar_snapshot_files(&dir);
                ls_snapshot::write_sidecar_snapshot_file(&dir, &snapshot_info)
            },
        )
        .await
        {
            Ok(Ok(guard)) => Some(guard),
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "failed to write sidecar snapshot discovery file; continuing sidecar startup"
                );
                None
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "sidecar snapshot discovery file task panicked; continuing sidecar startup"
                );
                None
            }
        }
    } else {
        None
    };

    let (update_shutdown_tx, update_shutdown_rx) = tokio::sync::watch::channel(false);
    let update_loop_handle = update_manager
        .as_ref()
        .map(|mgr| mgr.spawn_background_loop(update_shutdown_rx));

    let router = build_sidecar_ui_router_inner(
        ui,
        sidecar_cfg.token,
        Some(bridge_token),
        started_at_ms,
        auth_store,
        ls_collector,
        update_manager,
        reopen_manager,
        host_surface,
        #[cfg(test)]
        None,
    );
    tracing::info!(
        addr = %bound_addr,
        "agy-companion sidecar Web UI listening"
    );
    let handle = tokio::spawn(async move {
        let _snapshot_guard = snapshot_guard;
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
