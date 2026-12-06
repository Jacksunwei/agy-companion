mod callback;
mod jwt;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use companion_core::{
    AuthStore, CodexCredentials, CodexRefreshLock, CodexSignInBinding, SecretString, WakeDetector,
    validate_upstream_url,
};
use http::StatusCode;
use http::header::CONTENT_TYPE;
use ring::digest;
use tokio::sync::{Mutex, oneshot};
use tracing::{debug, warn};
use url::{Origin, Url, form_urlencoded};

pub use self::callback::{CODEX_CALLBACK_PATH, CODEX_CALLBACK_PORT};
use self::callback::{
    CallbackClaim, CallbackCommitOutcome, CallbackDriver, PendingLogin, bind_loopback_callback,
    finish_pending_teardown, parse_manual_callback_input, spawn_callback_session,
};
use self::jwt::{OAuthTokenResponse, build_credentials_from_token_response};
use crate::gemini::url::is_loopback_url;
use crate::http_client::{
    CODEX_H2_KEEPALIVE_INTERVAL, CODEX_H2_KEEPALIVE_TIMEOUT, OUTBOUND_MAX_CONNECT_TIMEOUT,
    OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE, PRECOMMIT_CONNECT_RETRY_DELAY,
    RotatingHttpClient, duration_to_ms_u64, send_with_connect_retry,
};
use crate::{BoxFuture, ProviderError};

pub const DEFAULT_CODEX_OAUTH_ISSUER: &str = "https://auth.openai.com";
pub const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const CODEX_OAUTH_SCOPES: &str = "openid profile email offline_access";
pub const CODEX_OAUTH_ORIGINATOR: &str = "codex_cli_rs";
pub const DEFAULT_CODEX_LOGIN_TTL: Duration = Duration::from_secs(5 * 60);
pub const DEFAULT_CODEX_REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);
pub const DEFAULT_CODEX_OAUTH_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_OAUTH_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_OAUTH_ERROR_BODY_BYTES: usize = 16 * 1024;

const CODEX_SESSION_EXPIRED_MSG: &str = "OpenAI Codex session expired — sign in again";
const CODEX_NOT_SIGNED_IN_MSG: &str =
    "OpenAI Codex is not signed in — sign in with ChatGPT in Antigravity Companion settings";
const CODEX_NO_ACTIVE_LOGIN_MSG: &str =
    "No active OpenAI Codex sign-in session — start sign-in again";

/// Authentication seam for acquiring valid OpenAI Codex credentials.
pub trait CodexAuth: Send + Sync {
    fn valid_credentials(
        &self,
        force_refresh: bool,
    ) -> BoxFuture<'_, Result<CodexCredentials, ProviderError>>;
}

/// Dependency-injection configuration for [`CodexAuthManager`].
#[derive(Debug, Clone)]
pub struct CodexAuthOptions {
    pub oauth_issuer: String,
    pub callback_bind_port: u16,
    pub login_ttl: Duration,
    pub refresh_margin: Duration,
    pub request_timeout: Duration,
    pub wake_detector: Option<Arc<WakeDetector>>,
}

impl Default for CodexAuthOptions {
    fn default() -> Self {
        Self {
            oauth_issuer: DEFAULT_CODEX_OAUTH_ISSUER.to_string(),
            callback_bind_port: CODEX_CALLBACK_PORT,
            login_ttl: DEFAULT_CODEX_LOGIN_TTL,
            refresh_margin: DEFAULT_CODEX_REFRESH_MARGIN,
            request_timeout: DEFAULT_CODEX_OAUTH_TIMEOUT,
            wake_detector: None,
        }
    }
}

/// Result returned by [`CodexAuthManager::start_login`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLoginStart {
    pub authorize_url: String,
    pub callback_listening: bool,
    pub manual_fallback: bool,
    pub callback_port: Option<u16>,
}

struct CodexAuthInner {
    auth_store: Arc<dyn AuthStore>,
    options: CodexAuthOptions,
    authorize_endpoint: String,
    token_url: Url,
    client: RotatingHttpClient,
    refresh_mutex: Arc<Mutex<()>>,
    login_op_mutex: Arc<Mutex<()>>,
    pending: Mutex<Option<PendingLogin>>,
    next_session_id: AtomicU64,
    disconnect_epoch: AtomicU64,
}

