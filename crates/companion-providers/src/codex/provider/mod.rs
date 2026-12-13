#[cfg(test)]
mod tests;

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use companion_core::{
    CURATED_CODEX_MODELS, CodexConfig, CodexRateLimitObservation, CodexRateLimitWindow,
    CodexRateLimitsSnapshot, CodexSignInBinding, DEFAULT_CODEX_BASE_URL, DEFAULT_CODEX_MODEL,
    ProviderId, RoutingEffort, WakeDetector, is_codex_model, parse_routing_slug,
    validate_codex_model_syntax,
};
use http::HeaderMap;
use http::header::{self, HeaderName, HeaderValue};
use serde_json::json;
use tokio::sync::mpsc::Sender;

use crate::codex::auth::CodexAuth;
use crate::codex::translate::{
    CODEX_PROVIDER_DISPLAY_NAME, CODEX_QUOTA_LIMIT_MSG, CODEX_SESSION_EXPIRED_MSG,
    CODEX_THOUGHT_SIGNATURE_PREFIX, DEFAULT_CODEX_INSTRUCTIONS,
};
#[cfg(any(test, debug_assertions))]
use crate::gemini::url::is_loopback_url;
use crate::http_client::{CODEX_H2_KEEPALIVE_INTERVAL, CODEX_H2_KEEPALIVE_TIMEOUT};
use crate::responses::{
    PreparedRequestAuth, ResolvedResponsesModel, ResponsesAdapter, ResponsesDialect,
    SystemPromptMode,
};
use crate::{
    BoxFuture, ForwardRequest, ForwardResponse, GeminiModelInfo, GeminiModelList, ProviderAdapter,
    ProviderError,
};

/// Centralized `OpenAI-Beta` header value sent to `chatgpt.com/backend-api/codex/responses`.
pub const CODEX_OPENAI_BETA_HEADER: &str = "responses=experimental";
/// Client version header satisfying live `chatgpt.com/backend-api/codex` gating for `gpt-6.3-astra` (`0.177.1`).
pub const CODEX_CLIENT_VERSION: &str = "0.177.1";
/// Originator header matching Codex CLI / OpenClaw subscription flow.
pub const CODEX_ORIGINATOR_HEADER: &str = "codex_cli_rs";

const CHATGPT_ACCOUNT_ID_HEADER: HeaderName = HeaderName::from_static("chatgpt-account-id");
const OPENAI_BETA_HEADER: HeaderName = HeaderName::from_static("openai-beta");
const ORIGINATOR_HEADER: HeaderName = HeaderName::from_static("originator");
const VERSION_HEADER: HeaderName = HeaderName::from_static("version");
const SESSION_ID_HEADER: HeaderName = HeaderName::from_static("session_id");

const HEALTH_CHECK_TIMEOUT_SECS: u64 = 15;

/// Best-effort quota observations for one listening proxy generation.
#[derive(Clone)]
pub struct CodexQuotaPublisher {
    sender: Sender<CodexRateLimitObservation>,
    next_seq: Arc<AtomicU64>,
}

impl CodexQuotaPublisher {
    pub fn new(sender: Sender<CodexRateLimitObservation>) -> Self {
        Self {
            sender,
            next_seq: Arc::new(AtomicU64::new(1)),
        }
    }

    fn observe_headers(
        &self,
        binding: CodexSignInBinding,
        dispatch_seq: u64,
        status: u16,
        headers: &HeaderMap,
    ) {
        if !(200..300).contains(&status) && status != 429 {
            return;
        }
        let observed_at_ms = chrono::Utc::now()
            .timestamp_millis()
            .try_into()
            .unwrap_or(0);
        let limits = parse_codex_rate_limits(headers, observed_at_ms);
        if limits.five_hour.is_some() || limits.weekly.is_some() {
            let _ = self.sender.try_send(CodexRateLimitObservation {
                binding,
                dispatch_seq,
                limits,
            });
        }
    }
}

/// Per-attempt opaque auth context carried from [`CodexDialect::prepare_auth`] to
/// [`CodexDialect::on_response`] for passive ChatGPT quota header capture.
#[derive(Debug, Clone, Copy)]
pub struct CodexAuthContext {
    quota_capture: Option<(CodexSignInBinding, u64)>,
}

