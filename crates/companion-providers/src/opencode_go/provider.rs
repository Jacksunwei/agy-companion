use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use companion_core::{
    AuthStore, FileStamp, OpenCodeGoApi, OpenCodeGoCatalog, OpenCodeGoConfig,
    OpenCodeGoCredentials, ProviderId, SecretString, WakeDetector, find_opencode_go_model,
    install_opencode_go_catalog, opencode_go_catalog, opencode_go_display_name,
    opencode_go_model_limits, opencode_go_picker_model_id, parse_routing_slug,
};
use http::header::{self, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use url::Url;

use super::dialect::{
    OPENCODE_GO_CHAT_COMPLETIONS_PATH, OPENCODE_GO_MESSAGES_PATH, OPENCODE_GO_RESPONSES_PATH,
    OpenCodeGoDialect, OpenCodeGoMessagesDialect, OpenCodeGoResponsesDialect,
};
use super::translate::sanitize_opencode_go_error_json;
use crate::anthropic_messages::AnthropicMessagesAdapter;
use crate::chat_completions::ChatCompletionAdapter;
use crate::http_client::{
    PRECOMMIT_CONNECT_RETRY_DELAY, format_sanitized_reqwest_error, send_with_connect_retry,
};
use crate::responses::ResponsesAdapter;
use crate::{
    BoxFuture, ForwardRequest, ForwardResponse, GeminiModelInfo, GeminiModelList, ProviderAdapter,
    ProviderError,
};

const GEMINI_MODELS_PREFIX: &str = "/v1beta/models/";
const MAX_USAGE_BODY_BYTES: usize = 64 * 1024;
const USAGE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CATALOG_BODY_BYTES: usize = 4 * 1024 * 1024;
const CATALOG_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a fetched model catalog is trusted before it is fetched again.
pub(super) const CATALOG_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// Retry delay after a failed catalog fetch (the previous catalog stays in effect).
const CATALOG_RETRY_DELAY: Duration = Duration::from_secs(5 * 60);
pub(super) const SESSION_HEADER: HeaderName = HeaderName::from_static("x-opencode-session");

pub const OPENCODE_GO_NOT_AUTHENTICATED_MSG: &str =
    "OpenCode Go API key is not configured — add it in Antigravity Companion settings";

/// Where the provider reads its API key from.
#[derive(Clone)]
pub(super) enum AuthSource {
    Static(Option<OpenCodeGoCredentials>),
    /// Read from the store, cached until the store's change stamp moves.
    Store {
        store: Arc<dyn AuthStore>,
        cache: Arc<Mutex<Option<CachedCredentials>>>,
    },
}

impl AuthSource {
    /// Current valid API key, or `NotAuthenticated`. Store lookups stat the auth file and
    /// re-read it only when it changed (same blocking profile as the OpenRouter dialect).
    pub(super) fn resolve_bearer_secret(&self) -> Result<SecretString, ProviderError> {
        let creds = match self {
            Self::Static(c) => c.clone(),
            Self::Store { store, cache } => load_store_credentials_cached(store.as_ref(), cache)?,
        };
        creds
            .filter(|c| c.validate().is_ok())
            .map(|c| c.api_key)
            .ok_or_else(|| {
                ProviderError::NotAuthenticated(OPENCODE_GO_NOT_AUTHENTICATED_MSG.to_string())
            })
    }

    pub(super) async fn load_credentials(
        &self,
    ) -> Result<Option<OpenCodeGoCredentials>, ProviderError> {
        match self {
            Self::Static(c) => Ok(c.clone()),
            Self::Store { store, cache } => {
                let store = Arc::clone(store);
                let cache = Arc::clone(cache);
                tokio::task::spawn_blocking(move || {
                    load_store_credentials_cached(store.as_ref(), &cache)
                })
                .await
                .map_err(|_| {
                    ProviderError::AuthStore("OpenCode Go key lookup task failed".to_string())
                })?
            }
        }
    }

    pub(super) async fn resolve_bearer_secret_async(&self) -> Result<SecretString, ProviderError> {
        self.load_credentials()
            .await?
            .filter(|c| c.validate().is_ok())
            .map(|c| c.api_key)
            .ok_or_else(|| {
                ProviderError::NotAuthenticated(OPENCODE_GO_NOT_AUTHENTICATED_MSG.to_string())
            })
    }

    pub(super) async fn resolve_bearer_header_async(&self) -> Result<HeaderValue, ProviderError> {
        let api_key = self.resolve_bearer_secret_async().await?;
        let mut hv =
            HeaderValue::from_str(&format!("Bearer {}", api_key.expose())).map_err(|_| {
                ProviderError::InvalidConfig(
                    "OpenCode Go API key contains invalid header chars".into(),
                )
            })?;
        hv.set_sensitive(true);
        Ok(hv)
    }

    pub(super) async fn resolve_api_key_header_async(&self) -> Result<HeaderValue, ProviderError> {
        let api_key = self.resolve_bearer_secret_async().await?;
        let mut hv = HeaderValue::from_str(api_key.expose()).map_err(|_| {
            ProviderError::InvalidConfig("OpenCode Go API key contains invalid header chars".into())
        })?;
        hv.set_sensitive(true);
        Ok(hv)
    }
}

/// Last key read from the auth store, tagged with the file stamp it was read under.
pub(super) struct CachedCredentials {
    stamp: FileStamp,
    creds: Option<OpenCodeGoCredentials>,
}

/// Returns the stored key, re-reading `auth/opencode-go.json` only when its stamp changed.
/// Blocking (stat + read): call from `spawn_blocking`.
fn load_store_credentials_cached(
    store: &dyn AuthStore,
    cache: &Mutex<Option<CachedCredentials>>,
) -> Result<Option<OpenCodeGoCredentials>, ProviderError> {
    let stamp = store.opencode_go_stamp();
    if let Some(current) = stamp.as_ref() {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.as_ref()
            && cached.stamp == *current
        {
            return Ok(cached.creds.clone());
        }
    }
    // The stamp is taken before the read: if the file changes in between, the next lookup
    // sees a different stamp and reloads, so a stale key is never pinned.
    let creds = store
        .load_opencode_go()
        .map_err(|err| ProviderError::AuthStore(err.to_string()))?;
    if let Some(stamp) = stamp {
        *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedCredentials {
            stamp,
            creds: creds.clone(),
        });
    }
    Ok(creds)
}

