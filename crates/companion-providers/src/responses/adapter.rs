use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use companion_core::{CoreError, WakeDetector, validate_upstream_url, validate_url_path};
use futures_util::StreamExt;
use http::header::{self, HeaderName, HeaderValue};
use serde_json::Value;
use url::{Origin, Url};

use super::dialect::{PreparedRequestAuth, ResponsesDialect};
use super::request::translate_gemini_to_responses_request;
use super::response::{
    UnaryGeminiAggregator, extract_safe_responses_error_fields,
    sanitize_responses_error_json_with_messages, translate_responses_unary_json,
};
use super::sse::{ResponsesSseByteStream, ResponsesSseTranslator};
use crate::gemini::url::is_loopback_url;
use crate::http_client::{
    OUTBOUND_MAX_CONNECT_TIMEOUT, OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE,
    OUTBOUND_USER_AGENT, PRECOMMIT_CONNECT_RETRY_DELAY, RotatingHttpClient, attach_retry_info,
    current_epoch_ms, format_sanitized_reqwest_error, parse_retry_after_ms,
    send_with_connect_retry, validate_retry_after_header,
};
use crate::tool_args::ToolSchemas;
use crate::translate_common::DEFAULT_MAX_UNARY_RESPONSE_BYTES;
use crate::{
    BoxFuture, ByteStream, ForwardRequest, ForwardResponse, ProviderAdapter, ProviderError,
};

const GEMINI_MODELS_PREFIX: &str = "/v1beta/models/";
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Reusable OpenAI Responses API [`ProviderAdapter`] parameterized by a [`ResponsesDialect`].
#[derive(Clone)]
pub struct ResponsesAdapter<D: ResponsesDialect> {
    client: RotatingHttpClient,
    base_url: Url,
    normalized_base_url: String,
    normalized_base_path: String,
    responses_url: Url,
    dialect: D,
    timeout: Duration,
    #[cfg(test)]
    connect_retry_delay: Duration,
}

impl<D: ResponsesDialect> fmt::Debug for ResponsesAdapter<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponsesAdapter")
            .field("provider", &self.dialect.provider_name())
            .field("base_url", &self.normalized_base_url)
            .field("timeout_secs", &self.timeout.as_secs())
            .finish_non_exhaustive()
    }
}

