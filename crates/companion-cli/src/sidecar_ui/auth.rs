use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::response::Response;
pub(in crate::sidecar_ui) use companion_core::token::constant_time_eq;
use companion_core::{CheckTrigger, Config};
use companion_ui::SaveSettingsArgs;
use companion_ui::types::HostSurface;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpListener;

use crate::CliError;
use crate::daemon::resolve_runtime_data_dir;
use crate::update_manager::{UpdateManager, UpdateManagerOptions};

use super::{SidecarUiState, build_sidecar_ui_router_inner, build_ui_options, ls_snapshot};

pub const SIDECAR_TOKEN_HEADER: &str = "x-sidecar-token";
pub const BROWSER_AUTH_COOKIE_NAME: &str = "agyc_ui";
pub const BROWSER_CODE_TTL_DEFAULT: Duration = Duration::from_secs(60);
pub const BROWSER_CODE_TTL_LONG: Duration = Duration::from_secs(300);

pub(super) const SIDECAR_UI_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'self'; font-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";
pub(super) const STANDALONE_UI_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'self'; font-src 'none'; frame-src 'none'; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";
const BROWSER_AUTH_META: &str = r#"<meta name="agyc-auth-mode" content="browser">"#;

pub struct ActivityTracker {
    started_at: Instant,
    last_activity_ms: AtomicU64,
    in_flight: AtomicUsize,
}

impl Default for ActivityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivityTracker {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
            in_flight: AtomicUsize::new(0),
        }
    }

    pub fn touch(&self) {
        let elapsed = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_activity_ms.store(elapsed, Ordering::Relaxed);
    }

    pub fn idle_duration(&self) -> Duration {
        let now = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        Duration::from_millis(now.saturating_sub(last))
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn last_activity_ms(&self) -> u64 {
        self.last_activity_ms.load(Ordering::Relaxed)
    }

    pub(super) fn enter(&self) -> ActivityInFlightGuard<'_> {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        ActivityInFlightGuard(self)
    }
}

pub(super) struct ActivityInFlightGuard<'a>(&'a ActivityTracker);

impl Drop for ActivityInFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

struct BootstrapCodeEntry {
    code: String,
    expires_at: Instant,
}

#[derive(Clone)]
pub(crate) struct BrowserAuthState {
    sidecar_token: Arc<String>,
    reload_cookie_secret: Arc<String>,
    bootstrap_code: Arc<Mutex<Option<BootstrapCodeEntry>>>,
    bound_port: Arc<AtomicU16>,
}

impl BrowserAuthState {
    pub(crate) fn new(long_ttl: bool) -> Result<Self, CliError> {
        let ttl = if long_ttl {
            BROWSER_CODE_TTL_LONG
        } else {
            BROWSER_CODE_TTL_DEFAULT
        };
        Self::with_ttl(ttl)
    }

    pub(crate) fn with_ttl(ttl: Duration) -> Result<Self, CliError> {
        let sidecar_token = companion_core::generate_bearer_token()
            .map_err(|err| CliError::Io(std::io::Error::other(err.to_string())))?;
        let reload_cookie_secret = companion_core::generate_bearer_token()
            .map_err(|err| CliError::Io(std::io::Error::other(err.to_string())))?;
        let code = companion_core::generate_bearer_token()
            .map_err(|err| CliError::Io(std::io::Error::other(err.to_string())))?;
        let expires_at = Instant::now() + ttl;
        Ok(Self {
            sidecar_token: Arc::new(sidecar_token),
            reload_cookie_secret: Arc::new(reload_cookie_secret),
            bootstrap_code: Arc::new(Mutex::new(Some(BootstrapCodeEntry { code, expires_at }))),
            bound_port: Arc::new(AtomicU16::new(0)),
        })
    }

    pub(crate) fn set_bound_port(&self, port: u16) {
        self.bound_port.store(port, Ordering::Relaxed);
    }

    pub(crate) fn sidecar_token(&self) -> Arc<String> {
        Arc::clone(&self.sidecar_token)
    }

