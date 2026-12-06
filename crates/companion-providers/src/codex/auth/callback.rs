use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::header::{CACHE_CONTROL, CONNECTION, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use companion_core::{CodexCredentials, CoreError, SecretString};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use url::{Url, form_urlencoded};

use super::jwt::is_header_safe_ascii;
use crate::{BoxFuture, ProviderError};

pub const CODEX_CALLBACK_PORT: u16 = 1455;
pub const CODEX_CALLBACK_PATH: &str = "/auth/callback";

const MAX_MANUAL_CALLBACK_INPUT_BYTES: usize = 8 * 1024;
const CANCEL_TEARDOWN_GRACE: Duration = Duration::from_millis(50);
const CALLBACK_DRAIN_GRACE: Duration = Duration::from_secs(2);

const HTML_SIGNED_IN: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Antigravity Companion</title></head><body><h1>Signed in — return to Antigravity</h1><p>Authentication succeeded. You may close this browser tab.</p></body></html>";
const HTML_INVALID_STATE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Antigravity Companion</title></head><body><h1>Invalid or expired sign-in state — return to Antigravity</h1><p>Please restart sign-in from Antigravity Companion settings.</p></body></html>";
const HTML_OAUTH_DENIED: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Antigravity Companion</title></head><body><h1>Sign-in was canceled or denied — return to Antigravity</h1><p>No existing credentials were modified.</p></body></html>";
const HTML_EXCHANGE_FAILED: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Antigravity Companion</title></head><body><h1>Sign-in failed — return to Antigravity and try again</h1><p>Token exchange could not be completed.</p></body></html>";

const X_CONTENT_TYPE_OPTIONS: HeaderName = HeaderName::from_static("x-content-type-options");

pub(super) struct PendingLogin {
    pub(super) session_id: u64,
    pub(super) code_verifier: SecretString,
    pub(super) state: SecretString,
    pub(super) redirect_uri: String,
    pub(super) expires_at: Instant,
    pub(super) exchanging: bool,
    pub(super) cancel_tx: Option<oneshot::Sender<()>>,
    pub(super) task_handle: Option<JoinHandle<()>>,
}

impl PendingLogin {
    pub(super) fn abort_immediately(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.task_handle.take() {
            handle.abort();
        }
    }
}

pub(super) async fn finish_pending_teardown(mut pending: PendingLogin) {
    if let Some(tx) = pending.cancel_tx.take() {
        let _ = tx.send(());
    }
    if let Some(mut handle) = pending.task_handle.take()
        && tokio::time::timeout(CANCEL_TEARDOWN_GRACE, &mut handle)
            .await
            .is_err()
    {
        handle.abort();
        let _ = handle.await;
    }
}

pub(super) enum CallbackClaim {
    OAuthError(Option<PendingLogin>),
    Exchange {
        code_verifier: SecretString,
        redirect_uri: String,
        start_epoch: u64,
    },
}

pub(super) enum CallbackCommitOutcome {
    Aborted,
    Saved(Option<PendingLogin>),
    SaveFailed(CoreError, Option<PendingLogin>),
}

pub(super) trait CallbackDriver: Send + Sync + 'static {
    fn clear_pending_if_matching(&self, session_id: u64) -> BoxFuture<'_, Option<PendingLogin>>;

    fn claim_callback<'a>(
        &'a self,
        session_id: u64,
        given_state: &'a str,
        has_error: bool,
        has_code: bool,
    ) -> BoxFuture<'a, Option<CallbackClaim>>;

    fn exchange_authorization_code<'a>(
        &'a self,
        code: &'a str,
        redirect_uri: &'a str,
        code_verifier: &'a str,
    ) -> BoxFuture<'a, Result<CodexCredentials, ProviderError>>;

    fn commit_callback_credentials(
        &self,
        session_id: u64,
        start_epoch: u64,
        creds: CodexCredentials,
    ) -> BoxFuture<'_, CallbackCommitOutcome>;
}

pub(super) struct BoundCallback {
    pub(super) listener: Option<TcpListener>,
    pub(super) redirect_uri: String,
    pub(super) callback_listening: bool,
    pub(super) manual_fallback: bool,
    pub(super) callback_port: Option<u16>,
}

