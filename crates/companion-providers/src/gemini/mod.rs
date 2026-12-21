use std::borrow::Cow;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ::url::Url;
use bytes::Bytes;
use companion_core::{ApiKey, GeminiConfig, WakeDetector, is_printable_ascii_with_space};
use futures_util::{Stream, TryStreamExt, stream};
use http::header::{self, HeaderName};

pub mod dialect;
pub mod reasoning;
pub mod request;
pub mod response;
pub mod sse;
pub(crate) mod url;

#[cfg(test)]
mod tests;

pub use dialect::{AiStudioDialect, GeminiDialect, ResolvedGeminiModel};
pub use reasoning::{
    AISTUDIO_THOUGHT_SIGNATURE_PREFIX, SKIP_THOUGHT_SIGNATURE_VALIDATOR,
    decode_aistudio_thought_signature, encode_aistudio_thought_signature,
    normalize_thinking_config, supports_xhigh_thinking,
};
pub use request::MAX_GEMINI_REQUEST_BYTES;
pub use sse::{
    GEMINI_SSE_USAGE_SPLIT_THRESHOLD_BYTES, GeminiSseTranslator, MAX_GEMINI_SSE_PARSE_BYTES,
};

use self::request::normalize_gemini_request_body;
use self::response::rewrite_gemini_unary_or_array_body;
use self::sse::GeminiSseByteStream;
use self::url::{
    EnvKeySource, build_models_list_url, build_target_url, is_loopback_url, normalize_base_url,
    resolve_content_type_header, validate_model_path_rest,
};
use crate::http_client::{
    OUTBOUND_MAX_CONNECT_TIMEOUT, OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE,
    OUTBOUND_USER_AGENT, PRECOMMIT_CONNECT_RETRY_DELAY, RotatingHttpClient,
    format_sanitized_reqwest_error, send_with_connect_retry, validate_retry_after_header,
};
use crate::responses::PreparedRequestAuth;
use crate::translate_common::DEFAULT_MAX_UNARY_RESPONSE_BYTES;
use crate::{
    BoxFuture, ByteStream, ForwardRequest, ForwardResponse, GeminiModelList, ProviderAdapter,
    ProviderError, filter_and_order_models,
};

pub const GEMINI_API_KEY_ENV_VAR: &str = "GEMINI_API_KEY";

pub(super) const GEMINI_API_KEY_HEADER: HeaderName = HeaderName::from_static("x-goog-api-key");
const HEALTH_CHECK_TIMEOUT_SECS: u64 = 10;
const HEALTH_CHECK_ERROR_BODY_LIMIT: usize = 8 * 1024;
const LIST_MODELS_TIMEOUT_SECS: u64 = 10;
const LIST_MODELS_BODY_LIMIT: usize = 4 * 1024 * 1024;
const KNOWN_GEMINI_REST_ACTIONS: &[&str] = &[
    "generateContent",
    "streamGenerateContent",
    "countTokens",
    "embedContent",
    "batchEmbedContents",
    "asyncBatchEmbedContent",
    "predict",
    "predictLongRunning",
];
const KNOWN_GEMINI_ERROR_CODES: &[&str] = &[
    "API_KEY_INVALID",
    "API_KEY_HTTP_REFERRER_BLOCKED",
    "API_KEY_SERVICE_BLOCKED",
    "INVALID_ARGUMENT",
    "UNAUTHENTICATED",
    "PERMISSION_DENIED",
    "NOT_FOUND",
    "RESOURCE_EXHAUSTED",
    "FAILED_PRECONDITION",
    "INTERNAL",
    "UNAVAILABLE",
    "DEADLINE_EXCEEDED",
];

/// Generic Gemini REST [`ProviderAdapter`] parameterized by a [`GeminiDialect`].
#[derive(Clone)]
pub struct GeminiAdapter<D: GeminiDialect> {
    client: RotatingHttpClient,
    base_url: Url,
    normalized_base_url: String,
    normalized_base_path: String,
    dialect: D,
    timeout: Duration,
    #[cfg(test)]
    connect_retry_delay: Duration,
}

/// Google AI Studio provider adapter (`GeminiAdapter<AiStudioDialect>`).
pub type GeminiProvider = GeminiAdapter<AiStudioDialect>;