#[derive(Clone)]
pub struct OpenCodeGoProvider {
    /// Chat-completions models go through the shared adapter with the OpenCode Go dialect.
    pub(super) chat: Arc<ChatCompletionAdapter<OpenCodeGoDialect>>,
    /// Responses-API models go through the shared Responses adapter with the OpenCode Go dialect.
    pub(super) responses: Arc<ResponsesAdapter<OpenCodeGoResponsesDialect>>,
    /// Anthropic-Messages models go through the shared Messages adapter with the OpenCode Go dialect.
    pub(super) messages: Arc<AnthropicMessagesAdapter<OpenCodeGoMessagesDialect>>,
    base_url: String,
    pub(super) usage_url: Url,
    models_url: Url,
    auth: AuthSource,
    timeout: Duration,
    #[cfg(test)]
    connect_retry_delay: Duration,
}

impl fmt::Debug for OpenCodeGoProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenCodeGoProvider")
            .field("base_url", &self.base_url)
            .field("timeout_secs", &self.timeout.as_secs())
            .finish_non_exhaustive()
    }
}

/// One OpenCode Go usage window (`rolling` = 5 hours, `weekly`, `monthly`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeGoUsageWindow {
    pub status: String,
    pub percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeGoUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling: Option<OpenCodeGoUsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<OpenCodeGoUsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly: Option<OpenCodeGoUsageWindow>,
}