pub(super) async fn bind_loopback_callback(bind_port: u16) -> Result<BoundCallback, ProviderError> {
    let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, bind_port));
    let listener_opt = match TcpListener::bind(bind_addr).await {
        Ok(listener) => {
            let local = listener.local_addr().map_err(|err| {
                ProviderError::OAuth(format!("failed to inspect callback listener: {err}"))
            })?;
            if local.ip() != Ipv4Addr::LOCALHOST {
                return Err(ProviderError::OAuth(
                    "OAuth callback listener bound non-loopback interface".to_string(),
                ));
            }
            Some((listener, local.port()))
        }
        Err(err) if err.kind() == ErrorKind::AddrInUse => {
            debug!(
                port = bind_port,
                "Codex OAuth callback port already in use; falling back to manual paste mode"
            );
            None
        }
        Err(err) => {
            return Err(ProviderError::OAuth(format!(
                "failed to bind loopback OAuth callback listener on 127.0.0.1:{bind_port}: {err}"
            )));
        }
    };

    Ok(match listener_opt {
        Some((listener, actual_port)) => BoundCallback {
            listener: Some(listener),
            redirect_uri: format!("http://localhost:{actual_port}{CODEX_CALLBACK_PATH}"),
            callback_listening: true,
            manual_fallback: false,
            callback_port: Some(actual_port),
        },
        None => {
            let fallback_port = if bind_port == 0 {
                CODEX_CALLBACK_PORT
            } else {
                bind_port
            };
            BoundCallback {
                listener: None,
                redirect_uri: format!("http://localhost:{fallback_port}{CODEX_CALLBACK_PATH}"),
                callback_listening: false,
                manual_fallback: true,
                callback_port: None,
            }
        }
    })
}

pub(super) fn spawn_callback_session(
    listener: Option<TcpListener>,
    driver: Weak<dyn CallbackDriver>,
    session_id: u64,
    ttl: Duration,
    cancel_rx: oneshot::Receiver<()>,
) -> JoinHandle<()> {
    if let Some(listener) = listener {
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let callback_state = CallbackRouteState {
            driver: driver.clone(),
            session_id,
            done_tx: Arc::new(Mutex::new(Some(done_tx))),
        };
        let router = Router::new()
            .route(CODEX_CALLBACK_PATH, get(handle_oauth_callback))
            .with_state(callback_state);

        tokio::spawn(async move {
            run_callback_listener(
                listener, router, driver, session_id, ttl, cancel_rx, done_rx,
            )
            .await;
        })
    } else {
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel_rx => {}
                _ = tokio::time::sleep(ttl) => {
                    if let Some(driver) = driver.upgrade() {
                        let _ = driver.clear_pending_if_matching(session_id).await;
                    }
                }
            }
        })
    }
}