/// ChatGPT Codex (`chatgpt.com/backend-api/codex/responses`) [`ResponsesDialect`] composing
/// [`ResponsesAdapter`].
#[derive(Clone)]
pub struct CodexDialect {
    auth: Arc<dyn CodexAuth>,
    quota_publisher: Option<CodexQuotaPublisher>,
    pub(crate) default_backend: bool,
    #[cfg(any(test, debug_assertions))]
    quota_loopback_fixture: bool,
    #[cfg(any(test, debug_assertions))]
    is_loopback_backend: bool,
}

impl fmt::Debug for CodexDialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexDialect")
            .field("default_backend", &self.default_backend)
            .field("has_quota_publisher", &self.quota_publisher.is_some())
            .finish_non_exhaustive()
    }
}

impl CodexDialect {
    fn new(auth: Arc<dyn CodexAuth>, default_backend: bool) -> Self {
        Self {
            auth,
            quota_publisher: None,
            default_backend,
            #[cfg(any(test, debug_assertions))]
            quota_loopback_fixture: false,
            #[cfg(any(test, debug_assertions))]
            is_loopback_backend: false,
        }
    }

    fn trusts_quota_headers(&self) -> bool {
        #[cfg(any(test, debug_assertions))]
        if self.quota_loopback_fixture && self.is_loopback_backend {
            return true;
        }
        self.default_backend
    }
}

impl ResponsesDialect for CodexDialect {
    type AuthContext = CodexAuthContext;

    fn provider_name(&self) -> &'static str {
        "openai-codex"
    }

    fn provider_display_name(&self) -> &'static str {
        CODEX_PROVIDER_DISPLAY_NAME
    }

    fn responses_path(&self) -> &'static str {
        "/responses"
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedResponsesModel, ProviderError> {
        let routed = parse_routing_slug(url_model).map_err(|_| {
            ProviderError::InvalidPath("unsupported OpenAI Codex model".to_string())
        })?;
        if routed.target.provider != ProviderId::OpenAiCodex {
            return Err(ProviderError::InvalidPath(
                "unsupported OpenAI Codex model".to_string(),
            ));
        }
        if url_model.starts_with("codex--") {
            validate_codex_model_syntax(&routed.target.upstream_model).map_err(|_| {
                ProviderError::InvalidPath("unsupported OpenAI Codex model".to_string())
            })?;
        }
        let (disable_reasoning, effort_override) = match routed.effort {
            None | Some(RoutingEffort::On) => (false, None),
            Some(RoutingEffort::Off) => (true, None),
            Some(RoutingEffort::Max) => (false, Some("xhigh".to_string())),
            Some(
                e @ (RoutingEffort::Minimal
                | RoutingEffort::Low
                | RoutingEffort::Medium
                | RoutingEffort::High
                | RoutingEffort::XHigh),
            ) => (false, Some(e.as_str().to_string())),
        };
        Ok(ResolvedResponsesModel {
            upstream_model: routed.target.upstream_model.clone(),
            canonical_model: routed.target.upstream_model,
            effort_override,
            disable_reasoning,
        })
    }

    fn prepare_auth<'a>(
        &'a self,
        session_id: Option<&'a str>,
        force_refresh: bool,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>> {
        Box::pin(async move {
            let creds = self.auth.valid_credentials(force_refresh).await?;
            let auth_header = build_bearer_header(creds.access_token.expose())?;
            let account_header = build_account_id_header(&creds.account_id)?;
            let session_id_header = session_id.map(build_session_id_header).transpose()?;

            let mut headers = Vec::with_capacity(6);
            headers.push((header::AUTHORIZATION, auth_header));
            headers.push((CHATGPT_ACCOUNT_ID_HEADER, account_header));
            headers.push((
                OPENAI_BETA_HEADER,
                HeaderValue::from_static(CODEX_OPENAI_BETA_HEADER),
            ));
            headers.push((
                ORIGINATOR_HEADER,
                HeaderValue::from_static(CODEX_ORIGINATOR_HEADER),
            ));
            headers.push((
                VERSION_HEADER,
                HeaderValue::from_static(CODEX_CLIENT_VERSION),
            ));
            if let Some(sid_header) = session_id_header {
                headers.push((SESSION_ID_HEADER, sid_header));
            }

            let quota_capture = self
                .quota_publisher
                .as_ref()
                .zip(creds.quota_binding)
                .filter(|_| self.trusts_quota_headers())
                .map(|(publisher, binding)| {
                    (binding, publisher.next_seq.fetch_add(1, Ordering::Relaxed))
                });

            Ok(PreparedRequestAuth {
                headers,
                context: CodexAuthContext { quota_capture },
            })
        })
    }

    fn supports_auth_refresh_retry(&self) -> bool {
        true
    }

    fn on_response(&self, status: u16, headers: &HeaderMap, auth_ctx: Self::AuthContext) {
        if let (Some(publisher), Some((binding, dispatch_seq))) =
            (self.quota_publisher.as_ref(), auth_ctx.quota_capture)
        {
            publisher.observe_headers(binding, dispatch_seq, status, headers);
        }
    }

    fn http2_keep_alive(&self) -> Option<(Duration, Duration)> {
        Some((CODEX_H2_KEEPALIVE_INTERVAL, CODEX_H2_KEEPALIVE_TIMEOUT))
    }

    fn system_prompt_mode(&self) -> SystemPromptMode {
        SystemPromptMode::DeveloperInputWithConstantInstructions(DEFAULT_CODEX_INSTRUCTIONS)
    }

    fn force_stream(&self) -> bool {
        true
    }

    fn store_responses(&self) -> Option<bool> {
        Some(false)
    }

    fn send_max_output_tokens(&self) -> bool {
        false
    }

    fn send_prompt_cache_key(&self) -> bool {
        true
    }

    fn default_reasoning_when_omitted(&self) -> bool {
        true
    }

    fn include_reasoning_summary(&self) -> bool {
        true
    }

    fn include_encrypted_reasoning(&self) -> bool {
        true
    }

    fn thought_signature_prefix(&self) -> &'static str {
        CODEX_THOUGHT_SIGNATURE_PREFIX
    }

    fn auth_error_message(&self) -> String {
        CODEX_SESSION_EXPIRED_MSG.to_string()
    }

    fn rate_limit_error_message(&self) -> String {
        CODEX_QUOTA_LIMIT_MSG.to_string()
    }
}