    pub(crate) fn current_bootstrap_code(&self) -> Option<String> {
        self.bootstrap_code
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|entry| entry.code.clone())
    }

    fn verify_csrf_headers(&self, headers: &HeaderMap) -> bool {
        let port = self.bound_port.load(Ordering::Relaxed);
        if port == 0 {
            return false;
        }
        let expected_host = format!("127.0.0.1:{port}");
        let expected_origin = format!("http://127.0.0.1:{port}");

        let Some(host) = single_header_str(headers, header::HOST) else {
            return false;
        };
        let Some(origin) = single_header_str(headers, header::ORIGIN) else {
            return false;
        };
        let Some(sec_fetch_site) = single_header_str(headers, "sec-fetch-site") else {
            return false;
        };

        host == expected_host && origin == expected_origin && sec_fetch_site == "same-origin"
    }

    fn consume_bootstrap_code(&self, provided: &str) -> bool {
        let mut guard = self
            .bootstrap_code
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.as_ref() else {
            return false;
        };
        if Instant::now() > entry.expires_at {
            *guard = None;
            return false;
        }
        if !constant_time_eq(provided.as_bytes(), entry.code.as_bytes()) {
            return false;
        }
        *guard = None;
        true
    }

    fn verify_reload_cookie(&self, headers: &HeaderMap) -> bool {
        let mut matched: Option<&str> = None;
        for hv in headers.get_all(header::COOKIE) {
            let Ok(raw) = hv.to_str() else {
                return false;
            };
            for part in raw.split(';') {
                let Some((name, value)) = part.split_once('=') else {
                    continue;
                };
                if name.trim() == BROWSER_AUTH_COOKIE_NAME {
                    if matched.is_some() {
                        return false;
                    }
                    matched = Some(value.trim());
                }
            }
        }
        let Some(cookie_val) = matched else {
            return false;
        };
        constant_time_eq(cookie_val.as_bytes(), self.reload_cookie_secret.as_bytes())
    }
}