/// Parses `GET /v1/usage` (`{"usage":{"rolling":{"status","percent","resetsAt"},...}}`).
pub fn parse_opencode_go_usage(body: &[u8]) -> Result<OpenCodeGoUsage, ProviderError> {
    let parsed: serde_json::Value = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream("OpenCode Go usage response was invalid JSON".to_string())
    })?;
    let usage = parsed.get("usage").unwrap_or(&parsed);
    let window = |key: &str| {
        let w = usage.get(key)?.as_object()?;
        let status = w
            .get("status")
            .and_then(serde_json::Value::as_str)
            .filter(|s| s.len() <= 32 && s.bytes().all(|b| b.is_ascii_graphic()))
            .unwrap_or("ok")
            .to_string();
        let percent = w
            .get("percent")
            .and_then(serde_json::Value::as_f64)
            .map_or(0, |p| p.clamp(0.0, 100.0).round() as u8);
        let resets_at = w
            .get("resetsAt")
            .and_then(serde_json::Value::as_str)
            .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_graphic()))
            .map(str::to_string);
        Some(OpenCodeGoUsageWindow {
            status,
            percent,
            resets_at,
        })
    };
    Ok(OpenCodeGoUsage {
        rolling: window("rolling"),
        weekly: window("weekly"),
        monthly: window("monthly"),
    })
}

impl OpenCodeGoProvider {
    pub fn from_config_and_auth_store(
        config: &OpenCodeGoConfig,
        auth_store: Arc<dyn AuthStore>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            &config.base_url,
            AuthSource::Store {
                store: auth_store,
                cache: Arc::default(),
            },
            Duration::from_secs(config.timeout_secs),
            wake_detector,
        )
    }

    pub fn from_config_with_credentials(
        config: &OpenCodeGoConfig,
        creds: Option<OpenCodeGoCredentials>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::build(
            &config.base_url,
            AuthSource::Static(creds),
            timeout,
            Arc::new(WakeDetector::new()),
        )
    }

    fn build(
        raw_base_url: &str,
        auth: AuthSource,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let normalized_base = normalize_opencode_go_base_url(raw_base_url)?;
        let chat = Arc::new(ChatCompletionAdapter::new(
            &normalized_base,
            OpenCodeGoDialect::new(auth.clone()),
            timeout,
            Arc::clone(&wake_detector),
        )?);
        let responses = Arc::new(ResponsesAdapter::new(
            &normalized_base,
            OpenCodeGoResponsesDialect::new(auth.clone()),
            timeout,
            Arc::clone(&wake_detector),
        )?);
        let messages = Arc::new(AnthropicMessagesAdapter::new(
            &normalized_base,
            OpenCodeGoMessagesDialect::new(auth.clone()),
            timeout,
            wake_detector,
        )?);
        let usage_url = responses.endpoint_url("/v1/usage")?;
        let models_url = responses.endpoint_url("/v1/models")?;
        let base_url = responses.normalized_base_url().to_string();

        Ok(Self {
            chat,
            responses,
            messages,
            base_url,
            usage_url,
            models_url,
            auth,
            timeout,
            #[cfg(test)]
            connect_retry_delay: PRECOMMIT_CONNECT_RETRY_DELAY,
        })
    }

    #[cfg(test)]
    pub(super) fn with_connect_retry_delay(mut self, delay: Duration) -> Self {
        self.connect_retry_delay = delay;
        self
    }

    fn connect_retry_delay(&self) -> Duration {
        #[cfg(test)]
        {
            self.connect_retry_delay
        }
        #[cfg(not(test))]
        {
            PRECOMMIT_CONNECT_RETRY_DELAY
        }
    }

    /// `true` when a valid API key is currently configured.
    pub async fn is_authenticated(&self) -> bool {
        matches!(self.auth.load_credentials().await, Ok(Some(c)) if c.validate().is_ok())
    }

    pub(super) async fn bearer_header(&self) -> Result<HeaderValue, ProviderError> {
        self.auth.resolve_bearer_header_async().await
    }

    /// Fetches the subscription usage windows (`GET /v1/usage`).
    pub async fn fetch_usage(&self) -> Result<OpenCodeGoUsage, ProviderError> {
        let auth = self.bearer_header().await?;
        let timeout = self.timeout.min(USAGE_TIMEOUT);
        let wake_epoch = self.responses.client().wake_detector().check_and_advance();
        let response = send_with_connect_retry(
            || {
                self.responses
                    .client()
                    .client()
                    .get(self.usage_url.clone())
                    .timeout(timeout)
                    .header(header::AUTHORIZATION, auth.clone())
                    .header(header::ACCEPT, "application/json")
            },
            "opencode-go",
            "usage",
            wake_epoch,
            self.connect_retry_delay(),
            timeout,
        )
        .await
        .map_err(|err| sanitize_reqwest_error(err.error))?;
        let status = response.status().as_u16();
        let body = read_bounded(response, MAX_USAGE_BODY_BYTES).await?;
        match status {
            200..=299 => parse_opencode_go_usage(&body),
            401 => Err(ProviderError::AuthExpired(
                "OpenCode Go API key was rejected — check your key".to_string(),
            )),
            _ => {
                let (_, err) = sanitize_opencode_go_error_json(status, &body);
                Err(ProviderError::Upstream(
                    err["error"]["message"]
                        .as_str()
                        .unwrap_or("OpenCode Go usage request failed")
                        .to_string(),
                ))
            }
        }
    }
}