impl Drop for CodexAuthInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.pending.try_lock()
            && let Some(mut pending) = guard.take()
        {
            pending.abort_immediately();
        }
    }
}

impl CodexAuthInner {
    async fn exchange_authorization_code(
        &self,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<CodexCredentials, ProviderError> {
        let form_body = form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("client_id", CODEX_OAUTH_CLIENT_ID)
            .append_pair("code", code)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("code_verifier", code_verifier)
            .finish();

        let resp = self
            .client
            .client()
            .post(self.token_url.clone())
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form_body)
            .send()
            .await
            .map_err(|err| {
                ProviderError::OAuth(format!(
                    "OAuth token exchange request failed: {}",
                    err.without_url()
                ))
            })?;

        let status = resp.status();
        if !status.is_success() {
            let _ = read_bounded_body(resp, MAX_OAUTH_ERROR_BODY_BYTES).await;
            return Err(ProviderError::OAuth(format!(
                "OAuth token exchange failed with HTTP {}",
                status.as_u16()
            )));
        }

        let bytes = read_bounded_body(resp, MAX_OAUTH_RESPONSE_BYTES).await?;
        let token_resp: OAuthTokenResponse = serde_json::from_slice(&bytes).map_err(|_| {
            ProviderError::OAuth("OAuth token endpoint returned malformed JSON".to_string())
        })?;

        build_credentials_from_token_response(token_resp, None, current_utc_epoch_ms())
    }
}

impl CallbackDriver for CodexAuthInner {
    fn clear_pending_if_matching(&self, session_id: u64) -> BoxFuture<'_, Option<PendingLogin>> {
        Box::pin(async move {
            let mut guard = self.pending.lock().await;
            if guard.as_ref().is_some_and(|p| p.session_id == session_id) {
                guard.take()
            } else {
                None
            }
        })
    }

    fn claim_callback<'a>(
        &'a self,
        session_id: u64,
        given_state: &'a str,
        has_error: bool,
        has_code: bool,
    ) -> BoxFuture<'a, Option<CallbackClaim>> {
        Box::pin(async move {
            let mut guard = self.pending.lock().await;
            match guard.as_mut() {
                Some(pending)
                    if pending.session_id == session_id
                        && !pending.exchanging
                        && Instant::now() < pending.expires_at
                        && constant_time_eq(
                            given_state.as_bytes(),
                            pending.state.expose().as_bytes(),
                        ) =>
                {
                    if has_error {
                        Some(CallbackClaim::OAuthError(guard.take()))
                    } else if has_code {
                        pending.exchanging = true;
                        let start_epoch = self.disconnect_epoch.load(Ordering::SeqCst);
                        Some(CallbackClaim::Exchange {
                            code_verifier: pending.code_verifier.clone(),
                            redirect_uri: pending.redirect_uri.clone(),
                            start_epoch,
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            }
        })
    }

    fn exchange_authorization_code<'a>(
        &'a self,
        code: &'a str,
        redirect_uri: &'a str,
        code_verifier: &'a str,
    ) -> BoxFuture<'a, Result<CodexCredentials, ProviderError>> {
        Box::pin(Self::exchange_authorization_code(
            self,
            code,
            redirect_uri,
            code_verifier,
        ))
    }

    fn commit_callback_credentials(
        &self,
        session_id: u64,
        start_epoch: u64,
        creds: CodexCredentials,
    ) -> BoxFuture<'_, CallbackCommitOutcome> {
        Box::pin(async move {
            let _op_guard = self.login_op_mutex.lock().await;
            let mut guard = self.pending.lock().await;
            let still_active = self.disconnect_epoch.load(Ordering::SeqCst) == start_epoch
                && guard.as_ref().is_some_and(|p| p.session_id == session_id);
            if !still_active {
                CallbackCommitOutcome::Aborted
            } else {
                let save_res = self.auth_store.save_codex(&creds);
                let taken = guard.take();
                match save_res {
                    Ok(()) => CallbackCommitOutcome::Saved(taken),
                    Err(err) => CallbackCommitOutcome::SaveFailed(err, taken),
                }
            }
        })
    }
}