impl<D: GeminiDialect + fmt::Debug> fmt::Debug for GeminiAdapter<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeminiAdapter")
            .field("provider", &self.dialect.provider_name())
            .field("base_url", &self.normalized_base_url)
            .field("dialect", &self.dialect)
            .field("timeout_secs", &self.timeout.as_secs())
            .finish_non_exhaustive()
    }
}

impl<D: GeminiDialect> GeminiAdapter<D> {
    /// Constructs a validated `GeminiAdapter` using S3 upstream URL enforcement, S4
    /// zero-compression `reqwest`, optional HTTP/2 ALPN keepalive from `dialect`, and a shared
    /// [`WakeDetector`] for post-wake pool rotation.
    pub fn with_dialect(
        raw_base_url: &str,
        dialect: D,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        if timeout.is_zero() {
            return Err(ProviderError::InvalidConfig(
                "timeout must be greater than 0".to_string(),
            ));
        }

        let (base_url, normalized_base_url, normalized_base_path) =
            normalize_base_url(raw_base_url)?;

        let connect_timeout = timeout.min(OUTBOUND_MAX_CONNECT_TIMEOUT);
        let is_loopback = is_loopback_url(&base_url);
        let h2_keep_alive = dialect.http2_keep_alive();
        let provider_display = dialect.provider_display_name();

        let client = RotatingHttpClient::new(wake_detector, move || {
            let mut builder = reqwest::Client::builder()
                .read_timeout(timeout)
                .connect_timeout(connect_timeout)
                .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT)
                .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(OUTBOUND_USER_AGENT);

            if let Some((interval, keepalive_timeout)) = h2_keep_alive {
                builder = builder
                    .http2_keep_alive_interval(interval)
                    .http2_keep_alive_timeout(keepalive_timeout)
                    .http2_keep_alive_while_idle(true);
            }

            // Bypass ambient HTTP_PROXY/HTTPS_PROXY strictly for loopback upstreams so local
            // providers and tests are not hijacked while remote HTTPS still honors proxy settings.
            if is_loopback {
                builder = builder.no_proxy();
            }

            builder.build()
        })
        .map_err(|err| {
            ProviderError::InvalidConfig(format!(
                "failed to initialize {provider_display} HTTP client: {}",
                format_sanitized_reqwest_error(&err.without_url())
            ))
        })?;