static CATALOG_REFRESH_ENABLED: AtomicBool = AtomicBool::new(false);
static CATALOG_REFRESH: Mutex<CatalogRefreshState> = Mutex::new(CatalogRefreshState::new());

/// Process-wide bookkeeping for the live model catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CatalogRefreshState {
    /// Active base URL (set when starting a bootstrap for a new host).
    pub(super) base_url: Option<String>,
    /// When the catalog for `base_url` is next due for a fetch (`None` until first completion).
    pub(super) next_due: Option<Instant>,
    /// A fetch is running for the current `generation`.
    pub(super) in_flight: bool,
    /// Monotonic generation incremented on every refresh start / host switch so stale-host
    /// completions cannot overwrite a newer host's catalog state.
    pub(super) generation: u64,
}

impl CatalogRefreshState {
    pub(super) const fn new() -> Self {
        Self {
            base_url: None,
            next_due: None,
            in_flight: false,
            generation: 0,
        }
    }
}

/// How a caller should refresh the catalog, if at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CatalogRefresh {
    /// Fresh, or another fetch is already running.
    Skip,
    /// Nothing was fetched yet from this base URL: fetch before serving, so routing does not
    /// depend on the built-in list or on another host's catalog.
    Bootstrap,
    /// Stale catalog from this base URL: serve it and fetch in the background.
    Background,
}

pub(super) fn catalog_refresh_decision(
    state: &CatalogRefreshState,
    base_url: &str,
    now: Instant,
) -> CatalogRefresh {
    if state.base_url.as_deref() != Some(base_url) {
        return CatalogRefresh::Bootstrap;
    }
    if state.in_flight {
        return CatalogRefresh::Skip;
    }
    match state.next_due {
        None => CatalogRefresh::Bootstrap,
        Some(due) if now < due => CatalogRefresh::Skip,
        Some(_) => CatalogRefresh::Background,
    }
}

/// Transitions `state` when starting a catalog refresh, returning
/// `(decision, generation, host_changed)`.
pub(super) fn begin_catalog_refresh(
    state: &mut CatalogRefreshState,
    base_url: &str,
    now: Instant,
) -> (CatalogRefresh, u64, bool) {
    let decision = catalog_refresh_decision(state, base_url, now);
    if decision == CatalogRefresh::Skip {
        return (CatalogRefresh::Skip, state.generation, false);
    }
    let host_changed = state.base_url.as_deref() != Some(base_url);
    state.generation = state.generation.wrapping_add(1);
    state.in_flight = true;
    if host_changed {
        state.base_url = Some(base_url.to_string());
        state.next_due = None;
    }
    (decision, state.generation, host_changed)
}