impl<D: ResponsesDialect> ResponsesAdapter<D> {
    /// Constructs a validated `ResponsesAdapter` using S3 upstream URL enforcement, S4
    /// zero-compression `reqwest`, and a shared [`WakeDetector`] for post-wake pool rotation.
    pub fn new(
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

        let provider_display = dialect.provider_display_name();
        let responses_path = dialect.responses_path();
        if responses_path.is_empty()
            || !responses_path.starts_with('/')
            || responses_path.ends_with('/')
        {
            return Err(ProviderError::InvalidConfig(format!(
                "{provider_display} responses_path must be non-empty, start with '/', and not end with '/'"
            )));
        }

        let (base_url, normalized_base_url, normalized_base_path) =
            normalize_responses_base_url(raw_base_url, responses_path, provider_display)?;
        let responses_url = build_endpoint_url(
            &base_url,
            &normalized_base_url,
            &normalized_base_path,
            responses_path,
            provider_display,
        )?;

        let connect_timeout = timeout.min(OUTBOUND_MAX_CONNECT_TIMEOUT);
        let is_loopback = is_loopback_url(&base_url);
        let h2_keep_alive = dialect.http2_keep_alive();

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

            // Bypass ambient HTTP_PROXY/HTTPS_PROXY strictly on loopback upstreams (S3).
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
            responses_url,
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

    pub fn client(&self) -> &RotatingHttpClient {
        &self.client
    }

    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub fn normalized_base_url(&self) -> &str {
        &self.normalized_base_url
    }

    pub fn normalized_base_path(&self) -> &str {
        &self.normalized_base_path
    }

    pub fn responses_url(&self) -> &Url {
        &self.responses_url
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

    /// Builds an S3-validated endpoint URL under this adapter's normalized base URL.
    pub fn endpoint_url(&self, suffix: &str) -> Result<Url, ProviderError> {
        build_endpoint_url(
            &self.base_url,
            &self.normalized_base_url,
            &self.normalized_base_path,
            suffix,
            self.dialect.provider_display_name(),
        )
    }

    /// Sends a pre-serialized Responses API JSON body to `self.responses_url`, invoking dialect
    /// auth preparation, pre-commit connect retry (when `timeout_override` is `None`), passive
    /// `on_response` observation, and an optional single 401 refresh retry when enabled by the
    /// dialect.
    pub async fn send_raw_request(
        &self,
        model: &str,
        body: Bytes,
        accept: &'static str,
        session_id: Option<&str>,
        timeout_override: Option<Duration>,
    ) -> Result<reqwest::Response, ProviderError> {
        self.send_raw_request_with_headers(model, body, accept, session_id, &[], timeout_override)
            .await
    }

    async fn send_raw_request_with_headers(
        &self,
        model: &str,
        body: Bytes,
        accept: &'static str,
        session_id: Option<&str>,
        extra_headers: &[(HeaderName, HeaderValue)],
        timeout_override: Option<Duration>,
    ) -> Result<reqwest::Response, ProviderError> {
        let response = self
            .send_attempt(
                model,
                body.clone(),
                accept,
                session_id,
                extra_headers,
                false,
                timeout_override,
            )
            .await?;

        if response.status() == reqwest::StatusCode::UNAUTHORIZED
            && self.dialect.supports_auth_refresh_retry()
        {
            tracing::debug!(
                provider = self.dialect.provider_name(),
                base_url = %self.normalized_base_url,
                "Responses upstream returned 401; attempting single forced token refresh and retry"
            );
            #[cfg(feature = "dev-debug")]
            if crate::dev_debug::is_recording() {
                let status_u16 = response.status().as_u16();
                let resp_headers = response.headers().clone();
                let resp_ct = resp_headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let err_body = read_bounded_body(response, MAX_ERROR_BODY_BYTES).await;
                crate::dev_debug::record_upstream_response(
                    status_u16,
                    crate::dev_debug::header_map_pairs(&resp_headers),
                    &err_body,
                    resp_ct.as_deref(),
                );
            } else {
                drop(response);
            }
            #[cfg(not(feature = "dev-debug"))]
            drop(response);
            return self
                .send_attempt(
                    model,
                    body,
                    accept,
                    session_id,
                    extra_headers,
                    true,
                    timeout_override,
                )
                .await;
        }

        Ok(response)
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_attempt(
        &self,
        model: &str,
        body: Bytes,
        accept: &'static str,
        session_id: Option<&str>,
        extra_headers: &[(HeaderName, HeaderValue)],
        force_refresh: bool,
        timeout_override: Option<Duration>,
    ) -> Result<reqwest::Response, ProviderError> {
        let PreparedRequestAuth { headers, context } =
            self.dialect.prepare_auth(session_id, force_refresh).await?;
        let provider_name = self.dialect.provider_name();
        let provider_display = self.dialect.provider_display_name();

        let build_request = || {
            let mut builder = self
                .client
                .client()
                .post(self.responses_url.clone())
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )
                .header(header::ACCEPT, HeaderValue::from_static(accept))
                .body(body.clone());

            for (name, value) in &headers {
                builder = builder.header(name, value.clone());
            }
            for (name, value) in extra_headers {
                builder = builder.header(name, value.clone());
            }

            builder
        };

        #[cfg(feature = "dev-debug")]
        if crate::dev_debug::is_recording() {
            let mut req_headers: Vec<(&str, &str)> =
                Vec::with_capacity(2 + headers.len() + extra_headers.len());
            req_headers.push(("content-type", "application/json"));
            req_headers.push(("accept", accept));
            for (name, value) in &headers {
                req_headers.push((name.as_str(), value.to_str().unwrap_or("<non-utf8>")));
            }
            for (name, value) in extra_headers {
                req_headers.push((name.as_str(), value.to_str().unwrap_or("<non-utf8>")));
            }
            crate::dev_debug::record_upstream_request(
                provider_name,
                "POST",
                self.responses_url.as_str(),
                req_headers,
                &body,
                Some("application/json"),
            );
        }

        // Gate Layer 3 connect retry strictly on inference (`timeout_override.is_none()`) so
        // `health_check()` probes fail fast on closed ports without sleeping.
        let response = if let Some(timeout) = timeout_override {
            build_request()
                .timeout(timeout)
                .send()
                .await
                .map_err(|err| {
                    let sanitized = sanitize_responses_reqwest_error(err, provider_display);
                    #[cfg(feature = "dev-debug")]
                    crate::dev_debug::record_upstream_error(&sanitized.to_string());
                    sanitized
                })?
        } else {
            let wake_epoch = self.client.wake_detector().check_and_advance();
            send_with_connect_retry(
                build_request,
                provider_name,
                model,
                wake_epoch,
                self.connect_retry_delay(),
                self.timeout,
            )
            .await
            .map_err(|err| {
                let sanitized = sanitize_responses_reqwest_error(err.error, provider_display);
                #[cfg(feature = "dev-debug")]
                crate::dev_debug::record_upstream_error(&sanitized.to_string());
                sanitized
            })?
        };

        self.dialect
            .on_response(response.status().as_u16(), response.headers(), context);
        Ok(response)
    }
}

impl<D: ResponsesDialect + 'static> ProviderAdapter for ResponsesAdapter<D> {
    fn name(&self) -> &'static str {
        self.dialect.provider_name()
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        Box::pin(async move {
            // Intentionally ignore `req.api_key_override` (S2/S3): prevents Gemini keys or
            // `PROXY_PLACEHOLDER_API_KEY` from leaking to third-party Responses upstreams.
            let (raw_model, is_streaming) = parse_gemini_responses_path(&req.path_and_query)?;
            let resolved = self.dialect.resolve_model(&raw_model)?;
            let translated = translate_gemini_to_responses_request(
                &self.dialect,
                &resolved,
                &req.body,
                is_streaming,
                req.conversation_id.as_deref(),
            )?;

            let provider_name = self.dialect.provider_name();
            let provider_display = self.dialect.provider_display_name();
            let tool_schemas = self
                .dialect
                .repair_stringified_tool_args()
                .then(|| Arc::new(ToolSchemas::from_upstream_request(&translated)));
            let extra_headers = self.dialect.request_headers(&req);

            let session_id = translated
                .get("prompt_cache_key")
                .and_then(Value::as_str)
                .map(str::to_string);
            let reasoning_effort = translated
                .get("reasoning")
                .and_then(|r| r.get("effort"))
                .and_then(Value::as_str)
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
                .and_then(Value::as_str)
                .unwrap_or("none");
            let replayed_reasoning_items = translated
                .get("input")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| {
                            item.get("type").and_then(Value::as_str) == Some("reasoning")
                        })
                        .count()
                })
                .unwrap_or(0);