        Ok(Self {
            client,
            base_url,
            normalized_base_url,
            normalized_base_path,
            dialect,
            timeout,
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

    pub fn normalized_base_url(&self) -> &str {
        &self.normalized_base_url
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn dialect(&self) -> &D {
        &self.dialect
    }

    pub fn dialect_mut(&mut self) -> &mut D {
        &mut self.dialect
    }

    pub fn client(&self) -> &RotatingHttpClient {
        &self.client
    }

    pub(crate) fn build_target_url(&self, path_and_query: &str) -> Result<Url, ProviderError> {
        build_target_url(
            &self.base_url,
            &self.normalized_base_url,
            &self.normalized_base_path,
            path_and_query,
        )
    }
}

impl GeminiAdapter<AiStudioDialect> {
    /// Constructs a validated `GeminiProvider` from `companion_core::GeminiConfig`
    /// and an optional validated `ApiKey` loaded from `AuthStore`.
    pub fn from_config(
        config: &GeminiConfig,
        api_key: Option<&ApiKey>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_with_wake_detector(config, api_key, Arc::new(WakeDetector::new()))
    }

    /// Constructs a validated `GeminiProvider` sharing an injected [`WakeDetector`] for
    /// post-wake HTTP pool rotation without constructing a throwaway client.
    pub fn from_config_with_wake_detector(
        config: &GeminiConfig,
        api_key: Option<&ApiKey>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        Self::build_with_wake_detector(
            config.base_url.clone(),
            api_key.map(|k| k.expose().to_string()),
            Duration::from_secs(config.timeout_secs),
            EnvKeySource::ProcessEnv,
            wake_detector,
        )
    }

    /// Constructs a validated `GeminiProvider` from `companion_core::GeminiConfig`
    /// and an optional validated `ApiKey` using an explicit request timeout `Duration` (`!timeout.is_zero()`).
    pub fn from_config_with_timeout(
        config: &GeminiConfig,
        api_key: Option<&ApiKey>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::new_with_timeout(
            config.base_url.as_str(),
            api_key.map(|k| k.expose().to_string()),
            timeout,
        )
    }

    /// Constructs a validated `GeminiProvider` from explicit parameters (`timeout_secs > 0`).
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        timeout_secs: u64,
    ) -> Result<Self, ProviderError> {
        Self::new_with_timeout(base_url, api_key, Duration::from_secs(timeout_secs))
    }

    /// Constructs a validated `GeminiProvider` from explicit parameters (`!timeout.is_zero()`).
    pub fn new_with_timeout(
        base_url: impl Into<String>,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::build(base_url.into(), api_key, timeout, EnvKeySource::ProcessEnv)
    }

    /// Controls whether `GEMINI_API_KEY` env fallback is consulted when neither
    /// `api_key_override` nor configured `api_key` is set (default: `true`).
    pub fn with_env_fallback(mut self, enabled: bool) -> Self {
        self.dialect = self.dialect.with_env_fallback(enabled);
        self
    }

    pub fn api_key_hint(&self) -> Option<String> {
        self.dialect.api_key_hint()
    }

    #[cfg(test)]
    pub(crate) fn with_env_api_key(
        config: &GeminiConfig,
        api_key: Option<&ApiKey>,
        env_key: Option<&str>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            config.base_url.clone(),
            api_key.map(|k| k.expose().to_string()),
            Duration::from_secs(config.timeout_secs),
            EnvKeySource::Fixed(env_key.map(str::to_owned)),
        )
    }

    fn build(
        raw_base_url: String,
        api_key: Option<String>,
        timeout: Duration,
        env_key_source: EnvKeySource,
    ) -> Result<Self, ProviderError> {
        Self::build_with_wake_detector(
            raw_base_url,
            api_key,
            timeout,
            env_key_source,
            Arc::new(WakeDetector::new()),
        )
    }

    fn build_with_wake_detector(
        raw_base_url: String,
        api_key: Option<String>,
        timeout: Duration,
        env_key_source: EnvKeySource,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let mut dialect = AiStudioDialect::new(api_key)?;
        match env_key_source {
            EnvKeySource::ProcessEnv => dialect = dialect.with_env_fallback(true),
            EnvKeySource::Disabled => dialect = dialect.with_env_fallback(false),
            #[cfg(test)]
            EnvKeySource::Fixed(v) => dialect = dialect.with_env_key_source(EnvKeySource::Fixed(v)),
        }
        Self::with_dialect(&raw_base_url, dialect, timeout, wake_detector)
    }
}

impl<D: GeminiDialect + 'static> ProviderAdapter for GeminiAdapter<D> {
    fn name(&self) -> &'static str {
        self.dialect.provider_name()
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        Box::pin(async move {
            let (rewritten_path, resolved, is_streaming_endpoint, is_generation_action) =
                rewrite_canonical_gemini_path(&self.dialect, &req.path_and_query)?;
            let target_url = self.build_target_url(&rewritten_path)?;
            let PreparedRequestAuth {
                headers: auth_headers,
                context: _,
            } = self
                .dialect
                .prepare_auth(req.api_key_override.as_deref())
                .await?;
            let content_type_header = resolve_content_type_header(req.content_type.as_deref())?;

            let thought_signature_prefix = self.dialect.thought_signature_prefix();
            let supports_xhigh = self
                .dialect
                .supports_xhigh_thinking(&resolved.upstream_model);
            let body = normalize_gemini_request_body(
                &req.body,
                &resolved,
                thought_signature_prefix,
                supports_xhigh,
                is_generation_action,
            )?;

            let model = extract_safe_gemini_model(target_url.path());

            tracing::debug!(
                provider = self.dialect.provider_name(),
                base_url = %self.normalized_base_url,
                path = %target_url.path(),
                is_streaming_endpoint,
                is_generation_action,
                body_len = body.len(),
                "forwarding Gemini request"
            );

            let wake_epoch = self.client.wake_detector().check_and_advance();
            #[cfg(feature = "dev-debug")]
            if crate::dev_debug::is_recording() {
                let ct_str = content_type_header.to_str().unwrap_or("application/json");
                let mut req_headers: Vec<(&str, &str)> = Vec::with_capacity(auth_headers.len() + 1);
                for (name, value) in &auth_headers {
                    req_headers.push((name.as_str(), value.to_str().unwrap_or("<redacted>")));
                }
                req_headers.push(("content-type", ct_str));
                crate::dev_debug::record_upstream_request(
                    self.dialect.provider_name(),
                    "POST",
                    target_url.as_str(),
                    req_headers,
                    &body,
                    Some(ct_str),
                );
            }

            let response = send_with_connect_retry(
                || {
                    let mut builder = self
                        .client
                        .client()
                        .post(target_url.clone())
                        .header(header::CONTENT_TYPE, content_type_header.clone())
                        .body(body.clone());
                    for (name, value) in &auth_headers {
                        builder = builder.header(name, value.clone());
                    }
                    builder
                },
                self.dialect.provider_name(),
                &model,
                wake_epoch,
                self.connect_retry_delay(),
                self.timeout,
            )
            .await
            .map_err(|err| {
                let sanitized = sanitize_reqwest_error(err.error);
                #[cfg(feature = "dev-debug")]
                crate::dev_debug::record_upstream_error(&sanitized.to_string());
                sanitized
            })?;

            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let retry_after = validate_retry_after_header(
                response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()),
            );

            if !response.status().is_success() {
                #[cfg(feature = "dev-debug")]
                let debug_resp_headers =
                    crate::dev_debug::is_recording().then(|| response.headers().clone());
                let raw_stream = response.bytes_stream().map_err(sanitize_reqwest_error);
                #[cfg(feature = "dev-debug")]
                let stream: ByteStream = match debug_resp_headers {
                    Some(ref resp_headers) => {
                        crate::dev_debug::tee_upstream_stream(status, resp_headers, raw_stream)
                    }
                    None => Box::pin(raw_stream),
                };
                #[cfg(not(feature = "dev-debug"))]
                let stream: ByteStream = Box::pin(raw_stream);

                return Ok(ForwardResponse {
                    status,
                    content_type,
                    retry_after,
                    stream,
                    extra_usage: None,
                });
            }

            if is_sse_response(content_type.as_deref(), &rewritten_path) {
                #[cfg(feature = "dev-debug")]
                let debug_resp_headers =
                    crate::dev_debug::is_recording().then(|| response.headers().clone());
                #[cfg(feature = "dev-debug")]
                let raw_stream: Pin<
                    Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>,
                > = match debug_resp_headers {
                    Some(ref resp_headers) => crate::dev_debug::tee_upstream_stream(
                        status,
                        resp_headers,
                        response.bytes_stream(),
                    ),
                    None => Box::pin(response.bytes_stream()),
                };
                #[cfg(not(feature = "dev-debug"))]
                let raw_stream: Pin<
                    Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>,
                > = Box::pin(response.bytes_stream());

                let translator = GeminiSseTranslator::new(thought_signature_prefix);
                let stream: ByteStream = Box::pin(GeminiSseByteStream::new(raw_stream, translator));
                return Ok(ForwardResponse {
                    status,
                    content_type,
                    retry_after,
                    stream,
                    extra_usage: None,
                });
            }

            #[cfg(feature = "dev-debug")]
            let debug_resp_headers =
                crate::dev_debug::is_recording().then(|| response.headers().clone());
            let raw_body = match read_bounded_body_strict(
                response,
                DEFAULT_MAX_UNARY_RESPONSE_BYTES,
                "upstream Gemini response exceeded size limit",
            )
            .await
            {
                Ok(body) => body,
                Err(err) => {
                    #[cfg(feature = "dev-debug")]
                    crate::dev_debug::record_upstream_error(&err.to_string());
                    return Err(err);
                }
            };
            #[cfg(feature = "dev-debug")]
            if let Some(ref resp_headers) = debug_resp_headers {
                crate::dev_debug::record_upstream_response(
                    status,
                    crate::dev_debug::header_map_pairs(resp_headers),
                    &raw_body,
                    content_type.as_deref(),
                );
            }

            let rewritten =
                rewrite_gemini_unary_or_array_body(Bytes::from(raw_body), thought_signature_prefix);
            let stream: ByteStream = Box::pin(stream::once(async move { Ok(rewritten) }));
            Ok(ForwardResponse {
                status,
                content_type,
                retry_after,
                stream,
                extra_usage: None,
            })
        })
    }

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async move {
            let PreparedRequestAuth {
                headers: auth_headers,
                context: _,
            } = self.dialect.prepare_auth(None).await?;
            let target_url = build_models_list_url(
                &self.base_url,
                &self.normalized_base_url,
                &self.normalized_base_path,
                1,
            )?;

            tracing::debug!(
                base_url = %self.normalized_base_url,
                "running Gemini upstream health check"
            );

            let timeout = self
                .timeout
                .min(Duration::from_secs(HEALTH_CHECK_TIMEOUT_SECS));
            let mut builder = self.client.client().get(target_url).timeout(timeout);
            for (name, value) in auth_headers {
                builder = builder.header(name, value);
            }
            let response = builder.send().await.map_err(sanitize_reqwest_error)?;

            if response.status().is_success() {
                return Ok(());
            }

            let code = response.status().as_u16();
            let body = read_bounded_body(response, HEALTH_CHECK_ERROR_BODY_LIMIT).await;
            if let Some(known) = extract_known_gemini_error_code(&body) {
                Err(ProviderError::Upstream(format!(
                    "upstream health check failed with HTTP {code} ({known})"
                )))
            } else {
                Err(ProviderError::Upstream(format!(
                    "upstream health check failed with HTTP {code}"
                )))
            }
        })
    }

    fn list_models(
        &self,
        api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        Box::pin(async move {
            let PreparedRequestAuth {
                headers: auth_headers,
                context: _,
            } = self
                .dialect
                .prepare_auth(api_key_override.as_deref())
                .await?;
            let target_url = build_models_list_url(
                &self.base_url,
                &self.normalized_base_url,
                &self.normalized_base_path,
                1000,
            )?;

            tracing::debug!(
                base_url = %self.normalized_base_url,
                "fetching upstream Gemini model catalog"
            );

            let timeout = self
                .timeout
                .min(Duration::from_secs(LIST_MODELS_TIMEOUT_SECS));
            let mut builder = self.client.client().get(target_url).timeout(timeout);
            for (name, value) in auth_headers {
                builder = builder.header(name, value);
            }
            let response = builder.send().await.map_err(sanitize_reqwest_error)?;

            if !response.status().is_success() {
                let code = response.status().as_u16();
                return Err(ProviderError::Upstream(format!(
                    "upstream model discovery failed with HTTP {code}"
                )));
            }

            let body = read_bounded_body_strict(
                response,
                LIST_MODELS_BODY_LIMIT,
                "upstream model discovery response exceeded size limit",
            )
            .await?;
            let parsed: GeminiModelList = serde_json::from_slice(&body).map_err(|_| {
                ProviderError::Upstream(
                    "upstream model discovery returned invalid JSON".to_string(),
                )
            })?;

            Ok(filter_and_order_models(parsed.models, None))
        })
    }
}