/// Commits the next refresh deadline if `generation` and `base_url` are still active.
/// Returns `false` when a newer host superseded this in-flight fetch.
pub(super) fn commit_catalog_refresh(
    state: &mut CatalogRefreshState,
    base_url: &str,
    generation: u64,
    now: Instant,
    delay: Duration,
) -> bool {
    if state.generation != generation || state.base_url.as_deref() != Some(base_url) {
        return false;
    }
    state.next_due = Some(now + delay);
    true
}

fn lock_catalog_refresh() -> std::sync::MutexGuard<'static, CatalogRefreshState> {
    CATALOG_REFRESH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Clears `in_flight` even if the fetch task is cancelled or panics, unless superseded by a newer
/// refresh generation.
struct InFlightGuard {
    generation: u64,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut state = lock_catalog_refresh();
        if state.generation == self.generation {
            state.in_flight = false;
        }
    }
}

/// Lets [`OpenCodeGoProvider::refresh_catalog_if_stale`] reach the network. Off by default so
/// tests and one-shot tools keep the built-in model list; the long-running proxy and Settings
/// UI turn it on at startup.
pub fn enable_opencode_go_catalog_refresh() {
    CATALOG_REFRESH_ENABLED.store(true, AtomicOrdering::Release);
}

impl OpenCodeGoProvider {
    /// Fetches the public model catalog (`GET /v1/models`). Sends no API key.
    pub async fn fetch_catalog(&self) -> Result<OpenCodeGoCatalog, ProviderError> {
        let timeout = self.timeout.min(CATALOG_FETCH_TIMEOUT);
        let wake_epoch = self.responses.client().wake_detector().check_and_advance();
        let response = send_with_connect_retry(
            || {
                self.responses
                    .client()
                    .client()
                    .get(self.models_url.clone())
                    .timeout(timeout)
                    .header(header::ACCEPT, "application/json")
            },
            "opencode-go",
            "models",
            wake_epoch,
            self.connect_retry_delay(),
            timeout,
        )
        .await
        .map_err(|err| sanitize_reqwest_error(err.error))?;
        let status = response.status();
        let body = read_bounded(response, MAX_CATALOG_BODY_BYTES).await?;
        if !status.is_success() {
            return Err(ProviderError::Upstream(format!(
                "OpenCode Go model catalog request failed with HTTP {}",
                status.as_u16()
            )));
        }
        OpenCodeGoCatalog::from_models_json(&body)
            .map_err(|err| ProviderError::Upstream(err.to_string()))
    }

    /// Keeps the live catalog current without stalling requests. The first call for a base URL
    /// fetches inline (once per base URL); later calls find the catalog fresh, or start a
    /// background fetch when it is older than six hours (five minutes after a failure) and
    /// return at once. No-op unless refresh is enabled.
    pub async fn refresh_catalog_if_stale(&self) {
        if !CATALOG_REFRESH_ENABLED.load(AtomicOrdering::Acquire) {
            return;
        }
        let (decision, generation) = {
            let mut state = lock_catalog_refresh();
            let (decision, generation, host_changed) =
                begin_catalog_refresh(&mut state, &self.base_url, Instant::now());
            if host_changed {
                // Reset to the built-in seed immediately so requests never route using the
                // previous host's catalog while the new host is bootstrapping.
                install_opencode_go_catalog(OpenCodeGoCatalog::seed());
            }
            (decision, generation)
        };
        match decision {
            CatalogRefresh::Skip => {}
            CatalogRefresh::Bootstrap => self.run_catalog_refresh(true, generation).await,
            CatalogRefresh::Background => {
                let provider = self.clone();
                tokio::spawn(async move { provider.run_catalog_refresh(false, generation).await });
            }
        }
    }

