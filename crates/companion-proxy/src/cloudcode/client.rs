use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use companion_core::{
    CLOUDCODE_DAILY_UPSTREAM_URL, CLOUDCODE_PROD_UPSTREAM_URL, DEFAULT_CLOUDCODE_UPSTREAM_URL,
    DEFAULT_TIMEOUT_SECS, WakeDetector, validate_cloudcode_upstream_url, validate_upstream_url,
};
use companion_providers::{
    ByteStream, OUTBOUND_MAX_CONNECT_TIMEOUT, OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE,
    RotatingHttpClient,
};
use futures_util::TryStreamExt;
use http::header::HeaderMap;
#[cfg(feature = "dev-debug")]
use http::header::{HeaderName, HeaderValue};
use http::{Method, StatusCode};

use super::routing::{
    AccountRoute, CloudCodeRoutingCache, DroppedRequestHeaders, RequestHeaderPolicy,
    build_request_headers, copy_safe_response_headers, detect_auth_method_from_headers,
    is_loopback_url, is_uncompressed_content_encoding, request_header_policy_for_base_url,
    validate_cloudcode_path,
};
use super::{
    CloudCodeBufferedResponse, CloudCodeError, CloudCodeStreamResponse, MAX_CLOUDCODE_CATALOG_BYTES,
};

const BUFFERED_REQUEST_TIMEOUT_SECS: u64 = 60;
const MIN_STREAM_READ_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Clone, Copy)]
pub(super) struct BufferedRequestOptions {
    pub(super) force_identity_encoding: bool,
    pub(super) strip_user_project: bool,
}

pub(super) enum CloudCodeTarget {
    Fixed(String),
    Auto { daily_url: String, prod_url: String },
}

pub(super) struct CloudCodeClientInner {
    pub(super) target: CloudCodeTarget,
    pub(super) cache: CloudCodeRoutingCache,
}

#[derive(Clone)]
pub struct CloudCodeClient {
    pub(super) inner: Arc<CloudCodeClientInner>,
    pub(super) http: RotatingHttpClient,
    pub(super) buffered_timeout: Duration,
    pub(super) header_policy_override: Option<RequestHeaderPolicy>,
}

impl CloudCodeClient {
    pub fn new(base_url: &str, timeout_secs: u64) -> Result<Self, CloudCodeError> {
        Self::new_with_wake_detector(base_url, timeout_secs, Arc::new(WakeDetector::new()))
    }