/// Manages OpenAI Codex OAuth 2.0 + PKCE S256 login flows, bounded loopback callbacks,
/// manual paste fallback, and cross-process locked token refreshes.
#[derive(Clone)]
pub struct CodexAuthManager {
    inner: Arc<CodexAuthInner>,
}

impl CodexAuthManager {
    pub fn new(auth_store: Arc<dyn AuthStore>) -> Result<Self, ProviderError> {
        Self::with_options(auth_store, CodexAuthOptions::default())
    }

    pub fn with_options(
        auth_store: Arc<dyn AuthStore>,
        options: CodexAuthOptions,
    ) -> Result<Self, ProviderError> {
        if options.login_ttl.is_zero() {
            return Err(ProviderError::InvalidConfig(
                "codex OAuth login_ttl must be greater than 0".to_string(),
            ));
        }
        if options.request_timeout.is_zero() {
            return Err(ProviderError::InvalidConfig(
                "codex OAuth request_timeout must be greater than 0".to_string(),
            ));
        }

        let (issuer_url, authorize_endpoint, token_url) =
            normalize_and_build_issuer_endpoints(&options.oauth_issuer)?;

        let request_timeout = options.request_timeout;
        let connect_timeout = request_timeout.min(OUTBOUND_MAX_CONNECT_TIMEOUT);
        let is_loopback = is_loopback_url(&issuer_url);
        let wake_detector = options
            .wake_detector
            .clone()
            .unwrap_or_else(|| Arc::new(WakeDetector::new()));

        let client = RotatingHttpClient::new(wake_detector, move || {
            let mut builder = reqwest::Client::builder()
                .timeout(request_timeout)
                .read_timeout(request_timeout)
                .connect_timeout(connect_timeout)
                .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT)
                .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
                .http2_keep_alive_interval(CODEX_H2_KEEPALIVE_INTERVAL)
                .http2_keep_alive_timeout(CODEX_H2_KEEPALIVE_TIMEOUT)
                .http2_keep_alive_while_idle(true)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("agy-companion/", env!("CARGO_PKG_VERSION")));

            // Bypass ambient HTTP_PROXY/HTTPS_PROXY strictly for loopback test issuers so
            // hostile proxy envs never hijack local tests while remote HTTPS honors proxies.
            if is_loopback {
                builder = builder.no_proxy();
            }

            builder.build()
        })
        .map_err(|err| {
            ProviderError::InvalidConfig(format!(
                "failed to initialize OAuth HTTP client: {}",
                err.without_url()
            ))
        })?;

        Ok(Self {
            inner: Arc::new(CodexAuthInner {
                auth_store,
                options,
                authorize_endpoint,
                token_url,
                client,
                refresh_mutex: Arc::new(Mutex::new(())),
                login_op_mutex: Arc::new(Mutex::new(())),
                pending: Mutex::new(None),
                next_session_id: AtomicU64::new(1),
                disconnect_epoch: AtomicU64::new(0),
            }),
        })
    }

    /// Starts (or atomically replaces) a single bounded OAuth 2.0 + PKCE S256 login session.
    ///
    /// Binds strictly to `127.0.0.1:<callback_bind_port>` (S1). If that port is already in use,
    /// returns `Ok(CodexLoginStart { callback_listening: false, manual_fallback: true, .. })`
    /// while keeping the PKCE `state` and `code_verifier` alive for [`Self::complete_login_manual`].
    pub async fn start_login(&self) -> Result<CodexLoginStart, ProviderError> {
        let _op_guard = self.inner.login_op_mutex.lock().await;
        self.teardown_pending_login().await;

        let (code_verifier, code_challenge) = generate_pkce_pair()?;
        let state = generate_random_base64url_32()?;
        let session_id = self.inner.next_session_id.fetch_add(1, Ordering::Relaxed);
        let ttl = self.inner.options.login_ttl;
        let bind_port = self.inner.options.callback_bind_port;

        let bound = bind_loopback_callback(bind_port).await?;

        let authorize_url = build_authorize_url(
            &self.inner.authorize_endpoint,
            &bound.redirect_uri,
            &code_challenge,
            state.expose(),
        );

        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        let driver: Arc<dyn CallbackDriver> = self.inner.clone();
        let weak_driver = Arc::downgrade(&driver);
        drop(driver);

        let task_handle =
            spawn_callback_session(bound.listener, weak_driver, session_id, ttl, cancel_rx);

        let expires_at = Instant::now() + ttl;
        let mut guard = self.inner.pending.lock().await;
        *guard = Some(PendingLogin {
            session_id,
            code_verifier,
            state,
            redirect_uri: bound.redirect_uri,
            expires_at,
            exchanging: false,
            cancel_tx: Some(cancel_tx),
            task_handle: Some(task_handle),
        });
        drop(guard);

        Ok(CodexLoginStart {
            authorize_url,
            callback_listening: bound.callback_listening,
            manual_fallback: bound.manual_fallback,
            callback_port: bound.callback_port,
        })
    }

    /// Aborts any active pending login session and deterministically releases its loopback port.
    pub async fn cancel_login(&self) {
        let _op_guard = self.inner.login_op_mutex.lock().await;
        self.teardown_pending_login().await;
    }

    /// Returns `true` if a non-expired OAuth login session is currently awaiting completion.
    pub async fn is_login_pending(&self) -> bool {
        let expired = {
            let mut guard = self.inner.pending.lock().await;
            match guard.as_ref() {
                Some(pending) if Instant::now() < pending.expires_at => return true,
                Some(_) => guard.take(),
                None => return false,
            }
        };
        if let Some(pending) = expired {
            finish_pending_teardown(pending).await;
        }
        false
    }

    /// Completes an active pending login from a manually pasted callback URL, query string,
    /// `code#state` shorthand, or raw authorization code.
    ///
    /// Invalid or wrong-state input fails closed without destroying the active pending session
    /// or calling `/oauth/token`.
    pub async fn complete_login_manual(
        &self,
        input: &str,
    ) -> Result<CodexCredentials, ProviderError> {
        let parsed = parse_manual_callback_input(input)?;

        // Phase 1: Validate against active non-expired session and mark exchanging atomically.
        let (session_id, code, code_verifier, redirect_uri, start_epoch) = {
            let mut guard = self.inner.pending.lock().await;
            match guard.as_mut() {
                Some(pending) if Instant::now() < pending.expires_at => {
                    if pending.exchanging {
                        return Err(ProviderError::OAuth(
                            "OpenAI Codex sign-in token exchange is already in progress"
                                .to_string(),
                        ));
                    }
                    let expected_state_matches = match parsed.state.as_deref() {
                        Some(given_state) => constant_time_eq(
                            given_state.as_bytes(),
                            pending.state.expose().as_bytes(),
                        ),
                        None => !parsed.requires_state,
                    };

                    if let Some(ref oauth_err) = parsed.error {
                        // If caller pasted a state alongside error, ensure state matches first so
                        // unrelated pastes never interfere with an active login.
                        if parsed.state.is_some() && !expected_state_matches {
                            return Err(ProviderError::OAuth(
                                "OAuth state mismatch — paste the redirect URL from the current sign-in attempt"
                                    .to_string(),
                            ));
                        }
                        debug!(
                            oauth_error_present = !oauth_err.is_empty(),
                            "Manual Codex OAuth callback contained error"
                        );
                        return Err(ProviderError::OAuth(
                            "OpenAI sign-in was canceled or denied".to_string(),
                        ));
                    }

                    if !expected_state_matches {
                        return Err(ProviderError::OAuth(
                            "OAuth state mismatch — paste the redirect URL from the current sign-in attempt"
                                .to_string(),
                        ));
                    }

                    let code = parsed.code.ok_or_else(|| {
                        ProviderError::OAuth(
                            "missing authorization code in pasted callback input".to_string(),
                        )
                    })?;

                    pending.exchanging = true;
                    let start_epoch = self.inner.disconnect_epoch.load(Ordering::SeqCst);
                    (
                        pending.session_id,
                        code,
                        pending.code_verifier.clone(),
                        pending.redirect_uri.clone(),
                        start_epoch,
                    )
                }
                Some(_) => {
                    let expired = guard.take();
                    drop(guard);
                    if let Some(p) = expired {
                        finish_pending_teardown(p).await;
                    }
                    return Err(ProviderError::OAuth(CODEX_NO_ACTIVE_LOGIN_MSG.to_string()));
                }
                None => {
                    return Err(ProviderError::OAuth(CODEX_NO_ACTIVE_LOGIN_MSG.to_string()));
                }
            }
        };

        // Phase 2: Exchange code without holding login_op_mutex or pending across network I/O.
        match self
            .inner
            .exchange_authorization_code(&code, &redirect_uri, code_verifier.expose())
            .await
        {
            Ok(creds) => {
                let _op_guard = self.inner.login_op_mutex.lock().await;
                let mut guard = self.inner.pending.lock().await;
                let still_active = self.inner.disconnect_epoch.load(Ordering::SeqCst)
                    == start_epoch
                    && guard.as_ref().is_some_and(|p| p.session_id == session_id);
                if !still_active {
                    drop(guard);
                    drop(_op_guard);
                    return Err(ProviderError::OAuth(
                        "OpenAI Codex sign-in session was canceled or superseded before completion"
                            .to_string(),
                    ));
                }

                let save_result = self
                    .inner
                    .auth_store
                    .save_codex(&creds)
                    .map_err(|err| ProviderError::AuthStore(err.to_string()));
                let taken = guard.take();
                drop(guard);
                if let Some(pending) = taken {
                    finish_pending_teardown(pending).await;
                }
                drop(_op_guard);
                save_result?;
                Ok(creds)
            }
            Err(err) => {
                let _op_guard = self.inner.login_op_mutex.lock().await;
                let taken = {
                    let mut guard = self.inner.pending.lock().await;
                    if guard.as_ref().is_some_and(|p| p.session_id == session_id) {
                        guard.take()
                    } else {
                        None
                    }
                };
                if let Some(pending) = taken {
                    finish_pending_teardown(pending).await;
                }
                drop(_op_guard);
                Err(err)
            }
        }
    }

    /// Cancels any pending login listener and clears persisted `auth/codex.json` credentials.
    pub async fn disconnect(&self) -> Result<(), ProviderError> {
        let _op_guard = self.inner.login_op_mutex.lock().await;
        self.inner.disconnect_epoch.fetch_add(1, Ordering::SeqCst);
        self.teardown_pending_login().await;
        self.inner
            .auth_store
            .clear_codex()
            .map_err(|err| ProviderError::AuthStore(err.to_string()))
    }

    /// Returns valid OpenAI Codex credentials, proactively refreshing within the configured
    /// margin or when `force_refresh` is `true` (e.g. after an upstream `401`).
    /// Adds a quota binding to existing unbound sign-ins on first use.
    pub async fn valid_credentials(
        &self,
        force_refresh: bool,
    ) -> Result<CodexCredentials, ProviderError> {
        let initial = self
            .inner
            .auth_store
            .load_codex()
            .map_err(|err| ProviderError::AuthStore(err.to_string()))?
            .ok_or_else(|| ProviderError::NotAuthenticated(CODEX_NOT_SIGNED_IN_MSG.to_string()))?;

        let margin_ms =
            u64::try_from(self.inner.options.refresh_margin.as_millis()).unwrap_or(u64::MAX);
        let now_ms = current_utc_epoch_ms();
        if !force_refresh && now_ms.saturating_add(margin_ms) < initial.expires_at_ms {
            return if initial.quota_binding.is_some() {
                Ok(initial)
            } else {
                self.backfill_legacy_quota_binding(initial).await
            };
        }

        let stale_access_token = initial.access_token;

        // Serialize in-process first so a concurrent stampede never exhausts the blocking pool.
        let in_proc_guard = self.inner.refresh_mutex.clone().lock_owned().await;

        // Acquire cross-process `.codex-refresh.lock` off the Tokio worker thread when backed by disk.
        let cross_proc_lock = if let Some(auth_dir) =
            self.inner.auth_store.auth_dir().map(Path::to_path_buf)
        {
            let lock = tokio::task::spawn_blocking(move || CodexRefreshLock::acquire(&auth_dir))
                .await
                .map_err(|err| {
                    ProviderError::AuthStore(format!("refresh lock task failed: {err}"))
                })?
                .map_err(|err| ProviderError::AuthStore(err.to_string()))?;
            Some(lock)
        } else {
            None
        };

        // Double-checked reload under lock: if another task/process already refreshed, reuse it.
        let current = self
            .inner
            .auth_store
            .load_codex()
            .map_err(|err| ProviderError::AuthStore(err.to_string()))?
            .ok_or_else(|| ProviderError::NotAuthenticated(CODEX_NOT_SIGNED_IN_MSG.to_string()))?;

        let now_ms = current_utc_epoch_ms();
        let fresh_enough = now_ms.saturating_add(margin_ms) < current.expires_at_ms;
        if fresh_enough && (!force_refresh || current.access_token != stale_access_token) {
            return Ok(current);
        }

        let start_epoch = self.inner.disconnect_epoch.load(Ordering::SeqCst);
        let refreshed = self.refresh_access_token(&current).await?;

        // OAuth never holds the login or store mutation lock. Keep both refresh guards
        // through the commit even if the request awaiting the blocking task is canceled.
        let op_guard = self.inner.login_op_mutex.clone().lock_owned().await;
        if self.inner.disconnect_epoch.load(Ordering::SeqCst) != start_epoch {
            return Err(Self::not_signed_in());
        }
        let store = self.inner.auth_store.clone();
        tokio::task::spawn_blocking(move || {
            let _guards = (in_proc_guard, cross_proc_lock, op_guard);
            let saved = store
                .compare_and_save_codex(&current, &refreshed)
                .map_err(|err| ProviderError::AuthStore(err.to_string()))?;
            saved.then_some(refreshed).ok_or_else(Self::not_signed_in)
        })
        .await
        .map_err(Self::credential_write_task_error)?
    }

    async fn backfill_legacy_quota_binding(
        &self,
        initial: CodexCredentials,
    ) -> Result<CodexCredentials, ProviderError> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let store = &inner.auth_store;
            let load_current = || {
                let mut latest = store
                    .load_codex()
                    .map_err(|err| ProviderError::AuthStore(err.to_string()))?
                    .ok_or_else(Self::not_signed_in)?;
                let binding = latest.quota_binding.take();
                if latest != initial || latest.expires_at_ms <= current_utc_epoch_ms() {
                    return Err(Self::not_signed_in());
                }
                latest.quota_binding = binding;
                Ok(latest)
            };

            // Do not change the expected credential while OAuth may be rotating its refresh token.
            // Backfill is optional, so never wait for a refresh or login operation to finish.
            let Ok(_in_proc_guard) = inner.refresh_mutex.try_lock() else {
                return load_current();
            };
            let _cross_proc_lock = if let Some(auth_dir) = store.auth_dir() {
                match CodexRefreshLock::try_acquire(auth_dir) {
                    Ok(Some(lock)) => Some(lock),
                    _ => return load_current(),
                }
            } else {
                None
            };
            let Ok(_op_guard) = inner.login_op_mutex.try_lock() else {
                return load_current();
            };
            let current = load_current()?;
            if current.quota_binding.is_some() {
                return Ok(current);
            }
            let replacement = CodexCredentials {
                quota_binding: Some(CodexSignInBinding::new_random()),
                ..current.clone()
            };
            match store.compare_and_save_codex(&current, &replacement) {
                Ok(true) => Ok(replacement),
                Ok(false) => Err(Self::not_signed_in()),
                Err(_) => load_current(),
            }
        })
        .await
        .map_err(Self::credential_write_task_error)?
    }

    fn not_signed_in() -> ProviderError {
        ProviderError::NotAuthenticated(CODEX_NOT_SIGNED_IN_MSG.to_string())
    }

    fn credential_write_task_error(err: tokio::task::JoinError) -> ProviderError {
        ProviderError::AuthStore(format!("Codex credential write task failed: {err}"))
    }

    async fn teardown_pending_login(&self) {
        let taken = {
            let mut guard = self.inner.pending.lock().await;
            guard.take()
        };
        if let Some(pending) = taken {
            finish_pending_teardown(pending).await;
        }
    }

    async fn refresh_access_token(
        &self,
        current: &CodexCredentials,
    ) -> Result<CodexCredentials, ProviderError> {
        let form_body = Bytes::from(
            form_urlencoded::Serializer::new(String::new())
                .append_pair("grant_type", "refresh_token")
                .append_pair("client_id", CODEX_OAUTH_CLIENT_ID)
                .append_pair("refresh_token", current.refresh_token.expose())
                .finish(),
        );

        let started_at = Instant::now();
        let wake_epoch = self.inner.client.wake_detector().check_and_advance();
        let resp = send_with_connect_retry(
            || {
                self.inner
                    .client
                    .client()
                    .post(self.inner.token_url.clone())
                    .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(form_body.clone())
            },
            "openai-codex",
            "oauth-refresh",
            wake_epoch,
            PRECOMMIT_CONNECT_RETRY_DELAY,
            self.inner.options.request_timeout,
        )
        .await
        .map_err(|err| {
            ProviderError::Upstream(format!(
                "OpenAI OAuth token refresh request failed: {}",
                err.error
            ))
        })?;

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED {
            let _ = read_bounded_body(resp, MAX_OAUTH_ERROR_BODY_BYTES).await;
            return Err(ProviderError::AuthExpired(
                CODEX_SESSION_EXPIRED_MSG.to_string(),
            ));
        }
        if status == StatusCode::BAD_REQUEST {
            let body = read_bounded_body(resp, MAX_OAUTH_ERROR_BODY_BYTES)
                .await
                .unwrap_or_default();
            if is_refresh_auth_expired_body(&body) {
                return Err(ProviderError::AuthExpired(
                    CODEX_SESSION_EXPIRED_MSG.to_string(),
                ));
            }
            warn!(
                provider = "openai-codex",
                model = "oauth-refresh",
                error_kind = "status",
                elapsed_ms = duration_to_ms_u64(started_at.elapsed()),
                retried = false,
                wake_epoch = self.inner.client.wake_epoch(),
                upstream_status = status.as_u16(),
                "OpenAI OAuth token refresh returned transient non-2xx status"
            );
            return Err(ProviderError::Upstream(format!(
                "OpenAI OAuth token refresh failed with HTTP {}",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            let _ = read_bounded_body(resp, MAX_OAUTH_ERROR_BODY_BYTES).await;
            warn!(
                provider = "openai-codex",
                model = "oauth-refresh",
                error_kind = "status",
                elapsed_ms = duration_to_ms_u64(started_at.elapsed()),
                retried = false,
                wake_epoch = self.inner.client.wake_epoch(),
                upstream_status = status.as_u16(),
                "OpenAI OAuth token refresh returned transient non-2xx status"
            );
            return Err(ProviderError::Upstream(format!(
                "OpenAI OAuth token refresh failed with HTTP {}",
                status.as_u16()
            )));
        }

        let bytes = read_bounded_body(resp, MAX_OAUTH_RESPONSE_BYTES)
            .await
            .map_err(|err| {
                let msg = match err {
                    ProviderError::OAuth(m) => m,
                    other => other.to_string(),
                };
                warn!(
                    provider = "openai-codex",
                    model = "oauth-refresh",
                    error_kind = "transport",
                    elapsed_ms = duration_to_ms_u64(started_at.elapsed()),
                    retried = false,
                    wake_epoch = self.inner.client.wake_epoch(),
                    error = %msg,
                    "OpenAI OAuth token refresh response body read failed"
                );
                ProviderError::Upstream(msg)
            })?;
        let token_resp: OAuthTokenResponse = serde_json::from_slice(&bytes).map_err(|_| {
            ProviderError::Upstream(
                "OpenAI OAuth token refresh returned malformed JSON".to_string(),
            )
        })?;

        build_credentials_from_token_response(token_resp, Some(current), current_utc_epoch_ms())
    }
}

impl CodexAuth for CodexAuthManager {
    fn valid_credentials(
        &self,
        force_refresh: bool,
    ) -> BoxFuture<'_, Result<CodexCredentials, ProviderError>> {
        Box::pin(CodexAuthManager::valid_credentials(self, force_refresh))
    }
}

fn normalize_and_build_issuer_endpoints(raw: &str) -> Result<(Url, String, Url), ProviderError> {
    validate_upstream_url(raw).map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;

    let parsed = Url::parse(raw).map_err(|err| {
        ProviderError::InvalidConfig(format!("malformed OAuth issuer URL: {err}"))
    })?;
    if !matches!(parsed.origin(), Origin::Tuple(..)) {
        return Err(ProviderError::InvalidConfig(
            "OAuth issuer URL must have a tuple origin".to_string(),
        ));
    }

    let origin = parsed.origin().ascii_serialization();
    let base_path = parsed.path().trim_end_matches('/');
    let normalized_str = format!("{origin}{base_path}");
    let normalized = Url::parse(&normalized_str).map_err(|_| {
        ProviderError::InvalidConfig("normalized OAuth issuer URL failed re-parse".to_string())
    })?;

    let expected_path = if base_path.is_empty() { "/" } else { base_path };
    if normalized.scheme() != parsed.scheme()
        || normalized.host_str() != parsed.host_str()
        || normalized.port_or_known_default() != parsed.port_or_known_default()
        || !normalized.username().is_empty()
        || normalized.password().is_some()
        || normalized.query().is_some()
        || normalized.fragment().is_some()
        || normalized.path() != expected_path
    {
        return Err(ProviderError::InvalidConfig(
            "OAuth issuer URL normalization invariant failed".to_string(),
        ));
    }

    let authorize_expected_path = format!("{base_path}/oauth/authorize");
    let authorize_candidate = format!("{normalized_str}/oauth/authorize");
    let authorize_url =
        verify_issuer_endpoint(&normalized, &authorize_candidate, &authorize_expected_path)?;

    let token_expected_path = format!("{base_path}/oauth/token");
    let token_candidate = format!("{normalized_str}/oauth/token");
    let token_url = verify_issuer_endpoint(&normalized, &token_candidate, &token_expected_path)?;

    Ok((normalized, authorize_url.into(), token_url))
}

fn verify_issuer_endpoint(
    issuer: &Url,
    candidate: &str,
    expected_path: &str,
) -> Result<Url, ProviderError> {
    let parsed = Url::parse(candidate).map_err(|_| {
        ProviderError::InvalidConfig("OAuth endpoint URL failed canonical parse".to_string())
    })?;
    if parsed.scheme() != issuer.scheme()
        || parsed.host_str() != issuer.host_str()
        || parsed.port_or_known_default() != issuer.port_or_known_default()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != expected_path
    {
        return Err(ProviderError::InvalidConfig(
            "OAuth endpoint URL failed post-parse equivalence check".to_string(),
        ));
    }
    Ok(parsed)
}

fn generate_random_base64url_32() -> Result<SecretString, ProviderError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| {
        ProviderError::OAuth(format!("CSPRNG failed generating OAuth entropy: {err}"))
    })?;
    Ok(SecretString::new(URL_SAFE_NO_PAD.encode(bytes)))
}