fn rewrite_canonical_gemini_path<'a, D: GeminiDialect>(
    dialect: &D,
    path_and_query: &'a str,
) -> Result<(Cow<'a, str>, ResolvedGeminiModel, bool, bool), ProviderError> {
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
    let (raw_path, query_suffix) = match path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path_and_query, None),
    };
    let Some(rest) = raw_path.strip_prefix("/v1beta/models/") else {
        return Err(ProviderError::InvalidPath(
            "request path must start with '/v1beta/models/'".to_string(),
        ));
    };
    validate_model_path_rest(raw_path, rest)?;

    let target = rest.strip_prefix("models/").unwrap_or(rest);
    if target.starts_with("codex--")
        || target.starts_with("ollama--")
        || target.starts_with("olocal--")
        || target.starts_with("or--")
        || target.starts_with("ocgo--")
    {
        return Err(ProviderError::InvalidPath(
            "unsupported or invalid Gemini model".to_string(),
        ));
    }

    if target.starts_with("gemini--") {
        let Some((raw_slug, action)) = target.rsplit_once(':') else {
            return Err(ProviderError::InvalidPath(
                "request path must include an action".to_string(),
            ));
        };
        let resolved = dialect.resolve_model(raw_slug)?;
        let rewritten = match query_suffix {
            Some(q) => format!("/v1beta/models/{}:{action}?{q}", resolved.upstream_model),
            None => format!("/v1beta/models/{}:{action}", resolved.upstream_model),
        };
        let is_streaming_endpoint = action == "streamGenerateContent";
        let is_generation_action = matches!(action, "generateContent" | "streamGenerateContent");
        return Ok((
            Cow::Owned(rewritten),
            resolved,
            is_streaming_endpoint,
            is_generation_action,
        ));
    }

    let (model_part, action_opt) = match target.rsplit_once(':') {
        Some((model, action)) if KNOWN_GEMINI_REST_ACTIONS.contains(&action) => {
            (model, Some(action))
        }
        _ => (target, None),
    };
    let resolved = dialect.resolve_model(model_part)?;
    let is_streaming_endpoint = action_opt == Some("streamGenerateContent");
    let is_generation_action = matches!(
        action_opt,
        Some("generateContent" | "streamGenerateContent") | None
    );
    Ok((
        Cow::Borrowed(path_and_query),
        resolved,
        is_streaming_endpoint,
        is_generation_action,
    ))
}

