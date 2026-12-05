use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use companion_core::{
    CURATED_CODEX_MODELS, CodexConfig, CodexCredentials, CodexRateLimitObservation,
    CodexRateLimitWindow, CodexRateLimitsSnapshot, CodexSignInBinding, CoreError,
    DEFAULT_CODEX_BASE_URL, DEFAULT_CODEX_MODEL, WakeDetector, is_codex_model,
    validate_upstream_url, validate_url_path,
};
use futures_util::{Stream, StreamExt};
use http::HeaderMap;
use http::header::{self, HeaderName, HeaderValue};
use serde_json::json;
use tokio::sync::mpsc::Sender;
use url::{Origin, Url};

use crate::codex::auth::CodexAuth;
use crate::codex::translate::{
    CodexSseTranslator, CodexStreamTranslation, UnaryGeminiAggregator,
    extract_safe_codex_error_fields, sanitize_codex_error_json,
    translate_gemini_to_codex_request_with_cache_key,
};
use crate::gemini::url::is_loopback_url;
use crate::http_client::{
    CODEX_H2_KEEPALIVE_INTERVAL, CODEX_H2_KEEPALIVE_TIMEOUT, OUTBOUND_MAX_CONNECT_TIMEOUT,
    OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE, PRECOMMIT_CONNECT_RETRY_DELAY,
    RotatingHttpClient, attach_retry_info, current_epoch_ms, parse_retry_after_ms,
    send_with_connect_retry, validate_retry_after_header,
};
use crate::{
    BoxFuture, ByteStream, ForwardRequest, ForwardResponse, GeminiModelInfo, GeminiModelList,
    ProviderAdapter, ProviderError,
};

/// Centralized `OpenAI-Beta` header value sent to `chatgpt.com/backend-api/codex/responses`.
pub const CODEX_OPENAI_BETA_HEADER: &str = "responses=experimental";
/// Client version header satisfying `gpt-6.2-*` `minimal_client_version: "0.166.0"`.
pub const CODEX_CLIENT_VERSION: &str = "0.166.0";
/// Originator header matching Codex CLI / OpenClaw subscription flow.
pub const CODEX_ORIGINATOR_HEADER: &str = "codex_cli_rs";

const GEMINI_MODELS_PREFIX: &str = "/v1beta/models/";
const CHATGPT_ACCOUNT_ID_HEADER: HeaderName = HeaderName::from_static("chatgpt-account-id");
const OPENAI_BETA_HEADER: HeaderName = HeaderName::from_static("openai-beta");
const ORIGINATOR_HEADER: HeaderName = HeaderName::from_static("originator");
const VERSION_HEADER: HeaderName = HeaderName::from_static("version");
const SESSION_ID_HEADER: HeaderName = HeaderName::from_static("session_id");

const HEALTH_CHECK_TIMEOUT_SECS: u64 = 15;
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;
const CODEX_SESSION_EXPIRED_MSG: &str = "OpenAI Codex session expired — sign in again";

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

    fn observe(
        &self,
        binding: CodexSignInBinding,
        dispatch_seq: u64,
        response: &reqwest::Response,
    ) {
        let status = response.status();
        if !status.is_success() && status != reqwest::StatusCode::TOO_MANY_REQUESTS {
            return;
        }
        let observed_at_ms = chrono::Utc::now()
            .timestamp_millis()
            .try_into()
            .unwrap_or(0);
        let limits = parse_codex_rate_limits(response.headers(), observed_at_ms);
        if limits.five_hour.is_some() || limits.weekly.is_some() {
            let _ = self.sender.try_send(CodexRateLimitObservation {
                binding,
                dispatch_seq,
                limits,
            });
        }
    }
}

/// Direct 1-hop OpenAI Codex Responses API adapter implementing [`ProviderAdapter`].
#[derive(Clone)]
pub struct CodexProvider {
    client: RotatingHttpClient,
    responses_url: Url,
    normalized_base_url: String,
    auth: Arc<dyn CodexAuth>,
    timeout: Duration,
    default_model: String,
    quota_publisher: Option<CodexQuotaPublisher>,
    default_backend: bool,
    #[cfg(any(test, debug_assertions))]
    quota_loopback_fixture: bool,
    #[cfg(test)]
    connect_retry_delay: Duration,
}