    pub fn new_with_wake_detector(
        base_url: &str,
        timeout_secs: u64,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, CloudCodeError> {
        validate_cloudcode_upstream_url(base_url)?;
        if base_url == DEFAULT_CLOUDCODE_UPSTREAM_URL {
            return Self::new_auto_with_urls_and_wake_detector(
                CLOUDCODE_DAILY_UPSTREAM_URL,
                CLOUDCODE_PROD_UPSTREAM_URL,
                timeout_secs,
                wake_detector,
            );
        }
        let no_proxy = is_loopback_url(base_url);
        let http = build_http_client(timeout_secs, no_proxy, wake_detector)?;
        Ok(Self {
            inner: Arc::new(CloudCodeClientInner {
                target: CloudCodeTarget::Fixed(base_url.trim_end_matches('/').to_string()),
                cache: CloudCodeRoutingCache::new(),
            }),
            http,
            buffered_timeout: Duration::from_secs(BUFFERED_REQUEST_TIMEOUT_SECS),
            header_policy_override: None,
        })
    }

    pub fn new_auto_with_urls(
        daily_url: &str,
        prod_url: &str,
        timeout_secs: u64,
    ) -> Result<Self, CloudCodeError> {
        Self::new_auto_with_urls_and_wake_detector(
            daily_url,
            prod_url,
            timeout_secs,
            Arc::new(WakeDetector::new()),
        )
    }

    pub fn new_auto_with_urls_and_wake_detector(
        daily_url: &str,
        prod_url: &str,
        timeout_secs: u64,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, CloudCodeError> {
        validate_upstream_url(daily_url)?;
        validate_upstream_url(prod_url)?;
        let no_proxy = is_loopback_url(daily_url) && is_loopback_url(prod_url);
        let http = build_http_client(timeout_secs, no_proxy, wake_detector)?;
        Ok(Self {
            inner: Arc::new(CloudCodeClientInner {
                target: CloudCodeTarget::Auto {
                    daily_url: daily_url.trim_end_matches('/').to_string(),
                    prod_url: prod_url.trim_end_matches('/').to_string(),
                },
                cache: CloudCodeRoutingCache::new(),
            }),
            http,
            buffered_timeout: Duration::from_secs(BUFFERED_REQUEST_TIMEOUT_SECS),
            header_policy_override: None,
        })
    }

    pub fn wake_detector(&self) -> &Arc<WakeDetector> {
        self.http.wake_detector()
    }

    #[cfg(test)]
    pub(super) fn with_buffered_timeout(mut self, timeout: Duration) -> Self {
        self.buffered_timeout = timeout;
        self
    }

    #[cfg(test)]
    pub(super) fn with_header_policy_override(mut self, policy: RequestHeaderPolicy) -> Self {
        self.header_policy_override = Some(policy);
        self
    }

    fn effective_header_policy(&self, base_url: &str) -> RequestHeaderPolicy {
        self.header_policy_override
            .unwrap_or_else(|| request_header_policy_for_base_url(base_url))
    }

    #[cfg(test)]
    pub(crate) fn seed_prod_route_for_test(&self) {
        self.inner.cache.record_without_key(true, true);
    }

    pub fn base_url(&self) -> &str {
        match &self.inner.target {
            CloudCodeTarget::Fixed(url) => url,
            CloudCodeTarget::Auto {
                daily_url,
                prod_url,
            } => {
                if self.inner.cache.last_resolved_prod() == Some(true) {
                    prod_url
                } else {
                    daily_url
                }
            }
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match &self.inner.target {
            CloudCodeTarget::Fixed(_) => "fixed",
            CloudCodeTarget::Auto { .. } => "auto",
        }
    }

    pub fn resolved_upstream_url(&self) -> Option<String> {
        match &self.inner.target {
            CloudCodeTarget::Fixed(url) => Some(url.clone()),
            CloudCodeTarget::Auto {
                daily_url,
                prod_url,
            } => self
                .inner
                .cache
                .last_resolved_prod()
                .map(|use_prod| if use_prod { prod_url } else { daily_url }.clone()),
        }
    }

    pub(super) fn record_account_route(
        &self,
        auth_key: Option<(u64, u64)>,
        use_prod: bool,
        strip_user_project: bool,
        authoritative: bool,
    ) {
        if let Some(key) = auth_key {
            self.inner.cache.put(
                key,
                AccountRoute {
                    use_prod,
                    strip_user_project,
                    authoritative,
                },
            );
        } else {
            self.inner.cache.record_without_key(use_prod, authoritative);
        }
    }

    pub async fn forward_raw(
        &self,
        method: Method,
        path_and_query: &str,
        inbound_headers: &HeaderMap,
        body: Bytes,
    ) -> Result<CloudCodeStreamResponse, CloudCodeError> {
        validate_cloudcode_path(path_and_query)?;

        let auth_key = self.inner.cache.auth_fingerprint(inbound_headers);
        let cached = auth_key.and_then(|key| self.inner.cache.get(key));

        let path_only = path_and_query
            .split_once('?')
            .map_or(path_and_query, |(p, _)| p);
        if method == Method::POST && path_only == "/v1internal:loadCodeAssist" {
            return self
                .forward_load_code_assist(path_and_query, inbound_headers, body, auth_key, cached)
                .await;
        }
        if method == Method::POST && path_only == "/v1internal:listExperiments" {
            return self
                .forward_list_experiments(path_and_query, inbound_headers, body, auth_key, cached)
                .await;
        }

        // Non-metadata RPCs (generation/streaming): strictly single-attempt pass-through
        // with zero retries and zero host fallback.
        let (target_base, strip_user_project) = match &self.inner.target {
            CloudCodeTarget::Fixed(url) => (
                url.as_str(),
                cached.is_some_and(|route| route.strip_user_project),
            ),
            CloudCodeTarget::Auto {
                daily_url,
                prod_url,
            } => {
                if let Some(route) = cached {
                    (
                        if route.use_prod {
                            prod_url.as_str()
                        } else {
                            daily_url.as_str()
                        },
                        route.strip_user_project,
                    )
                } else if let Some(ua_prod) = detect_auth_method_from_headers(inbound_headers) {
                    (
                        if ua_prod {
                            prod_url.as_str()
                        } else {
                            daily_url.as_str()
                        },
                        false,
                    )
                } else if let Some(last_prod) = self.inner.cache.last_resolved_prod() {
                    (
                        if last_prod {
                            prod_url.as_str()
                        } else {
                            daily_url.as_str()
                        },
                        false,
                    )
                } else {
                    (daily_url.as_str(), false)
                }
            }
        };

        let target_url = format!("{target_base}{path_and_query}");
        let header_policy = self.effective_header_policy(target_base);
        let built =
            build_request_headers(inbound_headers, header_policy, false, strip_user_project);
        log_dropped_request_headers(path_and_query, header_policy, &built.dropped);
        #[cfg(feature = "dev-debug")]
        record_outbound_request(&method, &target_url, &built.headers, &body);
        let mut req_builder = self.http.client().request(method, target_url);
        for (name, value) in built.headers {
            req_builder = req_builder.header(name, value);
        }
        if !body.is_empty() {
            req_builder = req_builder.body(body);
        }

        let started_at = Instant::now();
        let resp = req_builder.send().await.map_err(|err| {
            let error_kind = companion_providers::classify_reqwest_error_kind(&err);
            let err = err.without_url();
            let error_detail = companion_providers::format_sanitized_reqwest_error(&err);
            let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            let model = safe_cloudcode_model_label(path_only, "antigravity-builtin");
            #[cfg(feature = "dev-debug")]
            companion_providers::dev_debug::record_upstream_error(&error_detail);
            tracing::warn!(
                provider = "antigravity",
                model = %model,
                error_kind,
                elapsed_ms,
                retried = false,
                wake_epoch = self.http.wake_epoch(),
                error = %error_detail,
                "cloudcode upstream request failed"
            );
            sanitize_reqwest_error(err)
        })?;
        let status = resp.status();
        let response_is_uncompressed = is_uncompressed_content_encoding(resp.headers());
        let headers = copy_safe_response_headers(resp.headers());
        let stream: ByteStream = Box::pin(resp.bytes_stream().map_err(|err| {
            companion_providers::ProviderError::Upstream(format!(
                "cloudcode stream error: {}",
                companion_providers::format_sanitized_reqwest_error(&err.without_url())
            ))
        }));

        Ok(CloudCodeStreamResponse {
            status,
            headers,
            response_is_uncompressed,
            stream,
        })
    }

    pub async fn forward_fetch_available_models(
        &self,
        path_and_query: &str,
        inbound_headers: &HeaderMap,
        body: Bytes,
    ) -> Result<CloudCodeBufferedResponse, CloudCodeError> {
        validate_cloudcode_path(path_and_query)?;

        let auth_key = self.inner.cache.auth_fingerprint(inbound_headers);
        let cached = auth_key.and_then(|key| self.inner.cache.get(key));

        self.execute_fetch_available_models(path_and_query, inbound_headers, body, auth_key, cached)
            .await
    }

    pub(super) async fn send_buffered_metadata_with_403_retry(
        &self,
        base_url: &str,
        method: Method,
        path_and_query: &str,
        inbound_headers: &HeaderMap,
        body: Bytes,
        opts: BufferedRequestOptions,
    ) -> Result<(CloudCodeBufferedResponse, bool), CloudCodeError> {
        let first = self
            .send_buffered(
                base_url,
                method.clone(),
                path_and_query,
                inbound_headers,
                body.clone(),
                opts,
            )
            .await?;

        if first.status == StatusCode::FORBIDDEN
            && !opts.strip_user_project
            && inbound_headers.contains_key("x-goog-user-project")
        {
            let retry_opts = BufferedRequestOptions {
                strip_user_project: true,
                ..opts
            };
            match self
                .send_buffered(
                    base_url,
                    method,
                    path_and_query,
                    inbound_headers,
                    body,
                    retry_opts,
                )
                .await
            {
                Ok(retry_resp) => {
                    let strip_succeeded = retry_resp.status.is_success();
                    return Ok((retry_resp, strip_succeeded));
                }
                Err(_) => return Ok((first, false)),
            }
        }

        Ok((first, opts.strip_user_project))
    }

    async fn send_buffered(
        &self,
        base_url: &str,
        method: Method,
        path_and_query: &str,
        inbound_headers: &HeaderMap,
        body: Bytes,
        opts: BufferedRequestOptions,
    ) -> Result<CloudCodeBufferedResponse, CloudCodeError> {
        let target_url = format!("{base_url}{path_and_query}");
        let header_policy = self.effective_header_policy(base_url);
        let built = build_request_headers(
            inbound_headers,
            header_policy,
            opts.force_identity_encoding,
            opts.strip_user_project,
        );
        log_dropped_request_headers(path_and_query, header_policy, &built.dropped);
        #[cfg(feature = "dev-debug")]
        record_outbound_request_omitted(&method, &target_url, &built.headers, body.len() as u64);
        let mut req_builder = self.http.client().request(method, target_url);
        for (name, value) in built.headers {
            req_builder = req_builder.header(name, value);
        }
        if !body.is_empty() {
            req_builder = req_builder.body(body);
        }

        let timeout = self.buffered_timeout;
        let started_at = Instant::now();
        let model = safe_cloudcode_model_label(path_and_query, "cloudcode-metadata");
        tokio::time::timeout(timeout, async {
            let mut resp = req_builder.send().await.map_err(|err| {
                let error_kind = companion_providers::classify_reqwest_error_kind(&err);
                let err = err.without_url();
                let error_detail = companion_providers::format_sanitized_reqwest_error(&err);
                let elapsed_ms =
                    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                #[cfg(feature = "dev-debug")]
                companion_providers::dev_debug::record_upstream_error(&error_detail);
                tracing::warn!(
                    provider = "antigravity",
                    model = %model,
                    error_kind,
                    elapsed_ms,
                    retried = false,
                    wake_epoch = self.http.wake_epoch(),
                    error = %error_detail,
                    "cloudcode metadata upstream request failed"
                );
                sanitize_reqwest_error(err)
            })?;
            let status = resp.status();
            let response_is_uncompressed = is_uncompressed_content_encoding(resp.headers());
            let headers = copy_safe_response_headers(resp.headers());

            #[cfg(feature = "dev-debug")]
            let debug_response_headers = resp.headers().clone();

            let mut collected = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|err| {
                let error_kind = companion_providers::classify_reqwest_error_kind(&err);
                let err = err.without_url();
                let error_detail = companion_providers::format_sanitized_reqwest_error(&err);
                let elapsed_ms =
                    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                #[cfg(feature = "dev-debug")]
                companion_providers::dev_debug::record_upstream_error(&error_detail);
                tracing::warn!(
                    provider = "antigravity",
                    model = %model,
                    error_kind,
                    elapsed_ms,
                    retried = false,
                    wake_epoch = self.http.wake_epoch(),
                    error = %error_detail,
                    "cloudcode metadata upstream body read failed"
                );
                sanitize_reqwest_error(err)
            })? {
                if collected.len().saturating_add(chunk.len()) > MAX_CLOUDCODE_CATALOG_BYTES {
                    #[cfg(feature = "dev-debug")]
                    companion_providers::dev_debug::record_upstream_error(
                        "cloudcode metadata response exceeded maximum allowed bytes",
                    );
                    return Err(CloudCodeError::ResponseTooLarge);
                }
                collected.extend_from_slice(&chunk);
            }

            #[cfg(feature = "dev-debug")]
            companion_providers::dev_debug::record_upstream_response_omitted(
                status.as_u16(),
                companion_providers::dev_debug::header_map_pairs(&debug_response_headers),
                collected.len() as u64,
            );

            Ok(CloudCodeBufferedResponse {
                status,
                headers,
                response_is_uncompressed,
                body: Bytes::from(collected),
            })
        })
        .await
        .map_err(|_| {
            let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            #[cfg(feature = "dev-debug")]
            companion_providers::dev_debug::record_upstream_error(&format!(
                "cloudcode metadata request timed out after {}ms",
                timeout.as_millis()
            ));
            tracing::warn!(
                provider = "antigravity",
                model = %model,
                error_kind = "timeout",
                elapsed_ms,
                retried = false,
                wake_epoch = self.http.wake_epoch(),
                "cloudcode metadata request timed out"
            );
            CloudCodeError::Upstream(format!(
                "cloudcode metadata request timed out after {}ms",
                timeout.as_millis()
            ))
        })?
    }
}

#[cfg(feature = "dev-debug")]
fn outbound_header_pairs(headers: &[(HeaderName, HeaderValue)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.to_str().unwrap_or("<non-utf8>")))
        .collect()
}

#[cfg(feature = "dev-debug")]
fn record_outbound_request(
    method: &Method,
    target_url: &str,
    headers: &[(HeaderName, HeaderValue)],
    body: &[u8],
) {
    if !companion_providers::dev_debug::is_recording() {
        return;
    }
    let pairs = outbound_header_pairs(headers);
    let content_type = headers
        .iter()
        .find(|(name, _)| name.as_str().eq_ignore_ascii_case("content-type"))
        .and_then(|(_, value)| value.to_str().ok());
    companion_providers::dev_debug::record_upstream_request(
        "antigravity",
        method.as_str(),
        target_url,
        pairs,
        body,
        content_type,
    );
}

#[cfg(feature = "dev-debug")]
fn record_outbound_request_omitted(
    method: &Method,
    target_url: &str,
    headers: &[(HeaderName, HeaderValue)],
    body_len: u64,
) {
    if !companion_providers::dev_debug::is_recording() {
        return;
    }
    let pairs = outbound_header_pairs(headers);
    companion_providers::dev_debug::record_upstream_request_omitted(
        "antigravity",
        method.as_str(),
        target_url,
        pairs,
        body_len,
    );
}

fn log_dropped_request_headers(
    path_and_query: &str,
    policy: RequestHeaderPolicy,
    dropped: &DroppedRequestHeaders,
) {
    if dropped.is_empty() {
        return;
    }
    let path_only = path_and_query
        .split_once('?')
        .map_or(path_and_query, |(p, _)| p);
    tracing::warn!(
        rpc = %path_only,
        header_policy = policy.label(),
        unallowlisted = ?dropped.unallowlisted,
        invalid_value = ?dropped.invalid_value,
        "cloudcode request headers dropped"
    );
}

fn safe_cloudcode_model_label(path_and_query: &str, default_label: &'static str) -> String {
    let path_only = path_and_query
        .split_once('?')
        .map_or(path_and_query, |(p, _)| p);
    if let Some((_, after_models)) = path_only.rsplit_once("/models/") {
        let candidate = after_models
            .rsplit_once(':')
            .map_or(after_models, |(m, _)| m);
        if let Some(model) = companion_core::try_canonicalize_model_id(candidate) {
            return model;
        }
    }
    default_label.to_string()
}

pub(super) fn sanitize_reqwest_error(err: reqwest::Error) -> CloudCodeError {
    CloudCodeError::Upstream(companion_providers::format_sanitized_reqwest_error(
        &err.without_url(),
    ))
}

fn build_http_client(
    timeout_secs: u64,
    no_proxy: bool,
    wake_detector: Arc<WakeDetector>,
) -> Result<RotatingHttpClient, CloudCodeError> {
    let effective_timeout = if timeout_secs == 0 {
        DEFAULT_TIMEOUT_SECS
    } else {
        timeout_secs
    };
    let connect_timeout = Duration::from_secs(effective_timeout).min(OUTBOUND_MAX_CONNECT_TIMEOUT);
    let read_timeout = Duration::from_secs(effective_timeout.max(MIN_STREAM_READ_TIMEOUT_SECS));
    RotatingHttpClient::new(wake_detector, move || {
        let mut builder = reqwest::Client::builder()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(connect_timeout)
            .read_timeout(read_timeout)
            .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT)
            .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE);
        if no_proxy {
            builder = builder.no_proxy();
        }
        builder.build()
    })
    .map_err(sanitize_reqwest_error)
}