            let request_body = Bytes::from(serde_json::to_vec(&translated).map_err(|_| {
                ProviderError::InvalidRequest(format!(
                    "failed to serialize translated {provider_display} request"
                ))
            })?);

            let upstream_stream = is_streaming || self.dialect.force_stream();
            let accept = if upstream_stream {
                "text/event-stream"
            } else {
                "application/json"
            };

            tracing::debug!(
                provider = provider_name,
                base_url = %self.normalized_base_url,
                model = %resolved.upstream_model,
                is_streaming,
                upstream_stream,
                body_len = request_body.len(),
                reasoning_effort,
                reasoning_summary,
                replayed_reasoning_items,
                "forwarding Gemini request to OpenAI Responses API"
            );

            let response = self
                .send_raw_request_with_headers(
                    &resolved.upstream_model,
                    request_body,
                    accept,
                    session_id.as_deref(),
                    &extra_headers,
                    None,
                )
                .await?;

            let status = response.status();
            if !status.is_success() {
                let retry_after = validate_retry_after_header(
                    response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok()),
                );
                #[cfg(feature = "dev-debug")]
                let debug_resp_headers =
                    crate::dev_debug::is_recording().then(|| response.headers().clone());
                let err_body = read_bounded_body(response, MAX_ERROR_BODY_BYTES).await;
                #[cfg(feature = "dev-debug")]
                if let Some(ref resp_headers) = debug_resp_headers {
                    let resp_ct = resp_headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok());
                    crate::dev_debug::record_upstream_response(
                        status.as_u16(),
                        crate::dev_debug::header_map_pairs(resp_headers),
                        &err_body,
                        resp_ct,
                    );
                }
                let auth_msg = self.dialect.auth_error_message();
                let rate_limit_msg = self.dialect.rate_limit_error_message();
                let (mapped_status, mut err_json) = self
                    .dialect
                    .sanitize_error_json(status.as_u16(), &err_body)
                    .unwrap_or_else(|| {
                        sanitize_responses_error_json_with_messages(
                            provider_display,
                            &auth_msg,
                            &rate_limit_msg,
                            status.as_u16(),
                            &err_body,
                        )
                    });
                let forwarded_retry_after = if mapped_status == 429 || mapped_status == 503 {
                    let delay_ms = parse_retry_after_ms(retry_after.as_deref(), current_epoch_ms());
                    attach_retry_info(&mut err_json, delay_ms);
                    retry_after
                } else {
                    None
                };
                let (error_code, error_type) = extract_safe_responses_error_fields(&err_body);
                tracing::warn!(
                    provider = provider_name,
                    base_url = %self.normalized_base_url,
                    model = %resolved.upstream_model,
                    is_streaming,
                    upstream_status = status.as_u16(),
                    mapped_status,
                    error_code = error_code.as_deref().unwrap_or("none"),
                    error_type = error_type.as_deref().unwrap_or("none"),
                    "Responses upstream returned non-2xx response"
                );
                let payload = Bytes::from(serde_json::to_vec(&err_json).unwrap_or_else(|_| {
                    br#"{"error":{"code":503,"message":"Upstream service error","status":"UNAVAILABLE"}}"#.to_vec()
                }));
                return Ok(ForwardResponse {
                    status: mapped_status,
                    content_type: Some("application/json".to_string()),
                    retry_after: forwarded_retry_after,
                    stream: single_bytes_stream(payload),
                    extra_usage: None,
                });
            }

            if is_streaming {
                #[cfg(feature = "dev-debug")]
                let debug_resp_headers =
                    crate::dev_debug::is_recording().then(|| response.headers().clone());
                #[cfg(feature = "dev-debug")]
                let raw_stream = match debug_resp_headers {
                    Some(ref resp_headers) => crate::dev_debug::tee_upstream_stream(
                        status.as_u16(),
                        resp_headers,
                        response.bytes_stream(),
                    ),
                    None => Box::pin(response.bytes_stream()),
                };
                #[cfg(not(feature = "dev-debug"))]
                let raw_stream = Box::pin(response.bytes_stream());
                let mut translator = ResponsesSseTranslator::from_dialect(&self.dialect);
                if let Some(schemas) = tool_schemas.as_ref() {
                    translator = translator.with_tool_schemas(Arc::clone(schemas));
                }
                let translated_stream: ByteStream = Box::pin(ResponsesSseByteStream::new(
                    raw_stream,
                    translator,
                    provider_display,
                ));
                Ok(ForwardResponse {
                    status: 200,
                    content_type: Some("text/event-stream".to_string()),
                    retry_after: None,
                    stream: translated_stream,
                    extra_usage: None,
                })
            } else if self.dialect.force_stream() {
                #[cfg(feature = "dev-debug")]
                let debug_resp_headers =
                    crate::dev_debug::is_recording().then(|| response.headers().clone());
                #[cfg(feature = "dev-debug")]
                let mut raw_stream = match debug_resp_headers {
                    Some(ref resp_headers) => crate::dev_debug::tee_upstream_stream(
                        status.as_u16(),
                        resp_headers,
                        response.bytes_stream(),
                    ),
                    None => Box::pin(response.bytes_stream()),
                };
                #[cfg(not(feature = "dev-debug"))]
                let mut raw_stream = response.bytes_stream();
                let mut translator = ResponsesSseTranslator::from_dialect(&self.dialect);
                if let Some(schemas) = tool_schemas.as_ref() {
                    translator = translator.with_tool_schemas(Arc::clone(schemas));
                }
                let mut aggregator = UnaryGeminiAggregator::new();

                while let Some(chunk_res) = raw_stream.next().await {
                    let bytes = chunk_res
                        .map_err(|err| sanitize_responses_reqwest_error(err, provider_display))?;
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
                    ProviderError::Upstream(format!(
                        "failed to serialize translated {provider_display} unary response"
                    ))
                })?);
                Ok(ForwardResponse {
                    status: final_status,
                    content_type: Some("application/json".to_string()),
                    retry_after: None,
                    stream: single_bytes_stream(payload),
                    extra_usage: None,
                })
            } else {
                #[cfg(feature = "dev-debug")]
                let debug_resp_headers =
                    crate::dev_debug::is_recording().then(|| response.headers().clone());
                let body = match read_bounded_body_strict(
                    response,
                    DEFAULT_MAX_UNARY_RESPONSE_BYTES,
                    provider_display,
                    "unary response",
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
                    let resp_ct = resp_headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok());
                    crate::dev_debug::record_upstream_response(
                        status.as_u16(),
                        crate::dev_debug::header_map_pairs(resp_headers),
                        &body,
                        resp_ct,
                    );
                }
                let config = self.dialect.translator_config();
                let (final_status, mut final_json) =
                    translate_responses_unary_json(&config, &body)?;
                if let Some(schemas) = tool_schemas.as_ref() {
                    schemas.repair_gemini_function_calls(&mut final_json);
                }
                let payload = Bytes::from(serde_json::to_vec(&final_json).map_err(|_| {
                    ProviderError::Upstream(format!(
                        "failed to serialize translated {provider_display} unary response"
                    ))
                })?);
                Ok(ForwardResponse {
                    status: final_status,
                    content_type: Some("application/json".to_string()),
                    retry_after: None,
                    stream: single_bytes_stream(payload),
                    extra_usage: None,
                })
            }
        })
    }

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async move {
            let _ = self.dialect.prepare_auth(None, false).await?;
            Ok(())
        })
    }
}