#[derive(Clone)]
struct CallbackRouteState {
    driver: Weak<dyn CallbackDriver>,
    session_id: u64,
    done_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

impl CallbackRouteState {
    async fn signal_done(&self) {
        let tx = {
            let mut guard = self.done_tx.lock().await;
            guard.take()
        };
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
    }
}

async fn run_callback_listener(
    listener: TcpListener,
    router: Router,
    driver: Weak<dyn CallbackDriver>,
    session_id: u64,
    ttl: Duration,
    cancel_rx: oneshot::Receiver<()>,
    done_rx: oneshot::Receiver<()>,
) {
    let (graceful_tx, graceful_rx) = oneshot::channel::<()>();
    let mut graceful_tx = Some(graceful_tx);
    let mut serve_fut = Box::pin(std::future::IntoFuture::into_future(
        axum::serve(listener, router).with_graceful_shutdown(async move {
            let _ = graceful_rx.await;
        }),
    ));

    tokio::select! {
        _ = &mut serve_fut => {}
        Ok(()) = cancel_rx => {
            if let Some(tx) = graceful_tx.take() {
                let _ = tx.send(());
            }
            let _ = tokio::time::timeout(CANCEL_TEARDOWN_GRACE, &mut serve_fut).await;
        }
        _ = done_rx => {
            if let Some(tx) = graceful_tx.take() {
                let _ = tx.send(());
            }
            let _ = tokio::time::timeout(CALLBACK_DRAIN_GRACE, &mut serve_fut).await;
        }
        _ = tokio::time::sleep(ttl) => {
            if let Some(driver) = driver.upgrade() {
                let taken = driver.clear_pending_if_matching(session_id).await;
                drop(taken);
            }
            if let Some(tx) = graceful_tx.take() {
                let _ = tx.send(());
            }
            let _ = tokio::time::timeout(CALLBACK_DRAIN_GRACE, &mut serve_fut).await;
        }
    }
}

fn static_html_response(status: StatusCode, body: &'static str) -> Response {
    let mut resp = (status, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    resp
}

async fn handle_oauth_callback(
    State(route_state): State<CallbackRouteState>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let Some(driver) = route_state.driver.upgrade() else {
        return static_html_response(StatusCode::BAD_REQUEST, HTML_INVALID_STATE);
    };

    let query_str = raw_query.unwrap_or_default();
    let mut code: Option<String> = None;
    let mut state_param: Option<String> = None;
    let mut error_param: Option<String> = None;

    for (k, v) in form_urlencoded::parse(query_str.as_bytes()) {
        match k.as_ref() {
            "code" if code.is_none() => code = Some(v.into_owned()),
            "state" if state_param.is_none() => state_param = Some(v.into_owned()),
            "error" if error_param.is_none() => error_param = Some(v.into_owned()),
            _ => {}
        }
    }

    let Some(given_state) = state_param.filter(|s| !s.is_empty()) else {
        return static_html_response(StatusCode::BAD_REQUEST, HTML_INVALID_STATE);
    };

    // Verify CSRF state under lock without destroying an unrelated/valid session on mismatch.
    let claim_result = driver
        .claim_callback(
            route_state.session_id,
            &given_state,
            error_param.is_some(),
            code.as_deref().is_some_and(|c| !c.is_empty()),
        )
        .await;

    let (code_verifier, redirect_uri, start_epoch) = match claim_result {
        None => return static_html_response(StatusCode::BAD_REQUEST, HTML_INVALID_STATE),
        Some(CallbackClaim::OAuthError(taken)) => {
            route_state.signal_done().await;
            drop(taken);
            return static_html_response(StatusCode::BAD_REQUEST, HTML_OAUTH_DENIED);
        }
        Some(CallbackClaim::Exchange {
            code_verifier,
            redirect_uri,
            start_epoch,
        }) => (code_verifier, redirect_uri, start_epoch),
    };

    let code = code.expect("checked non-empty above");
    match driver
        .exchange_authorization_code(&code, &redirect_uri, code_verifier.expose())
        .await
    {
        Ok(creds) => {
            match driver
                .commit_callback_credentials(route_state.session_id, start_epoch, creds)
                .await
            {
                CallbackCommitOutcome::Aborted => {
                    static_html_response(StatusCode::BAD_REQUEST, HTML_OAUTH_DENIED)
                }
                CallbackCommitOutcome::Saved(taken) => {
                    route_state.signal_done().await;
                    drop(taken);
                    static_html_response(StatusCode::OK, HTML_SIGNED_IN)
                }
                CallbackCommitOutcome::SaveFailed(err, taken) => {
                    warn!(error = %err, "Failed to persist OpenAI Codex credentials after OAuth callback");
                    route_state.signal_done().await;
                    drop(taken);
                    static_html_response(StatusCode::INTERNAL_SERVER_ERROR, HTML_EXCHANGE_FAILED)
                }
            }
        }
        Err(err) => {
            warn!(error = %err, "OpenAI Codex OAuth token exchange failed on callback");
            let taken = driver
                .clear_pending_if_matching(route_state.session_id)
                .await;
            route_state.signal_done().await;
            drop(taken);
            static_html_response(StatusCode::BAD_GATEWAY, HTML_EXCHANGE_FAILED)
        }
    }
}

pub(super) struct ParsedManualInput {
    pub(super) code: Option<String>,
    pub(super) state: Option<String>,
    pub(super) error: Option<String>,
    pub(super) requires_state: bool,
}

fn has_http_scheme_prefix(value: &str) -> bool {
    value
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        || value
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
}

pub(super) fn parse_manual_callback_input(input: &str) -> Result<ParsedManualInput, ProviderError> {
    if input.len() > MAX_MANUAL_CALLBACK_INPUT_BYTES {
        return Err(ProviderError::OAuth(format!(
            "callback input exceeds maximum allowed length of {MAX_MANUAL_CALLBACK_INPUT_BYTES} bytes"
        )));
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::OAuth(
            "callback input cannot be empty".to_string(),
        ));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err(ProviderError::OAuth(
            "callback input contains invalid control characters".to_string(),
        ));
    }

    // Form 1: Full redirect URL (`http://...` or `https://...`, case-insensitive scheme)
    if has_http_scheme_prefix(trimmed) {
        let parsed = Url::parse(trimmed)
            .map_err(|_| ProviderError::OAuth("pasted redirect URL is malformed".to_string()))?;
        let mut code = None;
        let mut state = None;
        let mut error = None;
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" if code.is_none() => code = Some(v.into_owned()),
                "state" if state.is_none() => state = Some(v.into_owned()),
                "error" if error.is_none() => error = Some(v.into_owned()),
                _ => {}
            }
        }
        return validate_structured_callback_fields(code, state, error);
    }

    // Form 2: Query string (`?code=...&state=...`, `code=...&state=...`) or schemeless
    // address-bar URL (`localhost:1455/auth/callback?code=...&state=...`).
    let without_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let query_part = if !trimmed.contains("://") {
        if let Some((_, query)) = without_fragment.split_once('?') {
            Some(query)
        } else if without_fragment.contains('=')
            && form_urlencoded::parse(without_fragment.as_bytes())
                .any(|(k, _)| matches!(k.as_ref(), "code" | "state" | "error"))
        {
            Some(without_fragment)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(query_part) = query_part {
        let mut code = None;
        let mut state = None;
        let mut error = None;
        for (k, v) in form_urlencoded::parse(query_part.as_bytes()) {
            match k.as_ref() {
                "code" if code.is_none() => code = Some(v.into_owned()),
                "state" if state.is_none() => state = Some(v.into_owned()),
                "error" if error.is_none() => error = Some(v.into_owned()),
                _ => {}
            }
        }
        return validate_structured_callback_fields(code, state, error);
    }

    // Form 3: `code#state` shorthand
    if !trimmed.contains("://") && !trimmed.contains('?') && trimmed.contains('#') {
        let Some((code_part, state_part)) = trimmed.split_once('#') else {
            return Err(ProviderError::OAuth(
                "invalid code#state callback format".to_string(),
            ));
        };
        if code_part.is_empty()
            || state_part.is_empty()
            || !is_header_safe_ascii(code_part)
            || !is_header_safe_ascii(state_part)
        {
            return Err(ProviderError::OAuth(
                "code#state callback input must contain valid code and state values".to_string(),
            ));
        }
        return Ok(ParsedManualInput {
            code: Some(code_part.to_string()),
            state: Some(state_part.to_string()),
            error: None,
            requires_state: true,
        });
    }

    // Form 4: Raw authorization code
    if !trimmed.contains("://")
        && !trimmed.contains(['?', '&', '/', '#', '='])
        && is_header_safe_ascii(trimmed)
    {
        return Ok(ParsedManualInput {
            code: Some(trimmed.to_string()),
            state: None,
            error: None,
            requires_state: false,
        });
    }

    Err(ProviderError::OAuth(
        "unrecognized OAuth callback format — paste the full redirect URL or authorization code"
            .to_string(),
    ))
}

fn validate_structured_callback_fields(
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
) -> Result<ParsedManualInput, ProviderError> {
    let error = error.filter(|s| !s.is_empty());
    let state = state.filter(|s| !s.is_empty());
    if error.is_some() {
        return Ok(ParsedManualInput {
            code: None,
            state,
            error,
            requires_state: false,
        });
    }
    let code = code.filter(|s| !s.is_empty()).ok_or_else(|| {
        ProviderError::OAuth("pasted callback is missing required 'code' parameter".to_string())
    })?;
    if !is_header_safe_ascii(&code) {
        return Err(ProviderError::OAuth(
            "pasted authorization code contains invalid characters".to_string(),
        ));
    }
    let state = state.ok_or_else(|| {
        ProviderError::OAuth("pasted callback is missing required 'state' parameter".to_string())
    })?;
    Ok(ParsedManualInput {
        code: Some(code),
        state: Some(state),
        error: None,
        requires_state: true,
    })
}