    async fn run_catalog_refresh(&self, bootstrap: bool, generation: u64) {
        let _in_flight = InFlightGuard { generation };
        let result = self.fetch_catalog().await;
        let mut state = lock_catalog_refresh();
        if state.generation != generation
            || state.base_url.as_deref() != Some(self.base_url.as_str())
        {
            tracing::debug!(
                base_url = %self.base_url,
                generation,
                active_generation = state.generation,
                "discarding stale OpenCode Go model catalog refresh"
            );
            return;
        }
        let delay = match result {
            Ok(catalog) => {
                tracing::info!(
                    models = catalog.models.len(),
                    "OpenCode Go model catalog refreshed"
                );
                install_opencode_go_catalog(catalog);
                CATALOG_TTL
            }
            Err(err) => {
                tracing::warn!(error = %err, "OpenCode Go model catalog refresh failed");
                if bootstrap {
                    // Never keep routing by a catalog fetched from a previous base URL.
                    install_opencode_go_catalog(OpenCodeGoCatalog::seed());
                }
                CATALOG_RETRY_DELAY
            }
        };
        commit_catalog_refresh(
            &mut state,
            &self.base_url,
            generation,
            Instant::now(),
            delay,
        );
    }
}

pub(super) fn normalize_opencode_go_base_url(raw: &str) -> Result<String, ProviderError> {
    companion_core::validate_upstream_url(raw)
        .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
    let parsed = Url::parse(raw).map_err(|err| {
        ProviderError::InvalidConfig(format!("malformed OpenCode Go base URL: {err}"))
    })?;
    let origin = parsed.origin().ascii_serialization();
    let mut base_path = parsed.path().trim_end_matches('/');
    loop {
        if let Some(stripped) = base_path.strip_suffix(OPENCODE_GO_CHAT_COMPLETIONS_PATH) {
            base_path = stripped.trim_end_matches('/');
        } else if let Some(stripped) = base_path.strip_suffix(OPENCODE_GO_RESPONSES_PATH) {
            base_path = stripped.trim_end_matches('/');
        } else if let Some(stripped) = base_path.strip_suffix("/openai/v1") {
            base_path = stripped.trim_end_matches('/');
        } else if let Some(stripped) = base_path.strip_suffix(OPENCODE_GO_MESSAGES_PATH) {
            base_path = stripped.trim_end_matches('/');
        } else if let Some(stripped) = base_path.strip_suffix("/anthropic/v1") {
            base_path = stripped.trim_end_matches('/');
        } else {
            break;
        }
    }
    Ok(format!("{origin}{base_path}"))
}

fn sanitize_reqwest_error(err: reqwest::Error) -> ProviderError {
    let sanitized = err.without_url();
    if sanitized.is_timeout() {
        ProviderError::Upstream("upstream OpenCode Go request timed out".to_string())
    } else if sanitized.is_connect() {
        ProviderError::Upstream("failed to connect to upstream OpenCode Go".to_string())
    } else {
        ProviderError::Upstream(format!(
            "upstream OpenCode Go transport error: {}",
            format_sanitized_reqwest_error(&sanitized)
        ))
    }
}