/// Direct 1-hop OpenAI Codex Responses API adapter implementing [`ProviderAdapter`].
#[derive(Clone)]
pub struct CodexProvider {
    adapter: ResponsesAdapter<CodexDialect>,
    default_model: String,
}

impl fmt::Debug for CodexProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexProvider")
            .field("base_url", &self.adapter.normalized_base_url())
            .field("default_model", &self.default_model)
            .field("timeout_secs", &self.adapter.timeout().as_secs())
            .finish_non_exhaustive()
    }
}

impl CodexProvider {
    /// Identify the default quota backend, allowing only trailing URL slashes.
    pub fn uses_default_backend(base_url: &str) -> bool {
        base_url.trim_end_matches('/') == DEFAULT_CODEX_BASE_URL
    }

    /// Constructs a validated `CodexProvider` from [`CodexConfig`] and a [`CodexAuth`] handle.
    pub fn from_config(
        config: &CodexConfig,
        auth: Arc<dyn CodexAuth>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_with_wake_detector(config, auth, Arc::new(WakeDetector::new()))
    }

    /// Constructs a validated `CodexProvider` sharing an injected [`WakeDetector`] for
    /// post-wake HTTP pool rotation without constructing a throwaway client.
    pub fn from_config_with_wake_detector(
        config: &CodexConfig,
        auth: Arc<dyn CodexAuth>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let mut provider = Self::new_with_timeout_and_wake_detector(
            config.base_url.as_str(),
            auth,
            Duration::from_secs(config.timeout_secs),
            wake_detector,
        )?;
        if is_codex_model(&config.default_model) {
            provider.default_model = config.default_model.clone();
        }
        Ok(provider)
    }