fn compute_pkce_s256_challenge(verifier: &str) -> String {
    let digest = digest::digest(&digest::SHA256, verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.as_ref())
}

fn generate_pkce_pair() -> Result<(SecretString, String), ProviderError> {
    let verifier = generate_random_base64url_32()?;
    let challenge = compute_pkce_s256_challenge(verifier.expose());
    Ok((verifier, challenge))
}

fn build_authorize_url(
    authorize_endpoint: &str,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", CODEX_OAUTH_CLIENT_ID)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", CODEX_OAUTH_SCOPES)
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("id_token_add_organizations", "true")
        .append_pair("codex_cli_simplified_flow", "true")
        .append_pair("originator", CODEX_OAUTH_ORIGINATOR)
        .finish();
    format!("{authorize_endpoint}?{query}")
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

fn is_refresh_auth_expired_body(body: &[u8]) -> bool {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let code = val.get("error").and_then(|err| {
        err.as_str().or_else(|| {
            err.as_object()
                .and_then(|obj| obj.get("code"))
                .and_then(serde_json::Value::as_str)
        })
    });
    matches!(
        code,
        Some(
            "invalid_grant"
                | "refresh_token_reused"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
        )
    )
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, ProviderError> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return Err(ProviderError::OAuth(format!(
            "OAuth response body exceeded {max_bytes}-byte cap"
        )));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        ProviderError::OAuth(format!(
            "failed reading OAuth response body: {}",
            err.without_url()
        ))
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ProviderError::OAuth(format!(
                "OAuth response body exceeded {max_bytes}-byte cap"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn current_utc_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