fn is_sse_response(content_type: Option<&str>, path_and_query: &str) -> bool {
    let essence = content_type.and_then(|ct| {
        if !is_printable_ascii_with_space(ct.as_bytes()) {
            return None;
        }
        let media = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim_matches(|c| c == ' ' || c == '\t');
        (!media.is_empty()).then_some(media)
    });

    match essence {
        Some(mt) => mt.eq_ignore_ascii_case("text/event-stream"),
        None => has_alt_sse(path_and_query),
    }
}

fn has_alt_sse(path_and_query: &str) -> bool {
    let Some((_, query)) = path_and_query.split_once('?') else {
        return false;
    };
    query.split('&').any(|pair| {
        pair.split_once('=')
            .is_some_and(|(k, v)| k.eq_ignore_ascii_case("alt") && v.eq_ignore_ascii_case("sse"))
    })
}

fn extract_safe_gemini_model(path: &str) -> String {
    const PREFIX: &str = "/v1beta/models/";
    let Some((_, tail)) = path.split_once(PREFIX) else {
        return "unknown".to_string();
    };
    let target = tail.strip_prefix("models/").unwrap_or(tail);
    let model = target.split_once(':').map_or(target, |(m, _)| m);
    if model.is_empty()
        || model.len() > 128
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return "unknown".to_string();
    }
    model.to_string()
}