    /// Constructs a validated `CodexProvider` from [`CodexConfig`] using an explicit timeout.
    pub fn from_config_with_timeout(
        config: &CodexConfig,
        auth: Arc<dyn CodexAuth>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let mut provider = Self::new_with_timeout(config.base_url.as_str(), auth, timeout)?;
        if is_codex_model(&config.default_model) {
            provider.default_model = config.default_model.clone();
        }
        Ok(provider)
    }

    /// Constructs a validated `CodexProvider` from explicit parameters (`timeout_secs > 0`).
    pub fn new(
        base_url: impl Into<String>,
        auth: Arc<dyn CodexAuth>,
        timeout_secs: u64,
    ) -> Result<Self, ProviderError> {
        Self::new_with_timeout(base_url, auth, Duration::from_secs(timeout_secs))
    }

    /// Constructs a validated `CodexProvider` from explicit parameters (`!timeout.is_zero()`).
    pub fn new_with_timeout(
        base_url: impl Into<String>,
        auth: Arc<dyn CodexAuth>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::new_with_timeout_and_wake_detector(
            base_url,
            auth,
            timeout,
            Arc::new(WakeDetector::new()),
        )
    }

    /// Constructs a validated `CodexProvider` from explicit parameters and a shared
    /// [`WakeDetector`].
    pub fn new_with_timeout_and_wake_detector(
        base_url: impl Into<String>,
        auth: Arc<dyn CodexAuth>,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let raw_base_url = base_url.into();
        let default_backend = Self::uses_default_backend(&raw_base_url);
        let dialect = CodexDialect::new(auth, default_backend);
        #[allow(unused_mut)]
        let mut adapter = ResponsesAdapter::new(&raw_base_url, dialect, timeout, wake_detector)?;

        #[cfg(any(test, debug_assertions))]
        {
            let is_loopback = is_loopback_url(adapter.responses_url());
            adapter.dialect_mut().is_loopback_backend = is_loopback;
        }

        Ok(Self {
            adapter,
            default_model: DEFAULT_CODEX_MODEL.to_string(),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_connect_retry_delay(mut self, delay: Duration) -> Self {
        self.adapter = self.adapter.with_connect_retry_delay(delay);
        self
    }

    /// Enables passive quota capture without changing forwarding or issuing extra requests.
    pub fn with_quota_publisher(mut self, publisher: CodexQuotaPublisher) -> Self {
        self.adapter.dialect_mut().quota_publisher = Some(publisher);
        self
    }

    /// Test-only helper enabling quota header trust for loopback mock upstreams.
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    pub fn with_quota_loopback_fixture(mut self, enabled: bool) -> Self {
        self.adapter.dialect_mut().quota_loopback_fixture = enabled;
        self
    }

    pub fn normalized_base_url(&self) -> &str {
        self.adapter.normalized_base_url()
    }

    pub fn timeout(&self) -> Duration {
        self.adapter.timeout()
    }
}

impl ProviderAdapter for CodexProvider {
    fn name(&self) -> &'static str {
        self.adapter.name()
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        self.adapter.forward_gemini(req)
    }

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async move {
            let probe_body = Bytes::from(
                serde_json::to_vec(&json!({
                    "model": self.default_model,
                    "instructions": "Reply with ok.",
                    "input": [{
                        "type": "message",
                        "role": "user",
                        "content": [{ "type": "input_text", "text": "ping" }]
                    }],
                    "store": false,
                    "stream": true,
                    "reasoning": { "effort": "low", "summary": "auto" }
                }))
                .map_err(|_| {
                    ProviderError::InvalidConfig(
                        "failed to build Codex health check payload".to_string(),
                    )
                })?,
            );

            tracing::debug!(
                base_url = %self.adapter.normalized_base_url(),
                model = %self.default_model,
                "running OpenAI Codex upstream health check"
            );

            let timeout = self
                .adapter
                .timeout()
                .min(Duration::from_secs(HEALTH_CHECK_TIMEOUT_SECS));
            let response = self
                .adapter
                .send_raw_request(
                    &self.default_model,
                    probe_body,
                    "text/event-stream",
                    None,
                    Some(timeout),
                )
                .await?;

            if response.status().is_success() {
                return Ok(());
            }

            let code = response.status().as_u16();
            match code {
                401 => Err(ProviderError::AuthExpired(
                    CODEX_SESSION_EXPIRED_MSG.to_string(),
                )),
                429 => Err(ProviderError::Upstream(CODEX_QUOTA_LIMIT_MSG.to_string())),
                _ => Err(ProviderError::Upstream(format!(
                    "OpenAI Codex health check failed with HTTP {code}"
                ))),
            }
        })
    }