async fn read_bounded(
    mut response: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, ProviderError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(sanitize_reqwest_error)? {
        if body.len().saturating_add(chunk.len()) > max {
            return Err(ProviderError::Upstream(
                "OpenCode Go response exceeded size limit".to_string(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Parses `/v1beta/models/ocgo-<id>:(stream)GenerateContent` → (picker model, upstream model, streaming).
pub fn parse_gemini_opencode_go_path(
    path_and_query: &str,
) -> Result<(String, String, bool), ProviderError> {
    let raw_path = path_and_query
        .split_once('?')
        .map_or(path_and_query, |(p, _)| p);
    let rest = raw_path.strip_prefix(GEMINI_MODELS_PREFIX).ok_or_else(|| {
        ProviderError::InvalidPath("request path must start with '/v1beta/models/'".to_string())
    })?;
    let target = rest.strip_prefix("models/").unwrap_or(rest);
    let (model, action) = target.rsplit_once(':').ok_or_else(|| {
        ProviderError::InvalidPath("request path must include an action".to_string())
    })?;
    let is_streaming = match action {
        "streamGenerateContent" => true,
        "generateContent" => false,
        _ => {
            return Err(ProviderError::InvalidPath(
                "unsupported action for OpenCode Go; only :streamGenerateContent and :generateContent are supported"
                    .to_string(),
            ));
        }
    };
    let routed = parse_routing_slug(model)
        .map_err(|_| ProviderError::InvalidPath("unsupported OpenCode Go model".to_string()))?;
    if routed.target.provider != ProviderId::OpenCodeGo {
        return Err(ProviderError::InvalidPath(
            "unsupported OpenCode Go model".to_string(),
        ));
    }
    Ok((
        model.to_string(),
        routed.target.upstream_model,
        is_streaming,
    ))
}

/// `x-opencode-session` value: the Antigravity conversation ID when it is header-safe,
/// otherwise a fresh random ID (routing/caching hint only).
pub(super) fn session_header_value(conversation_id: Option<&str>) -> HeaderValue {
    conversation_id
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
        .and_then(|id| HeaderValue::from_str(id).ok())
        .unwrap_or_else(|| {
            HeaderValue::from_str(&format!("agyc-{}", uuid::Uuid::new_v4()))
                .unwrap_or_else(|_| HeaderValue::from_static("agy-companion"))
        })
}

/// Gemini-style model list: the enabled models, or the whole catalog when none are enabled.
pub fn opencode_go_models_list(enabled: &[String]) -> GeminiModelList {
    let ids: Vec<String> = if enabled.is_empty() {
        opencode_go_catalog()
            .models
            .iter()
            .map(|m| m.id.clone())
            .collect()
    } else {
        enabled.to_vec()
    };
    let models = ids
        .iter()
        .map(String::as_str)
        .map(|id| {
            let (ctx, out, _, _) = opencode_go_model_limits(id);
            GeminiModelInfo {
                name: format!("models/{}", opencode_go_picker_model_id(id)),
                display_name: Some(format!("{} (OpenCode Go)", opencode_go_display_name(id))),
                description: None,
                input_token_limit: Some(ctx),
                output_token_limit: Some(out),
                supported_generation_methods: vec!["generateContent".to_string()],
                thinking: Some(find_opencode_go_model(id).is_some_and(|m| m.reasoning_supported)),
            }
        })
        .collect();
    GeminiModelList { models }
}

impl ProviderAdapter for OpenCodeGoProvider {
    fn name(&self) -> &'static str {
        "opencode-go"
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        Box::pin(async move {
            // `req.api_key_override` is intentionally ignored so Gemini keys never leak upstream.
            let (_picker_model, upstream_model, _is_streaming) =
                parse_gemini_opencode_go_path(&req.path_and_query)?;
            self.refresh_catalog_if_stale().await;
            let catalog = opencode_go_catalog();
            let api = match catalog.find(&upstream_model) {
                Some(model) => model.api,
                None if catalog.live => {
                    return Err(ProviderError::InvalidPath(
                        "unsupported OpenCode Go model".to_string(),
                    ));
                }
                None => OpenCodeGoApi::ChatCompletions,
            };
            match api {
                OpenCodeGoApi::ChatCompletions => self.chat.forward_gemini(req).await,
                OpenCodeGoApi::Responses => self.responses.forward_gemini(req).await,
                OpenCodeGoApi::Messages => self.messages.forward_gemini(req).await,
            }
        })
    }

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async move { self.fetch_usage().await.map(|_| ()) })
    }

    fn list_models(
        &self,
        _api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        Box::pin(async move { Ok(opencode_go_models_list(&[])) })
    }
}