pub(super) fn sanitize_reqwest_error(err: reqwest::Error) -> ProviderError {
    let sanitized = err.without_url();
    if sanitized.is_timeout() {
        ProviderError::Upstream("upstream request timed out".to_string())
    } else if sanitized.is_connect() {
        ProviderError::Upstream("failed to connect to upstream".to_string())
    } else {
        ProviderError::Upstream(format!(
            "upstream transport error: {}",
            format_sanitized_reqwest_error(&sanitized)
        ))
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

async fn read_bounded_body_strict(
    mut response: reqwest::Response,
    max_bytes: usize,
    limit_error_msg: &'static str,
) -> Result<Vec<u8>, ProviderError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(sanitize_reqwest_error)? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ProviderError::Upstream(limit_error_msg.to_string()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn match_known_gemini_error_code(candidate: &str) -> Option<&'static str> {
    KNOWN_GEMINI_ERROR_CODES
        .iter()
        .copied()
        .find(|&known| known == candidate)
}

fn extract_known_gemini_error_code(body: &[u8]) -> Option<&'static str> {
    let json: serde_json::Value = serde_json::from_slice(body).ok()?;
    let error_obj = json.get("error")?;
    if let Some(details) = error_obj
        .get("details")
        .and_then(serde_json::Value::as_array)
    {
        for detail in details {
            if let Some(reason) = detail.get("reason").and_then(serde_json::Value::as_str)
                && let Some(known) = match_known_gemini_error_code(reason)
            {
                return Some(known);
            }
        }
    }
    error_obj
        .get("status")
        .and_then(serde_json::Value::as_str)
        .and_then(match_known_gemini_error_code)
}