    fn list_models(
        &self,
        _api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        Box::pin(async move {
            let models = CURATED_CODEX_MODELS
                .iter()
                .map(|m| GeminiModelInfo {
                    name: format!("models/{}", m.id),
                    display_name: Some(m.display_name.to_string()),
                    description: None,
                    input_token_limit: Some(m.context_window),
                    output_token_limit: Some(m.max_output_tokens),
                    supported_generation_methods: vec!["generateContent".to_string()],
                    thinking: Some(true),
                })
                .collect();
            Ok(GeminiModelList { models })
        })
    }
}

fn parse_codex_rate_limits(headers: &HeaderMap, observed_at_ms: u64) -> CodexRateLimitsSnapshot {
    let mut limits = CodexRateLimitsSnapshot::default();
    for (duration, used, reset) in [
        (
            "x-codex-primary-window-minutes",
            "x-codex-primary-used-percent",
            "x-codex-primary-reset-at",
        ),
        (
            "x-codex-secondary-window-minutes",
            "x-codex-secondary-used-percent",
            "x-codex-secondary-reset-at",
        ),
    ] {
        let slot = match parse_quota_header(headers, duration) {
            Some(300u32) => &mut limits.five_hour,
            Some(10080u32) => &mut limits.weekly,
            _ => continue,
        };
        let Some(used_percent) =
            parse_quota_header(headers, used).filter(|used: &f64| (0.0..=100.0).contains(used))
        else {
            continue;
        };
        let resets_at = parse_quota_header::<i64>(headers, reset)
            .filter(|&secs| secs > 0 && chrono::DateTime::from_timestamp(secs, 0).is_some())
            .map(|secs| secs as u64);
        if slot.is_some() {
            // Two valid slots claiming the same duration are ambiguous.
            *slot = None;
        } else {
            *slot = Some(CodexRateLimitWindow {
                used_percent,
                resets_at,
                observed_at_ms,
            });
        }
    }
    limits
}

fn parse_quota_header<T: FromStr>(headers: &HeaderMap, name: &'static str) -> Option<T> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok()?.trim().parse().ok()
}

fn build_bearer_header(access_token: &str) -> Result<HeaderValue, ProviderError> {
    if access_token.is_empty() || !access_token.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(ProviderError::InvalidConfig(
            "Codex access token contains invalid header characters".to_string(),
        ));
    }
    let mut hv = HeaderValue::from_str(&format!("Bearer {access_token}")).map_err(|_| {
        ProviderError::InvalidConfig(
            "Codex access token contains invalid header characters".to_string(),
        )
    })?;
    hv.set_sensitive(true);
    Ok(hv)
}

fn build_account_id_header(account_id: &str) -> Result<HeaderValue, ProviderError> {
    if account_id.is_empty() || !account_id.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err(ProviderError::InvalidConfig(
            "Codex account_id contains invalid header characters".to_string(),
        ));
    }
    let mut hv = HeaderValue::from_str(account_id).map_err(|_| {
        ProviderError::InvalidConfig(
            "Codex account_id contains invalid header characters".to_string(),
        )
    })?;
    hv.set_sensitive(true);
    Ok(hv)
}

fn build_session_id_header(session_id: &str) -> Result<HeaderValue, ProviderError> {
    if session_id.is_empty()
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ProviderError::InvalidRequest(
            "Codex session_id contains invalid header characters".to_string(),
        ));
    }
    HeaderValue::from_str(session_id).map_err(|_| {
        ProviderError::InvalidRequest(
            "Codex session_id contains invalid header characters".to_string(),
        )
    })
}