fn single_header_str(headers: &HeaderMap, name: impl http::header::AsHeaderName) -> Option<&str> {
    let mut iter = headers.get_all(name).iter();
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

pub(super) fn has_json_content_type(headers: &HeaderMap) -> bool {
    let Some(ct) = single_header_str(headers, header::CONTENT_TYPE) else {
        return false;
    };
    ct.split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
}

pub(super) fn verify_token(state: &SidecarUiState, headers: &HeaderMap) -> bool {
    let Some(expected) = state.token.as_deref() else {
        return true;
    };
    let Some(provided) = single_header_str(headers, SIDECAR_TOKEN_HEADER) else {
        return false;
    };
    constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

pub(in crate::sidecar_ui) fn json_response(
    status: StatusCode,
    body: serde_json::Value,
) -> Response {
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

pub(in crate::sidecar_ui) fn api_error(status: StatusCode, message: impl Into<String>) -> Response {
    json_response(
        status,
        serde_json::json!({
            "ok": false,
            "error": message.into(),
        }),
    )
}

pub(in crate::sidecar_ui) fn api_ok<T: serde::Serialize>(payload: &T) -> Response {
    match serde_json::to_value(payload) {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to serialize response: {err}"),
        ),
    }
}

pub(in crate::sidecar_ui) fn reject_invalid_api_request(
    state: &SidecarUiState,
    headers: &HeaderMap,
) -> Option<Response> {
    if !verify_token(state, headers) {
        return Some(api_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    if !has_json_content_type(headers) {
        return Some(api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        ));
    }
    state.activity.touch();
    None
}

pub(super) fn parse_optional_json<T: DeserializeOwned + Default>(
    body: &[u8],
) -> Result<T, Box<Response>> {
    if body.is_empty() {
        Ok(T::default())
    } else {
        serde_json::from_slice(body).map_err(|err| {
            Box::new(api_error(
                StatusCode::BAD_REQUEST,
                format!("invalid request: {err}"),
            ))
        })
    }
}

pub(super) fn parse_required_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, Box<Response>> {
    serde_json::from_slice(body).map_err(|err| {
        Box::new(api_error(
            StatusCode::BAD_REQUEST,
            format!("invalid request: {err}"),
        ))
    })
}

pub(super) fn reject_non_empty_json(body: &[u8]) -> Option<Response> {
    if body.is_empty() {
        return None;
    }
    match serde_json::from_slice::<EmptyHttpArgs>(body) {
        Ok(_) => None,
        Err(err) => Some(api_error(
            StatusCode::BAD_REQUEST,
            format!("invalid request: {err}"),
        )),
    }
}

pub(super) async fn track_api_in_flight(
    State(activity): State<Arc<ActivityTracker>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let _guard = activity.enter();
    next.run(req).await
}

pub(super) async fn index_handler(State(state): State<SidecarUiState>) -> Response {
    match state.ui.load_ui_html().await {
        Ok(html) => {
            if let Some(ref manager) = state.update_manager {
                manager.acknowledge_panel_loaded();
            }
            let is_standalone = state.host_surface == HostSurface::StandaloneBrowser;
            let html = if is_standalone {
                inject_browser_auth_meta(html)
            } else {
                html
            };
            let csp = if is_standalone {
                STANDALONE_UI_CSP
            } else {
                SIDECAR_UI_CSP
            };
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
                HeaderValue::from_static(csp),
            );
            if is_standalone {
                headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
            }
            resp
        }
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

pub(super) fn inject_browser_auth_meta(html: String) -> String {
    if html.contains(BROWSER_AUTH_META) {
        return html;
    }
    if let Some(idx) = html
        .as_bytes()
        .windows(7)
        .position(|w| w.eq_ignore_ascii_case(b"</head>"))
    {
        let mut out = String::with_capacity(html.len() + BROWSER_AUTH_META.len());
        out.push_str(&html[..idx]);
        out.push_str(BROWSER_AUTH_META);
        out.push_str(&html[idx..]);
        out
    } else {
        format!("{BROWSER_AUTH_META}{html}")
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::sidecar_ui) struct EmptyHttpArgs {}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConversationIdHttpArgs {
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GetSettingsHttpArgs {
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
    #[serde(default)]
    pub(super) wake: Option<bool>,
    #[serde(default)]
    pub(super) online: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GetUpdateStatusHttpArgs {
    #[serde(default)]
    pub(super) wake: Option<bool>,
    #[serde(default)]
    pub(super) online: Option<bool>,
}

pub(super) fn ui_poll_trigger(wake: Option<bool>, online: Option<bool>) -> CheckTrigger {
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
pub(super) struct CompleteCodexLoginHttpArgs {
    pub(super) callback_input: String,
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
}

pub(super) fn parse_save_settings_http_args(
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
pub(super) struct SetLauncherHttpArgs {
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_custom_endpoint_timeout_secs() -> u64 {
    companion_core::DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS
}

fn default_custom_session_id_header() -> String {
    companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SaveCustomEndpointHttpArgs {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) base_url: String,
    #[serde(default = "default_true")]
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) preset: Option<String>,
    #[serde(default)]
    pub(super) enabled_models: Vec<String>,
    #[serde(default)]
    pub(super) manual_models: Vec<companion_core::CustomManualModelConfig>,
    #[serde(default)]
    pub(super) model_metadata:
        std::collections::BTreeMap<String, companion_core::CustomModelMetadata>,
    #[serde(default = "default_custom_endpoint_timeout_secs")]
    pub(super) timeout_secs: u64,
    #[serde(default = "default_custom_session_id_header")]
    pub(super) session_id_header: String,
    #[serde(default)]
    pub(super) capabilities: Option<companion_core::ChatCompletionCapabilities>,
    #[serde(default)]
    pub(super) api_key: Option<companion_ui::ApiKeyPatch>,
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
}

impl SaveCustomEndpointHttpArgs {
    pub(super) fn into_parts(self) -> (Option<String>, companion_ui::SaveCustomEndpointArgs) {
        (
            self.conversation_id,
            companion_ui::SaveCustomEndpointArgs {
                id: self.id,
                name: self.name,
                base_url: self.base_url,
                enabled: self.enabled,
                preset: self.preset,
                enabled_models: self.enabled_models,
                manual_models: self.manual_models,
                model_metadata: self.model_metadata,
                timeout_secs: self.timeout_secs,
                session_id_header: self.session_id_header,
                capabilities: self.capabilities,
                api_key: self.api_key,
            },
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeleteCustomEndpointHttpArgs {
    pub(super) id: String,
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
}

pub(super) async fn bind_loopback_ui_listener(
    port: u16,
    label: &str,
) -> Result<(TcpListener, SocketAddr), CliError> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let listener = TcpListener::bind(addr).await?;
    let bound_addr = listener.local_addr()?;
    if bound_addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{label} listener must bind to 127.0.0.1"),
        )));
    }
    Ok((listener, bound_addr))
}

pub struct StandaloneUiSpawned {
    pub addr: SocketAddr,
    pub code: String,
    pub activity: Arc<ActivityTracker>,
    pub handle: tokio::task::JoinHandle<()>,
}

pub async fn bind_and_spawn_standalone_ui<F>(
    config_path: PathBuf,
    port: u16,
    long_ttl: bool,
    shutdown: F,
) -> Result<StandaloneUiSpawned, CliError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let browser_auth = BrowserAuthState::new(long_ttl)?;
    let code = browser_auth
        .current_bootstrap_code()
        .ok_or_else(|| CliError::Io(std::io::Error::other("missing bootstrap code")))?;

    let update_manager = {
        let cfg = Config::load_or_default(&config_path).unwrap_or_default();
        match resolve_runtime_data_dir(&cfg) {
            Ok(runtime_data_dir) => {
                let opts = UpdateManagerOptions::for_paths(config_path.clone(), runtime_data_dir);
                UpdateManager::new(opts).ok().map(Arc::new)
            }
            Err(_) => None,
        }
    };

    let ui_options = build_ui_options(None, None, update_manager.as_ref(), None, None);
    let ui = Arc::new(companion_ui::CompanionUiServer::with_options(
        config_path,
        ui_options,
    )?);

    let (listener, bound_addr) = bind_loopback_ui_listener(port, "standalone UI").await?;
    browser_auth.set_bound_port(bound_addr.port());

    let (update_shutdown_tx, update_shutdown_rx) = tokio::sync::watch::channel(false);
    let update_loop_handle = update_manager
        .as_ref()
        .map(|mgr| mgr.spawn_background_loop(update_shutdown_rx));

    let activity = Arc::new(ActivityTracker::new());
    let sidecar_token = (*browser_auth.sidecar_token()).clone();
    let router = build_sidecar_ui_router_inner(
        ui,
        Some(sidecar_token),
        None,
        ls_snapshot::current_epoch_ms(),
        None,
        None,
        update_manager,
        None,
        HostSurface::StandaloneBrowser,
        Some(browser_auth),
        Arc::clone(&activity),
        #[cfg(test)]
        None,
    );
    tracing::info!(
        addr = %bound_addr,
        "agy-companion standalone Web UI listening"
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
            tracing::warn!(error = %err, "standalone Web UI server exited with error");
        }
        if let Some(bg) = update_loop_handle {
            bg.abort();
        }
    });

    Ok(StandaloneUiSpawned {
        addr: bound_addr,
        code,
        activity,
        handle,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeHttpArgs {
    code: String,
}

pub(super) async fn exchange_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let _in_flight = state.activity.enter();
    if state.host_surface != HostSurface::StandaloneBrowser {
        return api_error(StatusCode::NOT_FOUND, "not found");
    }
    let Some(ref browser_auth) = state.browser_auth else {
        return api_error(StatusCode::NOT_FOUND, "not found");
    };
    if !browser_auth.verify_csrf_headers(&headers) {
        return api_error(StatusCode::FORBIDDEN, "forbidden");
    }
    if !has_json_content_type(&headers) {
        return api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        );
    }
    let args: ExchangeHttpArgs = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}")),
    };
    if !browser_auth.consume_bootstrap_code(&args.code) {
        return api_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    state.activity.touch();
    let cookie_val = format!(
        "{BROWSER_AUTH_COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/_api/refresh_token",
        browser_auth.reload_cookie_secret
    );
    let mut resp = json_response(
        StatusCode::OK,
        serde_json::json!({
            "ok": true,
            "token": browser_auth.sidecar_token.as_str(),
        }),
    );
    if let Ok(hv) = HeaderValue::from_str(&cookie_val) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

pub(super) async fn refresh_token_handler(
    State(state): State<SidecarUiState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let _in_flight = state.activity.enter();
    if state.host_surface != HostSurface::StandaloneBrowser {
        return api_error(StatusCode::NOT_FOUND, "not found");
    }
    let Some(ref browser_auth) = state.browser_auth else {
        return api_error(StatusCode::NOT_FOUND, "not found");
    };
    if !browser_auth.verify_csrf_headers(&headers) {
        return api_error(StatusCode::FORBIDDEN, "forbidden");
    }
    if !has_json_content_type(&headers) {
        return api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content-type must be application/json",
        );
    }
    if !body.is_empty()
        && let Err(err) = serde_json::from_slice::<EmptyHttpArgs>(&body)
    {
        return api_error(StatusCode::BAD_REQUEST, format!("invalid request: {err}"));
    }
    if !browser_auth.verify_reload_cookie(&headers) {
        return api_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    state.activity.touch();
    json_response(
        StatusCode::OK,
        serde_json::json!({
            "ok": true,
            "token": browser_auth.sidecar_token.as_str(),
        }),
    )
}