/// Parses an inbound Gemini `/v1beta/models/<model>:<action>` path into `(raw_model, is_streaming)`.
pub fn parse_gemini_responses_path(path_and_query: &str) -> Result<(String, bool), ProviderError> {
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
    if target.contains('/') {
        return Err(ProviderError::InvalidPath(
            "request path model segment must not contain '/'".to_string(),
        ));
    }
    let Some((model, action)) = target.rsplit_once(':') else {
        return Err(ProviderError::InvalidPath(
            "request path must include an action (':streamGenerateContent' or ':generateContent')"
                .to_string(),
        ));
    };
    if model.is_empty() {
        return Err(ProviderError::InvalidPath(
            "request path model segment must not be empty".to_string(),
        ));
    }

    let is_streaming = match action {
        "streamGenerateContent" => true,
        "generateContent" => false,
        _ => {
            return Err(ProviderError::InvalidPath(
                "unsupported action; only :streamGenerateContent and :generateContent are supported"
                    .to_string(),
            ));
        }
    };

    Ok((model.to_string(), is_streaming))
}

fn normalize_responses_base_url(
    raw: &str,
    responses_path: &str,
    provider_display_name: &str,
) -> Result<(Url, String, String), ProviderError> {
    validate_upstream_url(raw).map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;

    let parsed = Url::parse(raw).map_err(|err| {
        ProviderError::InvalidConfig(format!("malformed {provider_display_name} base URL: {err}"))
    })?;
    if !matches!(parsed.origin(), Origin::Tuple(..)) {
        return Err(ProviderError::InvalidConfig(format!(
            "{provider_display_name} base URL must have a tuple origin"
        )));
    }

    let origin = parsed.origin().ascii_serialization();
    let mut base_path = parsed.path().trim_end_matches('/');
    while let Some(stripped) = base_path.strip_suffix(responses_path) {
        base_path = stripped.trim_end_matches('/');
    }

    let normalized_str = format!("{origin}{base_path}");
    let normalized = Url::parse(&normalized_str).map_err(|_| {
        ProviderError::InvalidConfig(format!(
            "normalized {provider_display_name} base URL failed re-parse"
        ))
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
        return Err(ProviderError::InvalidConfig(format!(
            "{provider_display_name} base URL normalization invariant failed"
        )));
    }

    Ok((normalized, normalized_str, base_path.to_string()))
}

fn build_endpoint_url(
    base_url: &Url,
    normalized_base_url: &str,
    normalized_base_path: &str,
    suffix: &str,
    provider_display_name: &str,
) -> Result<Url, ProviderError> {
    let expected_path = format!("{normalized_base_path}{suffix}");
    let candidate = format!("{normalized_base_url}{suffix}");
    let parsed = Url::parse(&candidate).map_err(|_| {
        ProviderError::InvalidConfig(format!(
            "{provider_display_name} endpoint URL failed canonical parse"
        ))
    })?;

    if parsed.scheme() != base_url.scheme()
        || parsed.host_str() != base_url.host_str()
        || parsed.port_or_known_default() != base_url.port_or_known_default()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.query().is_some()
        || parsed.path() != expected_path
    {
        return Err(ProviderError::InvalidConfig(format!(
            "{provider_display_name} endpoint URL failed post-parse equivalence check"
        )));
    }

    Ok(parsed)
}

pub(crate) fn sanitize_responses_reqwest_error(
    err: reqwest::Error,
    provider_display_name: &str,
) -> ProviderError {
    let sanitized = err.without_url();
    if sanitized.is_timeout() {
        ProviderError::Upstream(format!(
            "upstream {provider_display_name} request timed out"
        ))
    } else if sanitized.is_connect() {
        ProviderError::Upstream(format!(
            "failed to connect to upstream {provider_display_name}"
        ))
    } else {
        ProviderError::Upstream(format!(
            "upstream {provider_display_name} transport error: {}",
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
    provider_display_name: &str,
    label: &str,
) -> Result<Vec<u8>, ProviderError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| sanitize_responses_reqwest_error(err, provider_display_name))?
    {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ProviderError::Upstream(format!(
                "{provider_display_name} {label} exceeded size limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn single_bytes_stream(bytes: Bytes) -> ByteStream {
    Box::pin(futures_util::stream::once(async move { Ok(bytes) }))
}