impl fmt::Debug for CodexProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexProvider")
            .field("base_url", &self.normalized_base_url)
            .field("default_model", &self.default_model)
            .field("timeout_secs", &self.timeout.as_secs())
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

    /// Constructs a validated `CodexProvider` from explicit parameters and a shared [`WakeDetector`].
    pub fn new_with_timeout_and_wake_detector(
        base_url: impl Into<String>,
        auth: Arc<dyn CodexAuth>,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        if timeout.is_zero() {
            return Err(ProviderError::InvalidConfig(
                "timeout must be greater than 0".to_string(),
            ));
        }

        let base_url = base_url.into();
        let default_backend = Self::uses_default_backend(&base_url);
        let (base_url, normalized_base_url, responses_url) = normalize_codex_base_url(&base_url)?;

        let connect_timeout = timeout.min(OUTBOUND_MAX_CONNECT_TIMEOUT);
        let is_loopback = is_loopback_url(&base_url);

        let client = RotatingHttpClient::new(wake_detector, move || {
            let mut builder = reqwest::Client::builder()
                .read_timeout(timeout)
                .connect_timeout(connect_timeout)
                .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT)
                .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
                .http2_keep_alive_interval(CODEX_H2_KEEPALIVE_INTERVAL)
                .http2_keep_alive_timeout(CODEX_H2_KEEPALIVE_TIMEOUT)
                .http2_keep_alive_while_idle(true)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("agy-companion/", env!("CARGO_PKG_VERSION")));

            // Bypass ambient HTTP_PROXY/HTTPS_PROXY strictly on loopback upstreams (S3).
            if is_loopback {
                builder = builder.no_proxy();
            }

            builder.build()
        })
        .map_err(|err| {
            ProviderError::InvalidConfig(format!(
                "failed to initialize Codex HTTP client: {}",
                err.without_url()
            ))
        })?;

        Ok(Self {
            client,
            responses_url,
            normalized_base_url,
            auth,
            timeout,
            default_model: DEFAULT_CODEX_MODEL.to_string(),
            quota_publisher: None,
            default_backend,
            #[cfg(any(test, debug_assertions))]
            quota_loopback_fixture: false,
            #[cfg(test)]
            connect_retry_delay: PRECOMMIT_CONNECT_RETRY_DELAY,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_connect_retry_delay(mut self, delay: Duration) -> Self {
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

    /// Enables passive quota capture without changing forwarding or issuing extra requests.
    pub fn with_quota_publisher(mut self, publisher: CodexQuotaPublisher) -> Self {
        self.quota_publisher = Some(publisher);
        self
    }

    /// Test-only helper enabling quota header trust for loopback mock upstreams.
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    pub fn with_quota_loopback_fixture(mut self, enabled: bool) -> Self {
        self.quota_loopback_fixture = enabled;
        self
    }

    fn trusts_quota_headers(&self) -> bool {
        #[cfg(any(test, debug_assertions))]
        if self.quota_loopback_fixture && is_loopback_url(&self.responses_url) {
            return true;
        }
        self.default_backend
    }

    pub fn normalized_base_url(&self) -> &str {
        &self.normalized_base_url
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    async fn send_responses_request(
        &self,
        model: &str,
        body: Bytes,
        creds: &CodexCredentials,
        session_id: Option<&str>,
        timeout_override: Option<Duration>,
    ) -> Result<reqwest::Response, ProviderError> {
        let auth_header = build_bearer_header(creds.access_token.expose())?;
        let account_header = build_account_id_header(&creds.account_id)?;
        let session_id_header = session_id.map(build_session_id_header).transpose()?;

        let build_request = || {
            let mut req = self
                .client
                .client()
                .post(self.responses_url.clone())
                .header(header::AUTHORIZATION, auth_header.clone())
                .header(CHATGPT_ACCOUNT_ID_HEADER, account_header.clone())
                .header(
                    OPENAI_BETA_HEADER,
                    HeaderValue::from_static(CODEX_OPENAI_BETA_HEADER),
                )
                .header(
                    ORIGINATOR_HEADER,
                    HeaderValue::from_static(CODEX_ORIGINATOR_HEADER),
                )
                .header(
                    VERSION_HEADER,
                    HeaderValue::from_static(CODEX_CLIENT_VERSION),
                )
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )
                .header(
                    header::ACCEPT,
                    HeaderValue::from_static("text/event-stream"),
                )
                .body(body.clone());

            if let Some(ref sid_header) = session_id_header {
                req = req.header(SESSION_ID_HEADER, sid_header.clone());
            }

            req
        };

        let capture = self
            .quota_publisher
            .as_ref()
            .zip(creds.quota_binding)
            .filter(|_| self.trusts_quota_headers())
            .map(|(publisher, binding)| {
                (
                    publisher,
                    binding,
                    publisher.next_seq.fetch_add(1, Ordering::Relaxed),
                )
            });

        // Gate Layer 3 connect retry strictly on inference (`timeout_override.is_none()`) so
        // `health_check()` fails fast on closed ports without sleeping.
        let response = if let Some(timeout) = timeout_override {
            build_request()
                .timeout(timeout)
                .send()
                .await
                .map_err(sanitize_reqwest_error)?
        } else {
            let wake_epoch = self.client.wake_detector().check_and_advance();
            send_with_connect_retry(
                build_request,
                "openai-codex",
                model,
                wake_epoch,
                self.connect_retry_delay(),
                self.timeout,
            )
            .await
            .map_err(|err| sanitize_reqwest_error(err.error))?
        };
        if let Some((publisher, binding, dispatch_seq)) = capture {
            publisher.observe(binding, dispatch_seq, &response);
        }
        Ok(response)
    }

    async fn send_with_single_401_retry(
        &self,
        model: &str,
        body: Bytes,
        session_id: Option<&str>,
        timeout_override: Option<Duration>,
    ) -> Result<reqwest::Response, ProviderError> {
        let creds = self.auth.valid_credentials(false).await?;
        let response = self
            .send_responses_request(model, body.clone(), &creds, session_id, timeout_override)
            .await?;

        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            tracing::debug!(
                base_url = %self.normalized_base_url,
                "Codex upstream returned 401; attempting single forced token refresh and retry"
            );
            let refreshed = self.auth.valid_credentials(true).await?;
            return self
                .send_responses_request(model, body, &refreshed, session_id, timeout_override)
                .await;
        }

        Ok(response)
    }
}

impl ProviderAdapter for CodexProvider {
    fn name(&self) -> &'static str {
        "openai-codex"
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        Box::pin(async move {
            let (model, is_streaming) = parse_gemini_codex_path(&req.path_and_query)?;
            let translated = translate_gemini_to_codex_request_with_cache_key(
                &model,
                &req.body,
                req.conversation_id.as_deref(),
            )?;
            let session_id = translated
                .get("prompt_cache_key")
                .and_then(serde_json::Value::as_str);
            let reasoning_effort = translated
                .get("reasoning")
                .and_then(|r| r.get("effort"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_else(|| {
                    if translated.get("reasoning").is_some() {
                        "default"
                    } else {
                        "disabled"
                    }
                });
            let reasoning_summary = translated
                .get("reasoning")
                .and_then(|r| r.get("summary"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("none");
            let replayed_reasoning_items = translated
                .get("input")
                .and_then(serde_json::Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| {
                            item.get("type").and_then(serde_json::Value::as_str)
                                == Some("reasoning")
                        })
                        .count()
                })
                .unwrap_or(0);
            let codex_body = Bytes::from(serde_json::to_vec(&translated).map_err(|_| {
                ProviderError::InvalidRequest(
                    "failed to serialize translated Codex request".to_string(),
                )
            })?);

            tracing::debug!(
                base_url = %self.normalized_base_url,
                model = %model,
                is_streaming,
                body_len = codex_body.len(),
                reasoning_effort,
                reasoning_summary,
                replayed_reasoning_items,
                "forwarding Gemini request to OpenAI Codex Responses API"
            );

            let response = self
                .send_with_single_401_retry(&model, codex_body, session_id, None)
                .await?;
            let status = response.status();

            if !status.is_success() {
                let retry_after = validate_retry_after_header(
                    response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok()),
                );
                let err_body = read_bounded_body(response, MAX_ERROR_BODY_BYTES).await;
                let (mapped_status, mut err_json) =
                    sanitize_codex_error_json(status.as_u16(), &err_body);
                let forwarded_retry_after = if mapped_status == 429 || mapped_status == 503 {
                    let delay_ms = parse_retry_after_ms(retry_after.as_deref(), current_epoch_ms());
                    attach_retry_info(&mut err_json, delay_ms);
                    retry_after
                } else {
                    None
                };
                let (error_code, error_type) = extract_safe_codex_error_fields(&err_body);
                tracing::warn!(
                    base_url = %self.normalized_base_url,
                    model = %model,
                    is_streaming,
                    upstream_status = status.as_u16(),
                    mapped_status,
                    error_code = error_code.as_deref().unwrap_or("none"),
                    error_type = error_type.as_deref().unwrap_or("none"),
                    "OpenAI Codex returned non-2xx response"
                );
                let payload = Bytes::from(serde_json::to_vec(&err_json).unwrap_or_else(|_| {
                    br#"{"error":{"code":503,"message":"OpenAI Codex upstream service error","status":"UNAVAILABLE"}}"#.to_vec()
                }));
                return Ok(ForwardResponse {
                    status: mapped_status,
                    content_type: Some("application/json".to_string()),
                    retry_after: forwarded_retry_after,
                    stream: single_bytes_stream(payload),
                });
            }

            if is_streaming {
                let raw_stream = Box::pin(response.bytes_stream());
                let translated_stream: ByteStream = Box::pin(CodexSseByteStream::new(raw_stream));
                Ok(ForwardResponse {
                    status: 200,
                    content_type: Some("text/event-stream".to_string()),
                    retry_after: None,
                    stream: translated_stream,
                })
            } else {
                let mut raw_stream = response.bytes_stream();
                let mut translator = CodexSseTranslator::new();
                let mut aggregator = UnaryGeminiAggregator::new();

                while let Some(chunk_res) = raw_stream.next().await {
                    let bytes = chunk_res.map_err(sanitize_reqwest_error)?;
                    for translated_chunk in translator.push_chunk(&bytes)? {
                        aggregator.push_chunk(translated_chunk)?;
                    }
                }
                match translator.finish() {
                    Ok(trailing_chunks) => {
                        for translated_chunk in trailing_chunks {
                            aggregator.push_chunk(translated_chunk)?;
                        }
                    }
                    Err(_) if aggregator.has_error_frame() => {}
                    Err(err) => return Err(err),
                }

                let (final_status, final_json) = aggregator.finish()?;
                let payload = Bytes::from(serde_json::to_vec(&final_json).map_err(|_| {
                    ProviderError::Upstream(
                        "failed to serialize translated Codex unary response".to_string(),
                    )
                })?);
                Ok(ForwardResponse {
                    status: final_status,
                    content_type: Some("application/json".to_string()),
                    retry_after: None,
                    stream: single_bytes_stream(payload),
                })
            }
        })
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
                base_url = %self.normalized_base_url,
                model = %self.default_model,
                "running OpenAI Codex upstream health check"
            );

            let timeout = self
                .timeout
                .min(Duration::from_secs(HEALTH_CHECK_TIMEOUT_SECS));
            let response = self
                .send_with_single_401_retry(&self.default_model, probe_body, None, Some(timeout))
                .await?;

            if response.status().is_success() {
                return Ok(());
            }

            let code = response.status().as_u16();
            match code {
                401 => Err(ProviderError::AuthExpired(
                    CODEX_SESSION_EXPIRED_MSG.to_string(),
                )),
                429 => Err(ProviderError::Upstream(
                    "ChatGPT Codex quota limit reached".to_string(),
                )),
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

struct CodexSseByteStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: CodexSseTranslator,
    buffered_frames: VecDeque<Bytes>,
    inner_done: bool,
    failed: bool,
}

impl CodexSseByteStream {
    fn new(inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self {
            inner,
            translator: CodexSseTranslator::new(),
            buffered_frames: VecDeque::new(),
            inner_done: false,
            failed: false,
        }
    }
}

impl Stream for CodexSseByteStream {
    type Item = Result<Bytes, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        loop {
            if let Some(frame) = this.buffered_frames.pop_front() {
                return Poll::Ready(Some(Ok(frame)));
            }
            if this.failed || this.inner_done {
                return Poll::Ready(None);
            }

            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => match this.translator.push_chunk_stream(&chunk) {
                    Ok(CodexStreamTranslation {
                        chunks,
                        terminal_error,
                    }) => {
                        if let Some(err) = terminal_error {
                            tracing::warn!(
                                error = %err,
                                "OpenAI Codex SSE stream terminated with error"
                            );
                            this.failed = true;
                            return Poll::Ready(Some(Err(err)));
                        }
                        for item in chunks {
                            match CodexSseTranslator::format_gemini_sse_frame(&item) {
                                Ok(frame) => this.buffered_frames.push_back(frame),
                                Err(err) => {
                                    tracing::warn!(
                                        error = %err,
                                        "OpenAI Codex SSE stream terminated with error"
                                    );
                                    this.failed = true;
                                    return Poll::Ready(Some(Err(err)));
                                }
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "OpenAI Codex SSE stream terminated with error"
                        );
                        this.failed = true;
                        return Poll::Ready(Some(Err(err)));
                    }
                },
                Poll::Ready(Some(Err(req_err))) => {
                    let err = sanitize_reqwest_error(req_err);
                    tracing::warn!(
                        error = %err,
                        "OpenAI Codex SSE stream terminated with error"
                    );
                    this.failed = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    this.inner_done = true;
                    match this.translator.finish_stream() {
                        Ok(CodexStreamTranslation {
                            chunks,
                            terminal_error,
                        }) => {
                            if let Some(err) = terminal_error {
                                tracing::warn!(
                                    error = %err,
                                    "OpenAI Codex SSE stream terminated with error"
                                );
                                this.failed = true;
                                return Poll::Ready(Some(Err(err)));
                            }
                            for item in chunks {
                                match CodexSseTranslator::format_gemini_sse_frame(&item) {
                                    Ok(frame) => this.buffered_frames.push_back(frame),
                                    Err(err) => {
                                        tracing::warn!(
                                            error = %err,
                                            "OpenAI Codex SSE stream terminated with error"
                                        );
                                        this.failed = true;
                                        return Poll::Ready(Some(Err(err)));
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "OpenAI Codex SSE stream terminated with error"
                            );
                            this.failed = true;
                            return Poll::Ready(Some(Err(err)));
                        }
                    }
                }
            }
        }
    }
}

fn single_bytes_stream(bytes: Bytes) -> ByteStream {
    Box::pin(futures_util::stream::once(async move { Ok(bytes) }))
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

fn normalize_codex_base_url(raw: &str) -> Result<(Url, String, Url), ProviderError> {
    validate_upstream_url(raw).map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;

    let parsed = Url::parse(raw)
        .map_err(|err| ProviderError::InvalidConfig(format!("malformed Codex base URL: {err}")))?;
    if !matches!(parsed.origin(), Origin::Tuple(..)) {
        return Err(ProviderError::InvalidConfig(
            "Codex base URL must have a tuple origin".to_string(),
        ));
    }

    let origin = parsed.origin().ascii_serialization();
    let mut base_path = parsed.path().trim_end_matches('/');
    while let Some(stripped) = base_path.strip_suffix("/responses") {
        base_path = stripped.trim_end_matches('/');
    }

    let normalized_str = format!("{origin}{base_path}");
    let normalized = Url::parse(&normalized_str).map_err(|_| {
        ProviderError::InvalidConfig("normalized Codex base URL failed re-parse".to_string())
    })?;

    let expected_base_path = if base_path.is_empty() { "/" } else { base_path };
    if normalized.scheme() != parsed.scheme()
        || normalized.host_str() != parsed.host_str()
        || normalized.port_or_known_default() != parsed.port_or_known_default()
        || !normalized.username().is_empty()
        || normalized.password().is_some()
        || normalized.query().is_some()
        || normalized.fragment().is_some()
        || normalized.path() != expected_base_path
    {
        return Err(ProviderError::InvalidConfig(
            "Codex base URL normalization invariant failed".to_string(),
        ));
    }

    let responses_str = format!("{normalized_str}/responses");
    let responses_url = Url::parse(&responses_str).map_err(|_| {
        ProviderError::InvalidConfig("Codex responses URL failed canonical parse".to_string())
    })?;
    let expected_responses_path = format!("{base_path}/responses");
    if responses_url.scheme() != normalized.scheme()
        || responses_url.host_str() != normalized.host_str()
        || responses_url.port_or_known_default() != normalized.port_or_known_default()
        || !responses_url.username().is_empty()
        || responses_url.password().is_some()
        || responses_url.query().is_some()
        || responses_url.fragment().is_some()
        || responses_url.path() != expected_responses_path
    {
        return Err(ProviderError::InvalidConfig(
            "Codex responses URL failed post-parse equivalence check".to_string(),
        ));
    }

    Ok((normalized, normalized_str, responses_url))
}

fn parse_gemini_codex_path(path_and_query: &str) -> Result<(String, bool), ProviderError> {
    if path_and_query.is_empty()
        || !path_and_query.bytes().all(|b| (0x21..=0x7E).contains(&b))
        || path_and_query.contains('#')
        || path_and_query.contains('\\')
    {
        return Err(ProviderError::InvalidPath(
            "request path must be non-empty printable ASCII without whitespace, controls, '#', or '\\'"
                .to_string(),
        ));
    }

    let raw_path = path_and_query
        .split_once('?')
        .map_or(path_and_query, |(p, _)| p);

    let Some(rest) = raw_path.strip_prefix(GEMINI_MODELS_PREFIX) else {
        return Err(ProviderError::InvalidPath(
            "request path must start with '/v1beta/models/'".to_string(),
        ));
    };
    if rest.is_empty() || rest.split('/').any(str::is_empty) {
        return Err(ProviderError::InvalidPath(
            "request path must include a valid model target after '/v1beta/models/'".to_string(),
        ));
    }

    validate_url_path(raw_path).map_err(|err| match err {
        CoreError::InvalidBaseUrl { reason } => {
            ProviderError::InvalidPath(reason.replace("base URL path", "request path"))
        }
        other => ProviderError::InvalidPath(other.to_string()),
    })?;

    let target = rest.strip_prefix("models/").unwrap_or(rest);
    let Some((model, action)) = target.rsplit_once(':') else {
        return Err(ProviderError::InvalidPath(
            "request path must include an action (':streamGenerateContent' or ':generateContent')"
                .to_string(),
        ));
    };

    let is_streaming = match action {
        "streamGenerateContent" => true,
        "generateContent" => false,
        _ => {
            return Err(ProviderError::InvalidPath(
                "unsupported action for OpenAI Codex; only :streamGenerateContent and :generateContent are supported"
                    .to_string(),
            ));
        }
    };

    if !is_codex_model(model) {
        return Err(ProviderError::InvalidPath(
            "unsupported OpenAI Codex model".to_string(),
        ));
    }

    Ok((model.to_string(), is_streaming))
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

fn sanitize_reqwest_error(err: reqwest::Error) -> ProviderError {
    let sanitized = err.without_url();
    if sanitized.is_timeout() {
        ProviderError::Upstream("upstream Codex request timed out".to_string())
    } else if sanitized.is_connect() {
        ProviderError::Upstream("failed to connect to upstream Codex".to_string())
    } else {
        ProviderError::Upstream(format!("upstream Codex transport error: {sanitized}"))
    }
}

async fn read_bounded_body(mut response: reqwest::Response, max_bytes: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while body.len() < max_bytes {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = max_bytes - body.len();
                let take = chunk.len().min(remaining);
                body.extend_from_slice(&chunk[..take]);
                if chunk.len() > remaining {
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    body
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use companion_core::{AUTH_SCHEMA_VERSION, CodexAuthMode, SecretString};
    use tokio::net::TcpListener;

    use super::*;

    struct StubCodexAuth {
        initial: Mutex<Option<Result<CodexCredentials, String>>>,
        refreshed: Mutex<Option<Result<CodexCredentials, String>>>,
        force_refresh_calls: AtomicUsize,
        normal_calls: AtomicUsize,
    }

    impl StubCodexAuth {
        fn with_tokens(initial_token: &str, refreshed_token: &str) -> Self {
            Self {
                initial: Mutex::new(Some(Ok(sample_creds(initial_token, "acct_test_1234")))),
                refreshed: Mutex::new(Some(Ok(sample_creds(refreshed_token, "acct_test_1234")))),
                force_refresh_calls: AtomicUsize::new(0),
                normal_calls: AtomicUsize::new(0),
            }
        }

        fn unauthenticated() -> Self {
            Self {
                initial: Mutex::new(None),
                refreshed: Mutex::new(None),
                force_refresh_calls: AtomicUsize::new(0),
                normal_calls: AtomicUsize::new(0),
            }
        }
    }

    fn sample_creds(token: &str, account_id: &str) -> CodexCredentials {
        CodexCredentials {
            schema_version: AUTH_SCHEMA_VERSION,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new(token),
            refresh_token: SecretString::new("refresh_tok_secret_value"),
            id_token: None,
            account_id: account_id.to_string(),
            expires_at_ms: 4_102_444_800_000,
            plan_type: Some("pro".to_string()),
            email_hint: Some("u***@example.com".to_string()),
            last_refresh_utc: "2026-11-26T00:00:00Z".to_string(),
            quota_binding: None,
        }
    }

    impl CodexAuth for StubCodexAuth {
        fn valid_credentials(
            &self,
            force_refresh: bool,
        ) -> BoxFuture<'_, Result<CodexCredentials, ProviderError>> {
            Box::pin(async move {
                if force_refresh {
                    self.force_refresh_calls.fetch_add(1, Ordering::SeqCst);
                    match self.refreshed.lock().unwrap().as_ref() {
                        Some(Ok(c)) => Ok(c.clone()),
                        Some(Err(msg)) => Err(ProviderError::AuthExpired(msg.clone())),
                        None => Err(ProviderError::NotAuthenticated(
                            "OpenAI Codex is not signed in".to_string(),
                        )),
                    }
                } else {
                    self.normal_calls.fetch_add(1, Ordering::SeqCst);
                    match self.initial.lock().unwrap().as_ref() {
                        Some(Ok(c)) => Ok(c.clone()),
                        Some(Err(msg)) => Err(ProviderError::AuthExpired(msg.clone())),
                        None => Err(ProviderError::NotAuthenticated(
                            "OpenAI Codex is not signed in".to_string(),
                        )),
                    }
                }
            })
        }
    }

    #[derive(Clone, Default)]
    struct MockCodexState {
        calls: Arc<AtomicUsize>,
        captured_headers: Arc<Mutex<Vec<HashMap<String, String>>>>,
        captured_bodies: Arc<Mutex<Vec<serde_json::Value>>>,
        mode: Arc<Mutex<MockMode>>,
        quota_headers: Arc<Mutex<HeaderMap>>,
    }

    #[derive(Clone, Default)]
    enum MockMode {
        #[default]
        SuccessSse,
        UnauthorizedOnceThenSuccess,
        AlwaysUnauthorized,
        RateLimitedWithSecret,
        Redirect,
    }

    use std::collections::HashMap;

    async fn mock_responses_handler(
        State(state): State<MockCodexState>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let call_num = state.calls.fetch_add(1, Ordering::SeqCst);
        let mut hmap = HashMap::new();
        for (k, v) in &headers {
            if let Ok(s) = v.to_str() {
                hmap.insert(k.as_str().to_ascii_lowercase(), s.to_string());
            }
        }
        state.captured_headers.lock().unwrap().push(hmap);
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body) {
            state.captured_bodies.lock().unwrap().push(val);
        }

        let mode = state.mode.lock().unwrap().clone();
        let mut response = match mode {
            MockMode::SuccessSse => sse_ok_response(),
            MockMode::UnauthorizedOnceThenSuccess => {
                if call_num == 0 {
                    (
                        StatusCode::UNAUTHORIZED,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"error":{"code":"token_expired","message":"Bearer expired_tok_abc"}}"#,
                    )
                        .into_response()
                } else {
                    sse_ok_response()
                }
            }
            MockMode::AlwaysUnauthorized => (
                StatusCode::UNAUTHORIZED,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"error":{"code":"token_expired","message":"Bearer leaked_secret_tok_999"}}"#,
            )
                .into_response(),
            MockMode::RateLimitedWithSecret => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"error":{"code":"rate_limit_exceeded","message":"secret-refresh-token-do-not-echo"}}"#,
            )
                .into_response(),
            MockMode::Redirect => Response::builder()
                .status(StatusCode::FOUND)
                .header(header::LOCATION, "https://evil.example.com/steal")
                .body(Body::empty())
                .unwrap(),
        };
        response
            .headers_mut()
            .extend(state.quota_headers.lock().unwrap().clone());
        response
    }

    fn sse_ok_response() -> Response {
        let payload = concat!(
            "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Plan step 1.\"}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_mock_1\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Plan step 1.\"}],\"encrypted_content\":\"gAAAAAB_mock_encrypted_1\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello \"}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"world!\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":500,\"input_tokens_details\":{\"cached_tokens\":300},\"output_tokens\":40,\"output_tokens_details\":{\"reasoning_tokens\":15},\"total_tokens\":540}}}\n\n",
            "data: [DONE]\n\n"
        );
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(payload))
            .unwrap()
    }

    async fn spawn_mock_codex(mode: MockMode) -> (String, MockCodexState) {
        let state = MockCodexState {
            mode: Arc::new(Mutex::new(mode)),
            ..Default::default()
        };
        let app = Router::new()
            .route("/backend-api/codex/responses", post(mock_responses_handler))
            .with_state(state.clone());
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        tokio::task::yield_now().await;
        (format!("http://127.0.0.1:{port}/backend-api/codex"), state)
    }

    async fn collect_stream(mut stream: ByteStream) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            out.extend_from_slice(&item.expect("stream chunk ok"));
        }
        out
    }

    fn quota_headers<const N: usize>(raw: [(&'static str, &'static str); N]) -> HeaderMap {
        raw.into_iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn codex_quota_headers_normalize_by_window_duration() {
        let mut headers = quota_headers([
            ("x-codex-primary-window-minutes", "10080"),
            ("x-codex-primary-used-percent", "42.5"),
            ("x-codex-primary-reset-at", "1893456000"),
            ("x-codex-secondary-window-minutes", "300"),
            ("x-codex-secondary-used-percent", "0"),
            ("x-codex-secondary-reset-at", "18446744073709551615"),
        ]);
        let limits = parse_codex_rate_limits(&headers, 1234);
        let window = |used_percent, resets_at| {
            Some(CodexRateLimitWindow {
                used_percent,
                resets_at,
                observed_at_ms: 1234,
            })
        };
        assert_eq!(limits.five_hour, window(0.0, None));
        assert_eq!(limits.weekly, window(42.5, Some(1_893_456_000)));

        for invalid in ["NaN", "inf", "-1", "100.1", "", "oops"] {
            headers.insert(
                "x-codex-primary-used-percent",
                HeaderValue::from_static(invalid),
            );
            let partial = parse_codex_rate_limits(&headers, 1234);
            assert!(partial.weekly.is_none(), "invalid percentage {invalid}");
            assert!(partial.five_hour.is_some());
        }
        headers.insert(
            "x-codex-secondary-window-minutes",
            HeaderValue::from_static("60"),
        );
        headers.insert(
            "x-codex-secondary-used-percent",
            HeaderValue::from_static("100"),
        );
        let unknown = parse_codex_rate_limits(&headers, 1234);
        assert!(unknown.five_hour.is_none() && unknown.weekly.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn captures_only_final_trusted_codex_quota_without_changing_forwarding() {
        let (base_url, mock) = spawn_mock_codex(MockMode::UnauthorizedOnceThenSuccess).await;
        let initial_binding = CodexSignInBinding::new_random();
        let refreshed_binding = CodexSignInBinding::new_random();
        let mut auth = StubCodexAuth::with_tokens("stale_tok", "fresh_tok");
        for (slot, binding) in [
            (&mut auth.initial, initial_binding),
            (&mut auth.refreshed, refreshed_binding),
        ] {
            slot.get_mut()
                .unwrap()
                .as_mut()
                .unwrap()
                .as_mut()
                .unwrap()
                .quota_binding = Some(binding);
        }
        let (sender, mut observations) = tokio::sync::mpsc::channel(1);
        let mut provider = CodexProvider::new(base_url, Arc::new(auth), 30)
            .unwrap()
            .with_quota_publisher(CodexQuotaPublisher::new(sender));
        *mock.quota_headers.lock().unwrap() = quota_headers([
            ("x-codex-primary-window-minutes", "10080"),
            ("x-codex-primary-used-percent", "42.5"),
        ]);
        let forward = |provider: CodexProvider| async move {
            let response = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse"
                        .to_string(),
                    body: Bytes::from_static(
                        br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                    ),
                    content_type: None,
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .unwrap();
            let body = String::from_utf8(collect_stream(response.stream).await).unwrap();
            (response.status, body)
        };

        provider.quota_loopback_fixture = true;
        let (status, body) = forward(provider.clone()).await;
        assert_eq!(status, 200);
        assert!(body.contains("Hello ") && body.contains("world!"));
        let observation = observations.try_recv().unwrap();
        assert_eq!(observation.binding, refreshed_binding);
        assert_eq!(observation.dispatch_seq, 2);
        assert_eq!(observation.limits.weekly.unwrap().used_percent, 42.5);
        assert!(observation.limits.five_hour.is_none());
        assert!(observations.try_recv().is_err());

        *mock.mode.lock().unwrap() = MockMode::RateLimitedWithSecret;
        let (status, body) = forward(provider.clone()).await;
        assert_eq!(status, 429);
        assert!(body.contains("ChatGPT Codex quota limit reached"));
        assert!(!body.contains("secret-refresh-token-do-not-echo"));
        let limited = observations.try_recv().unwrap();
        assert_eq!(limited.dispatch_seq, 3);
        assert_eq!(limited.limits.weekly.unwrap().used_percent, 42.5);

        mock.quota_headers.lock().unwrap().clear();
        assert_eq!(forward(provider.clone()).await.0, 429);
        assert!(
            observations.try_recv().is_err(),
            "bare 429 must not infer exhaustion"
        );

        *mock.quota_headers.lock().unwrap() = quota_headers([
            ("x-codex-primary-window-minutes", "300"),
            ("x-codex-primary-used-percent", "100"),
        ]);
        assert_eq!(forward(provider.clone()).await.0, 429);
        let (status, _) = tokio::time::timeout(Duration::from_secs(1), forward(provider.clone()))
            .await
            .expect("full observation channel must not block model responses");
        assert_eq!(status, 429);
        let captured = observations.try_recv().unwrap();
        assert_eq!(captured.limits.five_hour.unwrap().used_percent, 100.0);
        assert!(observations.try_recv().is_err());

        provider.quota_loopback_fixture = false;
        assert_eq!(forward(provider.clone()).await.0, 429);
        assert!(
            observations.try_recv().is_err(),
            "custom upstream headers are not trusted"
        );
    }

    #[test]
    fn enforces_s3_base_url_and_path_validation() {
        let auth: Arc<dyn CodexAuth> = Arc::new(StubCodexAuth::unauthenticated());
        assert!(
            CodexProvider::new("http://chatgpt.com/backend-api/codex", auth.clone(), 30).is_err()
        );
        assert!(
            CodexProvider::new(
                "https://user:pass@chatgpt.com/backend-api/codex",
                auth.clone(),
                30
            )
            .is_err()
        );
        assert!(
            CodexProvider::new("https://chatgpt.com/backend-api/codex", auth.clone(), 0).is_err()
        );
        assert!(CodexProvider::new("http://127.0.0.1:9999/codex", auth.clone(), 30).is_ok());
        let trusted = CodexProvider::new(format!("{DEFAULT_CODEX_BASE_URL}/"), auth.clone(), 30)
            .expect("trailing slash normalizes to the default backend");
        assert_eq!(trusted.normalized_base_url(), DEFAULT_CODEX_BASE_URL);
        assert!(trusted.default_backend);
        let same_host_other_path =
            CodexProvider::new(format!("{DEFAULT_CODEX_BASE_URL}/other/"), auth.clone(), 30)
                .expect("valid custom Codex backend");
        assert!(!same_host_other_path.default_backend);
        assert!(
            CodexProvider::new(format!(" {DEFAULT_CODEX_BASE_URL}/"), auth.clone(), 30).is_err()
        );
        assert!(
            CodexProvider::new(format!("{DEFAULT_CODEX_BASE_URL}/?other=1"), auth, 30).is_err()
        );

        let (model, streaming) =
            parse_gemini_codex_path("/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse")
                .expect("stream path");
        assert_eq!(model, "gpt-6.2-sol");
        assert!(streaming);

        let (model, streaming) =
            parse_gemini_codex_path("/v1beta/models/gpt-6.2-astra:generateContent")
                .expect("unary path");
        assert_eq!(model, "gpt-6.2-astra");
        assert!(!streaming);

        assert!(parse_gemini_codex_path("/v1beta/models/gpt-6.2-sol:countTokens").is_err());
        assert!(
            parse_gemini_codex_path("/v1beta/models/gemini-4-hydrogen:generateContent").is_err()
        );
        assert!(parse_gemini_codex_path("/v1beta/models/../etc:generateContent").is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn streams_and_aggregates_unary_with_required_codex_headers() {
        let (base_url, mock) = spawn_mock_codex(MockMode::SuccessSse).await;
        let auth = Arc::new(StubCodexAuth::with_tokens("access_tok_1", "access_tok_2"));
        let provider = CodexProvider::new(&base_url, auth, 30).expect("provider");

        // 1. Streaming SSE with explicit conversation_id + systemInstruction
        let req = ForwardRequest {
            path_and_query: "/v1beta/models/gpt-6.2-astra:streamGenerateContent?alt=sse"
                .to_string(),
            body: Bytes::from(
                json!({
                    "systemInstruction": { "parts": [{ "text": "Follow workspace rules." }] },
                    "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
                    "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
                })
                .to_string(),
            ),
            content_type: Some("application/json".to_string()),
            api_key_override: None,
            conversation_id: Some("conv-cache-test-1234".to_string()),
        };
        let resp = provider.forward_gemini(req).await.expect("forward sse");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.content_type.as_deref(), Some("text/event-stream"));
        let raw = String::from_utf8(collect_stream(resp.stream).await).expect("utf8");
        assert!(raw.contains("\"thought\":true"));
        assert!(raw.contains("Plan step 1."));
        assert!(raw.contains("Hello "));
        assert!(raw.contains("world!"));
        assert!(raw.contains("\"cachedContentTokenCount\":300"));
        assert!(raw.contains("\"thoughtsTokenCount\":15"));

        // Verify required Codex headers + session_id + prompt_cache_key + developer SI placement.
        let hdrs = mock.captured_headers.lock().unwrap()[0].clone();
        assert_eq!(
            hdrs.get("authorization").map(String::as_str),
            Some("Bearer access_tok_1")
        );
        assert_eq!(
            hdrs.get("chatgpt-account-id").map(String::as_str),
            Some("acct_test_1234")
        );
        assert_eq!(
            hdrs.get("openai-beta").map(String::as_str),
            Some(CODEX_OPENAI_BETA_HEADER)
        );
        assert_eq!(
            hdrs.get("originator").map(String::as_str),
            Some(CODEX_ORIGINATOR_HEADER)
        );
        assert_eq!(
            hdrs.get("version").map(String::as_str),
            Some(CODEX_CLIENT_VERSION)
        );
        assert_eq!(
            hdrs.get("session_id").map(String::as_str),
            Some("conv-cache-test-1234")
        );
        let body0 = mock.captured_bodies.lock().unwrap()[0].clone();
        assert_eq!(body0["instructions"], crate::DEFAULT_CODEX_INSTRUCTIONS);
        assert_eq!(body0["prompt_cache_key"], "conv-cache-test-1234");
        assert_eq!(body0["input"][0]["role"], "developer");
        assert_eq!(
            body0["input"][0]["content"][0]["text"],
            "Follow workspace rules."
        );
        assert_eq!(body0["input"][1]["role"], "user");

        // 2. Unary :generateContent without conversation_id derives matching fallback session_id & prompt_cache_key.
        let unary_req = ForwardRequest {
            path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
            body: Bytes::from(
                json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }] })
                    .to_string(),
            ),
            content_type: Some("application/json".to_string()),
            api_key_override: None,
            conversation_id: None,
        };
        let unary_resp = provider
            .forward_gemini(unary_req)
            .await
            .expect("forward unary");
        assert_eq!(unary_resp.status, 200);
        assert_eq!(unary_resp.content_type.as_deref(), Some("application/json"));
        let hdrs1 = mock.captured_headers.lock().unwrap()[1].clone();
        let body1 = mock.captured_bodies.lock().unwrap()[1].clone();
        let fallback_key = body1["prompt_cache_key"]
            .as_str()
            .expect("fallback prompt_cache_key");
        assert!(fallback_key.starts_with("agyc-"));
        assert_eq!(
            hdrs1.get("session_id").map(String::as_str),
            Some(fallback_key)
        );
        let unary_bytes = collect_stream(unary_resp.stream).await;
        let unary_json: serde_json::Value =
            serde_json::from_slice(&unary_bytes).expect("valid unary json");
        let sig = unary_json["candidates"][0]["content"]["parts"][0]["thoughtSignature"]
            .as_str()
            .expect("unary thoughtSignature");
        assert!(
            !sig.is_empty()
                && sig
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='),
            "thoughtSignature must be proto3-compatible standard base64, got {sig}"
        );
        assert_eq!(
            unary_json["candidates"][0]["content"]["parts"][0]["text"],
            "Plan step 1."
        );
        assert_eq!(
            unary_json["candidates"][0]["content"]["parts"][0]["thought"],
            true
        );
        assert_eq!(
            unary_json["candidates"][0]["content"]["parts"][1],
            json!({ "text": "Hello world!" })
        );
        assert_eq!(unary_json["candidates"][0]["finishReason"], "STOP");
        assert_eq!(unary_json["usageMetadata"]["promptTokenCount"], 500);
        assert_eq!(unary_json["usageMetadata"]["cachedContentTokenCount"], 300);

        // 3. Turn 2 with THINKING_LEVEL_HIGH + circulated thoughtSignature replays reasoning item.
        let turn2_req = ForwardRequest {
            path_and_query: "/v1beta/models/gpt-6.2-astra:streamGenerateContent?alt=sse"
                .to_string(),
            body: Bytes::from(
                json!({
                    "contents": [
                        { "role": "user", "parts": [{ "text": "hi" }] },
                        {
                            "role": "model",
                            "parts": [
                                { "text": "Plan step 1.", "thought": true, "thoughtSignature": sig },
                                { "text": "Hello world!" }
                            ]
                        },
                        { "role": "user", "parts": [{ "text": "follow up" }] }
                    ],
                    "generationConfig": {
                        "thinkingConfig": { "thinkingLevel": "THINKING_LEVEL_HIGH" }
                    }
                })
                .to_string(),
            ),
            content_type: Some("application/json".to_string()),
            api_key_override: None,
            conversation_id: Some("conv-cache-test-1234".to_string()),
        };
        let turn2_resp = provider
            .forward_gemini(turn2_req)
            .await
            .expect("forward turn 2");
        assert_eq!(turn2_resp.status, 200);
        let _ = collect_stream(turn2_resp.stream).await;
        let body2 = mock.captured_bodies.lock().unwrap()[2].clone();
        assert_eq!(
            body2["reasoning"],
            json!({ "effort": "high", "summary": "auto" })
        );
        assert_eq!(body2["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body2["input"][1]["type"], "reasoning");
        assert_eq!(body2["input"][1]["id"], "rs_mock_1");
        assert_eq!(
            body2["input"][1]["encrypted_content"],
            "gAAAAAB_mock_encrypted_1"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retries_401_exactly_once_with_forced_refresh_and_sanitizes_persistent_errors() {
        // Case A: 401 once -> forced refresh -> succeeds on 2nd attempt.
        let (base_url, mock) = spawn_mock_codex(MockMode::UnauthorizedOnceThenSuccess).await;
        let auth = Arc::new(StubCodexAuth::with_tokens("stale_tok", "fresh_tok"));
        let provider = CodexProvider::new(&base_url, auth.clone(), 30).expect("provider");
        let req = ForwardRequest {
            path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
            body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        };
        let resp = provider.forward_gemini(req).await.expect("retry succeeds");
        assert_eq!(resp.status, 200);
        assert_eq!(mock.calls.load(Ordering::SeqCst), 2);
        assert_eq!(auth.force_refresh_calls.load(Ordering::SeqCst), 1);
        let hdrs = mock.captured_headers.lock().unwrap().clone();
        assert_eq!(
            hdrs[0].get("authorization").map(String::as_str),
            Some("Bearer stale_tok")
        );
        assert_eq!(
            hdrs[1].get("authorization").map(String::as_str),
            Some("Bearer fresh_tok")
        );

        // Case B: Persistent 401 stops after 1 retry (2 total calls) and returns sanitized 401.
        let (base_url_b, mock_b) = spawn_mock_codex(MockMode::AlwaysUnauthorized).await;
        let auth_b = Arc::new(StubCodexAuth::with_tokens("stale_b", "still_bad_b"));
        let provider_b = CodexProvider::new(&base_url_b, auth_b.clone(), 30).expect("provider b");
        let resp_b = provider_b
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
                body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("persistent 401 sanitized");
        assert_eq!(resp_b.status, 401);
        assert_eq!(mock_b.calls.load(Ordering::SeqCst), 2);
        assert_eq!(auth_b.force_refresh_calls.load(Ordering::SeqCst), 1);
        let body_b = String::from_utf8(collect_stream(resp_b.stream).await).unwrap();
        assert!(body_b.contains("OpenAI Codex session expired"));
        assert!(!body_b.contains("leaked_secret_tok_999"));

        // Case C: 429 returns sanitized quota error without leaking body secrets.
        let (base_url_c, _) = spawn_mock_codex(MockMode::RateLimitedWithSecret).await;
        let auth_c = Arc::new(StubCodexAuth::with_tokens("tok_c", "tok_c2"));
        let provider_c = CodexProvider::new(&base_url_c, auth_c, 30).expect("provider c");
        let resp_c = provider_c
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse"
                    .to_string(),
                body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("429 sanitized");
        assert_eq!(resp_c.status, 429);
        let body_c = String::from_utf8(collect_stream(resp_c.stream).await).unwrap();
        assert!(body_c.contains("ChatGPT Codex quota limit reached"));
        assert!(!body_c.contains("secret-refresh-token-do-not-echo"));

        // Case D: Unauthenticated returns NotAuthenticated.
        let provider_unauth =
            CodexProvider::new(&base_url_c, Arc::new(StubCodexAuth::unauthenticated()), 30)
                .expect("unauth provider");
        let err = provider_unauth
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
                body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err("unauth fails");
        assert!(matches!(err, ProviderError::NotAuthenticated(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn health_check_list_models_and_no_redirect_policy() {
        let (base_url, mock) = spawn_mock_codex(MockMode::UnauthorizedOnceThenSuccess).await;
        let auth = Arc::new(StubCodexAuth::with_tokens("stale", "fresh"));
        let provider = CodexProvider::new(&base_url, auth.clone(), 30).expect("provider");
        provider
            .health_check()
            .await
            .expect("health_check succeeds after 401 refresh");
        assert_eq!(auth.force_refresh_calls.load(Ordering::SeqCst), 1);
        assert!(
            !mock.captured_headers.lock().unwrap()[0].contains_key("session_id"),
            "health_check probe must not send session_id"
        );
        assert!(
            mock.captured_bodies.lock().unwrap()[0]
                .get("prompt_cache_key")
                .is_none(),
            "health_check probe must not send prompt_cache_key"
        );

        let models = provider.list_models(None).await.expect("list_models");
        assert_eq!(models.models.len(), CURATED_CODEX_MODELS.len());
        assert_eq!(models.models[0].name, "models/gpt-6.2-astra");

        // Redirects must not be followed (S3 Policy::none()).
        let (redir_url, redir_mock) = spawn_mock_codex(MockMode::Redirect).await;
        let redir_provider = CodexProvider::new(
            &redir_url,
            Arc::new(StubCodexAuth::with_tokens("tok", "tok2")),
            30,
        )
        .expect("redir provider");
        let err = redir_provider
            .health_check()
            .await
            .expect_err("302 must fail health check without following");
        assert!(matches!(err, ProviderError::Upstream(_)));
        assert_eq!(redir_mock.calls.load(Ordering::SeqCst), 1);
    }

    #[derive(Clone, Default)]
    struct CapturingWarnSubscriber {
        events: Arc<Mutex<Vec<String>>>,
    }

    #[derive(Default)]
    struct FieldCollector(Vec<String>);

    impl tracing::field::Visit for FieldCollector {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
            self.0.push(format!("{}={value:?}", field.name()));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push(format!("{}={value}", field.name()));
        }
    }

    impl tracing::Subscriber for CapturingWarnSubscriber {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() <= tracing::Level::WARN {
                let mut collector = FieldCollector::default();
                event.record(&mut collector);
                self.events.lock().unwrap().push(collector.0.join(" "));
            }
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[test]
    fn logs_sanitized_codex_upstream_warnings_without_leaking_secrets() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current_thread runtime");

        let sub = CapturingWarnSubscriber::default();
        let captured = Arc::clone(&sub.events);
        // Keep callsite interest sensitive to the current dispatcher when another test
        // reaches a warning callsite first on a thread without the capture subscriber.
        let _parallel_dispatch =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

        tracing::subscriber::with_default(sub, || {
            rt.block_on(async {
                // 1. Non-2xx HTTP response logs sanitized status + error_code without secret message.
                let (base_url, _) = spawn_mock_codex(MockMode::RateLimitedWithSecret).await;
                let auth = Arc::new(StubCodexAuth::with_tokens("tok_warn_1", "tok_warn_2"));
                let provider = CodexProvider::new(&base_url, auth, 30).expect("provider");
                let resp = provider
                    .forward_gemini(ForwardRequest {
                        path_and_query: "/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse"
                            .to_string(),
                        body: Bytes::from(
                            r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                        ),
                        content_type: None,
                        api_key_override: None,
                        conversation_id: None,
                    })
                    .await
                    .expect("429 response");
                assert_eq!(resp.status, 429);
                let _ = collect_stream(resp.stream).await;

                // 2. SSE response.failed logs event_type + mapped_status + error_code without secret message.
                let mut tr = CodexSseTranslator::new();
                let frames = tr
                    .push_chunk(
                        b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"insufficient_quota\",\"type\":\"quota_error\",\"message\":\"Bearer eyJSECRET_PAYLOAD_SHOULD_NOT_LOG\"}}}\n\n",
                    )
                    .expect("sse error translates");
                assert_eq!(frames.len(), 1);

                // 3. CodexSseByteStream::poll_next logs sanitized stream error on malformed SSE JSON.
                let mut bad_stream = CodexSseByteStream::new(Box::pin(futures_util::stream::once(
                    async { Ok(Bytes::from_static(b"data: {not-valid-json\n\n")) },
                )));
                let stream_item = bad_stream.next().await;
                assert!(matches!(stream_item, Some(Err(ProviderError::Upstream(_)))));
            });
        });

        let logged = captured.lock().unwrap();
        assert!(
            logged.iter().any(|line| {
                line.contains("upstream_status=429")
                    && line.contains("mapped_status=429")
                    && line.contains("error_code=rate_limit_exceeded")
            }),
            "expected sanitized non-2xx warn log, got: {logged:?}"
        );
        assert!(
            logged.iter().any(|line| {
                line.contains("event_type=response.failed")
                    && line.contains("mapped_status=429")
                    && line.contains("error_code=insufficient_quota")
                    && line.contains("error_type=quota_error")
            }),
            "expected sanitized SSE error warn log, got: {logged:?}"
        );
        assert!(
            logged
                .iter()
                .any(|line| { line.contains("error=") && line.contains("malformed JSON") }),
            "expected CodexSseByteStream error warn log, got: {logged:?}"
        );
        let joined = logged.join("\n");
        assert!(!joined.contains("secret-refresh-token-do-not-echo"));
        assert!(!joined.contains("eyJSECRET_PAYLOAD_SHOULD_NOT_LOG"));
        assert!(!joined.contains("Bearer"));
    }
}
