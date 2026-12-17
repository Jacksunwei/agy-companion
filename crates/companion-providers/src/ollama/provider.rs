use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use companion_core::{
    AuthStore, CURATED_OLLAMA_MODELS, CoreError, DEFAULT_OLLAMA_MODEL,
    FALLBACK_OLLAMA_CONTEXT_WINDOW, FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS, LocalOllamaModelInfo,
    OllamaConfig, OllamaCredentials, OllamaLocalConfig, OllamaThinkingSupport, ProviderId,
    RoutingEffort, WakeDetector, find_curated_ollama_model, is_ollama_model,
    is_placeholder_api_key, is_printable_ascii_with_space, parse_routing_slug,
    resolve_ollama_upstream_model, validate_ollama_local_model_id, validate_ollama_local_num_ctx,
    validate_ollama_model_syntax, validate_upstream_url, validate_url_path,
};
use futures_util::StreamExt;
use http::header::{self, HeaderValue};
use serde::Deserialize;
use serde_json::json;
use url::{Origin, Url};

use super::local_catalog::{
    DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT, LocalOllamaCatalogCache,
    MAX_LOCAL_OLLAMA_SHOW_BODY_BYTES, MAX_LOCAL_OLLAMA_SHOW_CONCURRENCY, merge_tag_and_show,
    parse_local_ollama_show_response, parse_local_ollama_tags,
};
use super::ndjson::{NdjsonByteStream, NdjsonToGeminiSseStream};
use super::quota::{DEFAULT_OLLAMA_QUOTA_TIMEOUT, OllamaQuotaClient, OllamaQuotaError};
use super::translate::{
    OllamaNdjsonTranslator, OllamaRequestTranslateOptions, sanitize_ollama_error_json,
    translate_gemini_to_ollama_request_with_options, translate_ollama_unary_response,
};
use crate::gemini::url::is_loopback_url;
use crate::http_client::{
    OUTBOUND_MAX_CONNECT_TIMEOUT, OUTBOUND_POOL_IDLE_TIMEOUT, OUTBOUND_TCP_KEEPALIVE,
    OUTBOUND_USER_AGENT, PRECOMMIT_CONNECT_RETRY_DELAY, RotatingHttpClient, attach_retry_info,
    current_epoch_ms, format_sanitized_reqwest_error, parse_retry_after_ms,
    send_with_connect_retry, validate_retry_after_header,
};
use crate::{
    BoxFuture, ByteStream, ForwardRequest, ForwardResponse, GeminiModelInfo, GeminiModelList,
    ProviderAdapter, ProviderError,
};

const GEMINI_MODELS_PREFIX: &str = "/v1beta/models/";
const LIST_MODELS_TIMEOUT_SECS: u64 = 10;
const LIST_MODELS_BODY_LIMIT: usize = 4 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;
const DEFAULT_MAX_UNARY_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

pub(super) const OLLAMA_NOT_AUTHENTICATED_MSG: &str =
    "Ollama API key is not configured — add it in Antigravity Companion settings";
pub(super) const OLLAMA_UNAUTHORIZED_MSG: &str =
    "Ollama API key was rejected — check your key in Antigravity Companion settings";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OllamaMode {
    Cloud,
    Local,
}

#[derive(Clone)]
pub(super) enum OllamaAuthSource {
    None,
    Static(Option<OllamaCredentials>),
    Store(Arc<dyn AuthStore>),
}

impl OllamaAuthSource {
    pub(super) fn from_static_creds(
        creds: Option<&OllamaCredentials>,
    ) -> Result<Self, ProviderError> {
        match creds {
            Some(c) => {
                if is_placeholder_api_key(c.api_key.expose()) {
                    Ok(Self::Static(None))
                } else {
                    c.validate()
                        .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
                    Ok(Self::Static(Some(c.clone())))
                }
            }
            None => Ok(Self::Static(None)),
        }
    }

    pub(super) fn from_raw_api_key(api_key: Option<String>) -> Result<Self, ProviderError> {
        let Some(raw) = api_key else {
            return Ok(Self::Static(None));
        };
        if !is_printable_ascii_with_space(raw.as_bytes()) {
            return Err(ProviderError::InvalidConfig(
                "Ollama API key must contain only printable ASCII characters".to_string(),
            ));
        }
        let trimmed = raw.trim_matches(' ');
        if trimmed.is_empty() || is_placeholder_api_key(trimmed) {
            return Ok(Self::Static(None));
        }
        let creds = OllamaCredentials::parse(trimmed)
            .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
        Ok(Self::Static(Some(creds)))
    }

    pub(super) fn resolve_bearer_header(&self) -> Result<HeaderValue, ProviderError> {
        let creds_opt = match self {
            Self::None => None,
            Self::Static(c) => c.clone(),
            Self::Store(store) => store
                .load_ollama()
                .map_err(|err| ProviderError::AuthStore(err.to_string()))?,
        };
        let Some(creds) = creds_opt else {
            return Err(ProviderError::NotAuthenticated(
                OLLAMA_NOT_AUTHENTICATED_MSG.to_string(),
            ));
        };
        if creds.validate().is_err() {
            return Err(ProviderError::NotAuthenticated(
                OLLAMA_NOT_AUTHENTICATED_MSG.to_string(),
            ));
        }
        let mut hv =
            HeaderValue::from_str(&format!("Bearer {}", creds.api_key.expose())).map_err(|_| {
                ProviderError::InvalidConfig("Ollama API key contains invalid header chars".into())
            })?;
        hv.set_sensitive(true);
        Ok(hv)
    }

    pub(super) fn resolve_optional_bearer_header(
        &self,
    ) -> Result<Option<HeaderValue>, ProviderError> {
        match self {
            Self::None => Ok(None),
            Self::Static(_) | Self::Store(_) => self.resolve_bearer_header().map(Some),
        }
    }

    fn api_key_hint(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Static(Some(creds)) => creds.api_key_hint(),
            Self::Static(None) => None,
            Self::Store(_) => Some("<AuthStore>".to_string()),
        }
    }
}

#[derive(Clone)]
pub(super) struct OllamaClientCore {
    pub(super) client: RotatingHttpClient,
    pub(super) base_url: Url,
    pub(super) normalized_base_url: String,
    pub(super) normalized_base_path: String,
    pub(super) auth: OllamaAuthSource,
    pub(super) timeout: Duration,
}

impl OllamaClientCore {
    pub(super) fn build(
        raw_base_url: &str,
        auth: OllamaAuthSource,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        if timeout.is_zero() {
            return Err(ProviderError::InvalidConfig(
                "timeout must be greater than 0".to_string(),
            ));
        }

        let (base_url, normalized_base_url, normalized_base_path) =
            normalize_ollama_base_url(raw_base_url)?;

        let connect_timeout = timeout.min(OUTBOUND_MAX_CONNECT_TIMEOUT);
        let is_loopback = is_loopback_url(&base_url);

        let client = RotatingHttpClient::new(wake_detector, move || {
            let mut builder = reqwest::Client::builder()
                .read_timeout(timeout)
                .connect_timeout(connect_timeout)
                .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT)
                .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
                .http1_only()
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(OUTBOUND_USER_AGENT);

            // Bypass ambient HTTP_PROXY/HTTPS_PROXY strictly on loopback upstreams (S3).
            if is_loopback {
                builder = builder.no_proxy();
            }

            builder.build()
        })
        .map_err(|err| {
            ProviderError::InvalidConfig(format!(
                "failed to initialize Ollama HTTP client: {}",
                format_sanitized_reqwest_error(&err.without_url())
            ))
        })?;

        Ok(Self {
            client,
            base_url,
            normalized_base_url,
            normalized_base_path,
            auth,
            timeout,
        })
    }

    pub(super) fn resolve_bearer_header(&self) -> Result<HeaderValue, ProviderError> {
        self.auth.resolve_bearer_header()
    }

    pub(super) fn resolve_optional_bearer_header(
        &self,
    ) -> Result<Option<HeaderValue>, ProviderError> {
        self.auth.resolve_optional_bearer_header()
    }
}

#[derive(Clone)]
pub struct OllamaProvider {
    core: OllamaClientCore,
    mode: OllamaMode,
    chat_url: Url,
    tags_url: Url,
    show_url: Url,
    default_model: String,
    num_ctx: Option<u64>,
    local_catalog: Arc<LocalOllamaCatalogCache>,
    #[cfg(test)]
    connect_retry_delay: Duration,
}

impl fmt::Debug for OllamaProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OllamaProvider")
            .field("mode", &self.mode)
            .field("base_url", &self.core.normalized_base_url)
            .field("default_model", &self.default_model)
            .field("num_ctx", &self.num_ctx)
            .field("timeout_secs", &self.core.timeout.as_secs())
            .field("api_key", &self.core.auth.api_key_hint())
            .finish_non_exhaustive()
    }
}

impl OllamaProvider {
    pub fn from_config(
        config: &OllamaConfig,
        creds: Option<&OllamaCredentials>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_with_wake_detector(config, creds, Arc::new(WakeDetector::new()))
    }

    /// Constructs a validated `OllamaProvider` sharing an injected [`WakeDetector`] for
    /// post-wake HTTP pool rotation without constructing a throwaway client.
    pub fn from_config_with_wake_detector(
        config: &OllamaConfig,
        creds: Option<&OllamaCredentials>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let auth = OllamaAuthSource::from_static_creds(creds)?;
        let default_model = if is_ollama_model(&config.default_model) {
            config.default_model.clone()
        } else {
            DEFAULT_OLLAMA_MODEL.to_string()
        };
        Self::build(
            config.base_url.as_str(),
            auth,
            Duration::from_secs(config.timeout_secs),
            default_model,
            wake_detector,
        )
    }

    pub fn from_config_with_timeout(
        config: &OllamaConfig,
        creds: Option<&OllamaCredentials>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let auth = OllamaAuthSource::from_static_creds(creds)?;
        let default_model = if is_ollama_model(&config.default_model) {
            config.default_model.clone()
        } else {
            DEFAULT_OLLAMA_MODEL.to_string()
        };
        Self::build(
            config.base_url.as_str(),
            auth,
            timeout,
            default_model,
            Arc::new(WakeDetector::new()),
        )
    }

    pub fn from_config_and_auth_store(
        config: &OllamaConfig,
        auth_store: Arc<dyn AuthStore>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_and_auth_store_with_timeout(
            config,
            auth_store,
            Duration::from_secs(config.timeout_secs),
        )
    }

    pub fn from_config_and_auth_store_with_timeout(
        config: &OllamaConfig,
        auth_store: Arc<dyn AuthStore>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let default_model = if is_ollama_model(&config.default_model) {
            config.default_model.clone()
        } else {
            DEFAULT_OLLAMA_MODEL.to_string()
        };
        Self::build(
            config.base_url.as_str(),
            OllamaAuthSource::Store(auth_store),
            timeout,
            default_model,
            Arc::new(WakeDetector::new()),
        )
    }

    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        timeout_secs: u64,
    ) -> Result<Self, ProviderError> {
        Self::new_with_timeout(base_url, api_key, Duration::from_secs(timeout_secs))
    }

    pub fn new_with_timeout(
        base_url: impl Into<String>,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let auth = OllamaAuthSource::from_raw_api_key(api_key)?;
        Self::build(
            &base_url.into(),
            auth,
            timeout,
            DEFAULT_OLLAMA_MODEL.to_string(),
            Arc::new(WakeDetector::new()),
        )
    }

    pub fn from_local_config(config: &OllamaLocalConfig) -> Result<Self, ProviderError> {
        Self::from_local_config_with_wake_detector(config, Arc::new(WakeDetector::new()))
    }

    pub fn from_local_config_with_wake_detector(
        config: &OllamaLocalConfig,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let catalog = Arc::new(LocalOllamaCatalogCache::new(config.base_url.clone()));
        Self::from_local_config_with_catalog(config, wake_detector, catalog)
    }

    pub fn from_local_config_with_catalog(
        config: &OllamaLocalConfig,
        wake_detector: Arc<WakeDetector>,
        local_catalog: Arc<LocalOllamaCatalogCache>,
    ) -> Result<Self, ProviderError> {
        if let Some(num_ctx) = config.num_ctx {
            validate_ollama_local_num_ctx(num_ctx)
                .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
        }
        Self::build_with_mode(
            OllamaMode::Local,
            config.base_url.as_str(),
            OllamaAuthSource::None,
            Duration::from_secs(config.timeout_secs),
            String::new(),
            config.num_ctx,
            local_catalog,
            wake_detector,
        )
    }

    fn build(
        raw_base_url: &str,
        auth: OllamaAuthSource,
        timeout: Duration,
        default_model: String,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        Self::build_with_mode(
            OllamaMode::Cloud,
            raw_base_url,
            auth,
            timeout,
            default_model,
            None,
            Arc::new(LocalOllamaCatalogCache::default()),
            wake_detector,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_with_mode(
        mode: OllamaMode,
        raw_base_url: &str,
        auth: OllamaAuthSource,
        timeout: Duration,
        default_model: String,
        num_ctx: Option<u64>,
        local_catalog: Arc<LocalOllamaCatalogCache>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let core = OllamaClientCore::build(raw_base_url, auth, timeout, wake_detector)?;
        let chat_url = build_ollama_endpoint_url(
            &core.base_url,
            &core.normalized_base_url,
            &core.normalized_base_path,
            "/api/chat",
            None,
        )?;
        let tags_url = build_ollama_endpoint_url(
            &core.base_url,
            &core.normalized_base_url,
            &core.normalized_base_path,
            "/api/tags",
            None,
        )?;
        let show_url = build_ollama_endpoint_url(
            &core.base_url,
            &core.normalized_base_url,
            &core.normalized_base_path,
            "/api/show",
            None,
        )?;
        Ok(Self {
            core,
            mode,
            chat_url,
            tags_url,
            show_url,
            default_model,
            num_ctx,
            local_catalog,
            #[cfg(test)]
            connect_retry_delay: PRECOMMIT_CONNECT_RETRY_DELAY,
        })
    }

    pub fn mode(&self) -> OllamaMode {
        self.mode
    }

    pub fn local_catalog(&self) -> &Arc<LocalOllamaCatalogCache> {
        &self.local_catalog
    }

    /// Discovers locally pulled chat models via `GET /api/tags` + bounded parallel
    /// `POST /api/show`, filters out embedding/non-chat models, and refreshes `local_catalog`.
    pub async fn discover_local_models(
        &self,
        timeout: Duration,
    ) -> Result<Vec<LocalOllamaModelInfo>, ProviderError> {
        let effective_timeout = self.core.timeout.min(timeout);
        let deadline = std::time::Instant::now() + effective_timeout;
        let tags_resp = self
            .core
            .client
            .client()
            .get(self.tags_url.clone())
            .timeout(effective_timeout)
            .header(header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|err| {
                let sanitized = sanitize_local_ollama_reqwest_error(err);
                self.local_catalog
                    .record_error(&self.core.normalized_base_url, sanitized.to_string());
                sanitized
            })?;

        if !tags_resp.status().is_success() {
            let code = tags_resp.status().as_u16();
            let err =
                ProviderError::Upstream(format!("Local Ollama /api/tags failed with HTTP {code}"));
            self.local_catalog
                .record_error(&self.core.normalized_base_url, err.to_string());
            return Err(err);
        }

        let tags_body = read_bounded_body_strict(
            tags_resp,
            LIST_MODELS_BODY_LIMIT,
            "Local Ollama model discovery response",
        )
        .await
        .inspect_err(|err| {
            self.local_catalog
                .record_error(&self.core.normalized_base_url, err.to_string());
        })?;

        let tags = parse_local_ollama_tags(&tags_body).inspect_err(|err| {
            self.local_catalog
                .record_error(&self.core.normalized_base_url, err.to_string());
        })?;

        let show_url = self.show_url.clone();
        let client = self.core.client.client();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let tag_fallbacks = tags.clone();
        let show_fut = async move {
            let mut enriched: Vec<(usize, Option<LocalOllamaModelInfo>)> =
                futures_util::stream::iter(tags.into_iter().enumerate())
                    .map(|(idx, tag)| {
                        let show_url = show_url.clone();
                        let client = client.clone();
                        async move {
                            let show_meta = fetch_local_show_best_effort(
                                &client,
                                &show_url,
                                &tag.id,
                                effective_timeout,
                            )
                            .await;
                            (idx, merge_tag_and_show(&tag, show_meta.as_ref()))
                        }
                    })
                    .buffer_unordered(MAX_LOCAL_OLLAMA_SHOW_CONCURRENCY)
                    .collect()
                    .await;
            enriched.sort_by_key(|(idx, _)| *idx);
            enriched
                .into_iter()
                .filter_map(|(_, m)| m)
                .collect::<Vec<_>>()
        };

        let models: Vec<LocalOllamaModelInfo> =
            if let Ok(resolved) = tokio::time::timeout(remaining, show_fut).await {
                resolved
            } else {
                tag_fallbacks
                    .iter()
                    .filter_map(|tag| merge_tag_and_show(tag, None))
                    .collect()
            };

        self.local_catalog
            .update(&self.core.normalized_base_url, models.clone());
        Ok(models)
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

    pub fn with_credentials(
        mut self,
        creds: Option<OllamaCredentials>,
    ) -> Result<Self, ProviderError> {
        self.core.auth = OllamaAuthSource::from_static_creds(creds.as_ref())?;
        Ok(self)
    }

    pub fn normalized_base_url(&self) -> &str {
        &self.core.normalized_base_url
    }

    pub fn timeout(&self) -> Duration {
        self.core.timeout
    }

    pub fn api_key_hint(&self) -> Option<String> {
        match &self.core.auth {
            OllamaAuthSource::Static(Some(creds)) => creds.api_key_hint(),
            OllamaAuthSource::None
            | OllamaAuthSource::Static(None)
            | OllamaAuthSource::Store(_) => None,
        }
    }

    pub fn quota_client(&self) -> OllamaQuotaClient {
        let quota_timeout = self.core.timeout.min(DEFAULT_OLLAMA_QUOTA_TIMEOUT);
        OllamaQuotaClient::from_core(self.core.clone(), quota_timeout)
    }
}

impl ProviderAdapter for OllamaProvider {
    fn name(&self) -> &'static str {
        match self.mode {
            OllamaMode::Cloud => "ollama",
            OllamaMode::Local => "ollama-local",
        }
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        Box::pin(async move {
            // Intentionally ignore `req.api_key_override` (matches CodexProvider): prevents
            // Gemini keys or `PROXY_PLACEHOLDER_API_KEY` from leaking to Ollama.
            let (model, effort, is_streaming) =
                parse_gemini_ollama_target_for_mode(&req.path_and_query, self.mode)?;
            let translate_opts = match self.mode {
                OllamaMode::Cloud => OllamaRequestTranslateOptions {
                    effort,
                    thinking_override: None,
                    num_ctx: None,
                    allow_structured_outputs: false,
                },
                OllamaMode::Local => OllamaRequestTranslateOptions {
                    effort,
                    thinking_override: Some(self.local_catalog.thinking_support_for(&model)),
                    num_ctx: self.num_ctx,
                    allow_structured_outputs: true,
                },
            };
            let translated = translate_gemini_to_ollama_request_with_options(
                &model,
                &req.body,
                is_streaming,
                translate_opts,
            )?;
            let ollama_body = Bytes::from(serde_json::to_vec(&translated).map_err(|_| {
                ProviderError::InvalidRequest(
                    "failed to serialize translated Ollama request".to_string(),
                )
            })?);
            let auth_header = self.core.resolve_optional_bearer_header()?;
            let provider_label = self.name();

            let accept = if is_streaming {
                "application/x-ndjson"
            } else {
                "application/json"
            };

            tracing::debug!(
                provider = provider_label,
                base_url = %self.core.normalized_base_url,
                model = %model,
                is_streaming,
                body_len = ollama_body.len(),
                "forwarding Gemini request to Ollama Native /api/chat"
            );

            let wake_epoch = self.core.client.wake_detector().check_and_advance();
            #[cfg(feature = "dev-debug")]
            if crate::dev_debug::is_recording() {
                let mut headers_vec =
                    vec![("content-type", "application/json"), ("accept", accept)];
                if let Some(ref hv) = auth_header {
                    headers_vec.insert(
                        0,
                        ("authorization", hv.to_str().unwrap_or("Bearer <redacted>")),
                    );
                }
                crate::dev_debug::record_upstream_request(
                    provider_label,
                    "POST",
                    self.chat_url.as_str(),
                    headers_vec,
                    &ollama_body,
                    Some("application/json"),
                );
            }
            let response = send_with_connect_retry(
                || {
                    let mut builder = self
                        .core
                        .client
                        .client()
                        .post(self.chat_url.clone())
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ACCEPT, accept)
                        .body(ollama_body.clone());
                    if let Some(ref hv) = auth_header {
                        builder = builder.header(header::AUTHORIZATION, hv.clone());
                    }
                    builder
                },
                provider_label,
                &model,
                wake_epoch,
                self.connect_retry_delay(),
                self.core.timeout,
            )
            .await
            .map_err(|err| {
                let sanitized = match self.mode {
                    OllamaMode::Cloud => sanitize_ollama_reqwest_error(err.error),
                    OllamaMode::Local => sanitize_local_ollama_reqwest_error(err.error),
                };
                #[cfg(feature = "dev-debug")]
                crate::dev_debug::record_upstream_error(&sanitized.to_string());
                sanitized
            })?;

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
                let (mapped_status, mut err_json) =
                    sanitize_ollama_error_json(status.as_u16(), &err_body);
                let forwarded_retry_after = if mapped_status == 429 || mapped_status == 503 {
                    let delay_ms = parse_retry_after_ms(retry_after.as_deref(), current_epoch_ms());
                    attach_retry_info(&mut err_json, delay_ms);
                    retry_after
                } else {
                    None
                };
                tracing::warn!(
                    base_url = %self.core.normalized_base_url,
                    model = %model,
                    is_streaming,
                    upstream_status = status.as_u16(),
                    mapped_status,
                    "Ollama upstream returned non-2xx response"
                );
                let payload = Bytes::from(serde_json::to_vec(&err_json).unwrap_or_else(|_| {
                    br#"{"error":{"code":503,"message":"Ollama upstream service error","status":"UNAVAILABLE"}}"#.to_vec()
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
                let ndjson_stream = NdjsonByteStream::new(raw_stream);
                let translator = OllamaNdjsonTranslator::new(&model);
                let sse_stream: ByteStream =
                    Box::pin(NdjsonToGeminiSseStream::new(ndjson_stream, translator));
                Ok(ForwardResponse {
                    status: 200,
                    content_type: Some("text/event-stream".to_string()),
                    retry_after: None,
                    stream: sse_stream,
                    extra_usage: None,
                })
            } else {
                #[cfg(feature = "dev-debug")]
                let debug_resp_headers =
                    crate::dev_debug::is_recording().then(|| response.headers().clone());
                let body = match read_bounded_body_strict(
                    response,
                    DEFAULT_MAX_UNARY_RESPONSE_BYTES,
                    "Ollama unary response",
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
                let (final_status, final_json) = translate_ollama_unary_response(&model, &body)?;
                let payload = Bytes::from(serde_json::to_vec(&final_json).map_err(|_| {
                    ProviderError::Upstream(
                        "failed to serialize translated Ollama unary response".to_string(),
                    )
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
            match self.mode {
                OllamaMode::Cloud => self
                    .quota_client()
                    .fetch_balance()
                    .await
                    .map(|_| ())
                    .map_err(OllamaQuotaError::into_provider_error),
                OllamaMode::Local => self
                    .discover_local_models(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT)
                    .await
                    .map(|_| ()),
            }
        })
    }

    fn list_models(
        &self,
        _api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        Box::pin(async move {
            if self.mode == OllamaMode::Local {
                let discovered = self
                    .discover_local_models(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT)
                    .await?;
                let models = discovered
                    .into_iter()
                    .map(|m| GeminiModelInfo {
                        name: format!("models/{}", m.id),
                        display_name: Some(m.display_name),
                        description: None,
                        input_token_limit: Some(
                            m.context_window.unwrap_or(FALLBACK_OLLAMA_CONTEXT_WINDOW),
                        ),
                        output_token_limit: Some(FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS),
                        supported_generation_methods: vec!["generateContent".to_string()],
                        thinking: Some(m.supports_thinking),
                    })
                    .collect();
                return Ok(GeminiModelList { models });
            }

            let timeout = self
                .core
                .timeout
                .min(Duration::from_secs(LIST_MODELS_TIMEOUT_SECS));
            let mut req = self
                .core
                .client
                .client()
                .get(self.tags_url.clone())
                .timeout(timeout)
                .header(header::ACCEPT, "application/json");

            match self.core.resolve_bearer_header() {
                Ok(auth_header) => {
                    req = req.header(header::AUTHORIZATION, auth_header);
                }
                Err(ProviderError::NotAuthenticated(_)) => {}
                Err(err) => return Err(err),
            }

            let response = req.send().await.map_err(sanitize_ollama_reqwest_error)?;
            if !response.status().is_success() {
                let code = response.status().as_u16();
                return Err(ProviderError::Upstream(format!(
                    "Ollama model discovery failed with HTTP {code}"
                )));
            }

            let body = read_bounded_body_strict(
                response,
                LIST_MODELS_BODY_LIMIT,
                "Ollama model discovery response",
            )
            .await?;

            parse_ollama_tags_list(&body)
        })
    }
}

pub fn parse_gemini_ollama_path(path_and_query: &str) -> Result<(String, bool), ProviderError> {
    let (model, _, is_streaming) = parse_gemini_ollama_target(path_and_query)?;
    Ok((model, is_streaming))
}

pub(crate) fn parse_gemini_ollama_target(
    path_and_query: &str,
) -> Result<(String, Option<RoutingEffort>, bool), ProviderError> {
    parse_gemini_ollama_target_for_mode(path_and_query, OllamaMode::Cloud)
}

pub(crate) fn parse_gemini_ollama_target_for_mode(
    path_and_query: &str,
    mode: OllamaMode,
) -> Result<(String, Option<RoutingEffort>, bool), ProviderError> {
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

    // Validate `:action` FIRST so colon-tagged models like `gemma4:31b` without an action
    // fail on unsupported action `"31b"` instead of splitting the model tag.
    let is_streaming = match action {
        "streamGenerateContent" => true,
        "generateContent" => false,
        _ => {
            return Err(ProviderError::InvalidPath(
                "unsupported action for Ollama; only :streamGenerateContent and :generateContent are supported"
                    .to_string(),
            ));
        }
    };

    let routed = parse_routing_slug(model).map_err(|_| {
        ProviderError::InvalidPath("unsupported or invalid Ollama model".to_string())
    })?;
    let expected_provider = match mode {
        OllamaMode::Cloud => ProviderId::Ollama,
        OllamaMode::Local => ProviderId::OllamaLocal,
    };
    if routed.target.provider != expected_provider {
        return Err(ProviderError::InvalidPath(
            "unsupported Ollama model".to_string(),
        ));
    }
    let upstream_model = match mode {
        OllamaMode::Cloud => {
            if model.starts_with("ollama--") {
                validate_ollama_model_syntax(&routed.target.upstream_model).map_err(|_| {
                    ProviderError::InvalidPath("unsupported or invalid Ollama model".to_string())
                })?;
            }
            resolve_ollama_upstream_model(&routed.target.upstream_model).into_owned()
        }
        OllamaMode::Local => {
            validate_ollama_local_model_id(&routed.target.upstream_model).map_err(|_| {
                ProviderError::InvalidPath("unsupported or invalid Local Ollama model".to_string())
            })?;
            routed.target.upstream_model
        }
    };

    Ok((upstream_model, routed.effort, is_streaming))
}

pub fn curated_ollama_models_list() -> GeminiModelList {
    let models = CURATED_OLLAMA_MODELS
        .iter()
        .map(|m| GeminiModelInfo {
            name: format!("models/{}", m.id),
            display_name: Some(m.display_name.to_string()),
            description: None,
            input_token_limit: Some(m.context_window),
            output_token_limit: Some(m.max_output_tokens),
            supported_generation_methods: vec!["generateContent".to_string()],
            thinking: Some(m.thinking != OllamaThinkingSupport::None),
        })
        .collect();
    GeminiModelList { models }
}

fn parse_ollama_tags_list(body: &[u8]) -> Result<GeminiModelList, ProviderError> {
    #[derive(Deserialize)]
    struct TagsResponse {
        #[serde(default)]
        models: Vec<TagEntry>,
    }

    #[derive(Deserialize)]
    struct TagEntry {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        capabilities: Option<Vec<String>>,
    }

    let parsed: TagsResponse = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream("Ollama model discovery returned invalid JSON".to_string())
    })?;

    let curated_order: HashMap<&'static str, usize> = CURATED_OLLAMA_MODELS
        .iter()
        .enumerate()
        .map(|(idx, m)| (m.id, idx))
        .collect();

    let mut seen = HashSet::new();
    let mut curated_entries: Vec<(usize, GeminiModelInfo)> = Vec::new();
    let mut extra_entries: Vec<(String, GeminiModelInfo)> = Vec::new();

    for entry in parsed.models {
        let raw_id = entry
            .model
            .as_deref()
            .or(entry.name.as_deref())
            .map(str::trim)
            .unwrap_or("");
        if raw_id.is_empty() || !is_ollama_model(raw_id) {
            continue;
        }
        if let Some(ref caps) = entry.capabilities
            && !caps.is_empty()
            && !caps.iter().any(|c| c.eq_ignore_ascii_case("completion"))
        {
            continue;
        }
        let curated_match = find_curated_ollama_model(raw_id);
        let dedup_key = curated_match.map(|c| c.id).unwrap_or(raw_id);
        if !seen.insert(dedup_key.to_string()) {
            continue;
        }

        if let Some(curated) = curated_match {
            let info = GeminiModelInfo {
                name: format!("models/{}", curated.id),
                display_name: Some(curated.display_name.to_string()),
                description: None,
                input_token_limit: Some(curated.context_window),
                output_token_limit: Some(curated.max_output_tokens),
                supported_generation_methods: vec!["generateContent".to_string()],
                thinking: Some(curated.thinking != OllamaThinkingSupport::None),
            };
            let idx = curated_order.get(curated.id).copied().unwrap_or(usize::MAX);
            curated_entries.push((idx, info));
        } else {
            let thinks = entry
                .capabilities
                .as_ref()
                .is_some_and(|caps| caps.iter().any(|c| c.eq_ignore_ascii_case("thinking")));
            let info = GeminiModelInfo {
                name: format!("models/{raw_id}"),
                display_name: Some(raw_id.to_string()),
                description: None,
                input_token_limit: Some(FALLBACK_OLLAMA_CONTEXT_WINDOW),
                output_token_limit: Some(FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS),
                supported_generation_methods: vec!["generateContent".to_string()],
                thinking: Some(thinks),
            };
            extra_entries.push((raw_id.to_string(), info));
        }
    }

    curated_entries.sort_by_key(|(idx, _)| *idx);
    extra_entries.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut models = Vec::with_capacity(curated_entries.len() + extra_entries.len());
    models.extend(curated_entries.into_iter().map(|(_, info)| info));
    models.extend(extra_entries.into_iter().map(|(_, info)| info));

    Ok(GeminiModelList { models })
}

fn normalize_ollama_base_url(raw: &str) -> Result<(Url, String, String), ProviderError> {
    validate_upstream_url(raw).map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;

    let parsed = Url::parse(raw)
        .map_err(|err| ProviderError::InvalidConfig(format!("malformed Ollama base URL: {err}")))?;
    if !matches!(parsed.origin(), Origin::Tuple(..)) {
        return Err(ProviderError::InvalidConfig(
            "Ollama base URL must have a tuple origin".to_string(),
        ));
    }

    let origin = parsed.origin().ascii_serialization();
    let mut base_path = parsed.path().trim_end_matches('/');
    loop {
        if let Some(stripped) = base_path.strip_suffix("/api") {
            base_path = stripped.trim_end_matches('/');
        } else if let Some(stripped) = base_path.strip_suffix("/v1") {
            base_path = stripped.trim_end_matches('/');
        } else {
            break;
        }
    }

    let normalized_str = format!("{origin}{base_path}");
    let normalized = Url::parse(&normalized_str).map_err(|_| {
        ProviderError::InvalidConfig("normalized Ollama base URL failed re-parse".to_string())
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
            "Ollama base URL normalization invariant failed".to_string(),
        ));
    }

    Ok((normalized, normalized_str, base_path.to_string()))
}

pub(super) fn build_ollama_endpoint_url(
    base_url: &Url,
    normalized_base_url: &str,
    normalized_base_path: &str,
    suffix: &str,
    query: Option<&str>,
) -> Result<Url, ProviderError> {
    let expected_path = format!("{normalized_base_path}{suffix}");
    let candidate = match query {
        Some(q) => format!("{normalized_base_url}{suffix}?{q}"),
        None => format!("{normalized_base_url}{suffix}"),
    };
    let parsed = Url::parse(&candidate).map_err(|_| {
        ProviderError::InvalidConfig("Ollama endpoint URL failed canonical parse".to_string())
    })?;

    if parsed.scheme() != base_url.scheme()
        || parsed.host_str() != base_url.host_str()
        || parsed.port_or_known_default() != base_url.port_or_known_default()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != expected_path
        || parsed.query() != query
    {
        return Err(ProviderError::InvalidConfig(
            "Ollama endpoint URL failed post-parse equivalence check".to_string(),
        ));
    }

    Ok(parsed)
}

pub(super) fn sanitize_ollama_reqwest_error(err: reqwest::Error) -> ProviderError {
    let sanitized = err.without_url();
    if sanitized.is_timeout() {
        ProviderError::Upstream("upstream Ollama request timed out".to_string())
    } else if sanitized.is_connect() {
        ProviderError::Upstream("failed to connect to upstream Ollama".to_string())
    } else {
        ProviderError::Upstream(format!(
            "upstream Ollama transport error: {}",
            format_sanitized_reqwest_error(&sanitized)
        ))
    }
}

pub(super) fn sanitize_local_ollama_reqwest_error(err: reqwest::Error) -> ProviderError {
    let sanitized = err.without_url();
    if sanitized.is_timeout() {
        ProviderError::Upstream(
            "Local Ollama request timed out — verify Ollama is running".to_string(),
        )
    } else if sanitized.is_connect() {
        ProviderError::Upstream("Ollama Local unreachable — verify Ollama is running".to_string())
    } else {
        ProviderError::Upstream(format!(
            "Local Ollama transport error: {}",
            format_sanitized_reqwest_error(&sanitized)
        ))
    }
}

async fn fetch_local_show_best_effort(
    client: &reqwest::Client,
    show_url: &Url,
    model_id: &str,
    timeout: Duration,
) -> Option<super::local_catalog::LocalOllamaShowMetadata> {
    let payload = serde_json::to_vec(&json!({ "model": model_id })).ok()?;
    let resp = client
        .post(show_url.clone())
        .timeout(timeout)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json")
        .body(payload)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = read_bounded_body_strict(
        resp,
        MAX_LOCAL_OLLAMA_SHOW_BODY_BYTES,
        "Local Ollama /api/show response",
    )
    .await
    .ok()?;
    parse_local_ollama_show_response(&body).ok()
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

pub(super) async fn read_bounded_body_strict(
    mut response: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, ProviderError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(sanitize_ollama_reqwest_error)?
    {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ProviderError::Upstream(format!(
                "{label} exceeded size limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn single_bytes_stream(bytes: Bytes) -> ByteStream {
    Box::pin(futures_util::stream::once(async move { Ok(bytes) }))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Mutex;

    use axum::Router;
    use axum::body::{Body, Bytes};
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use companion_core::{MemoryAuthStore, PROXY_PLACEHOLDER_API_KEY, SecretString};
    use futures_util::StreamExt;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn normalizes_base_url_stripping_api_and_v1_and_enforces_s3() {
        let p1 = OllamaProvider::new("https://ollama.com/", None, 30).unwrap();
        assert_eq!(p1.normalized_base_url(), "https://ollama.com");

        let p2 = OllamaProvider::new("https://ollama.com/api/", None, 30).unwrap();
        assert_eq!(p2.normalized_base_url(), "https://ollama.com");

        let p3 = OllamaProvider::new("https://ollama.com/v1", None, 30).unwrap();
        assert_eq!(p3.normalized_base_url(), "https://ollama.com");

        let p4 = OllamaProvider::new("https://ollama.com/custom", None, 30).unwrap();
        assert_eq!(p4.normalized_base_url(), "https://ollama.com/custom");

        assert!(matches!(
            OllamaProvider::new("http://example.com", None, 30),
            Err(ProviderError::InvalidConfig(_))
        ));
        assert!(matches!(
            OllamaProvider::new("https://user:pass@ollama.com", None, 30),
            Err(ProviderError::InvalidConfig(_))
        ));
    }

    #[tokio::test]
    async fn rejects_zero_timeout_and_quarantines_placeholder_api_key() {
        assert!(matches!(
            OllamaProvider::new("https://ollama.com", None, 0),
            Err(ProviderError::InvalidConfig(_))
        ));

        let unconfigured = OllamaProvider::new(
            "http://127.0.0.1:9",
            Some(PROXY_PLACEHOLDER_API_KEY.into()),
            5,
        )
        .unwrap();
        assert!(matches!(
            unconfigured.health_check().await,
            Err(ProviderError::NotAuthenticated(_))
        ));

        let req = ForwardRequest {
            path_and_query: "/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: Some("AIzaFakeOverride12345678901234567890".into()),
            conversation_id: None,
        };
        assert!(matches!(
            unconfigured.forward_gemini(req).await,
            Err(ProviderError::NotAuthenticated(_))
        ));
    }

    #[test]
    fn parse_gemini_ollama_path_protects_colon_tags_and_rejects_missing_action() {
        assert_eq!(
            parse_gemini_ollama_path("/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse")
                .unwrap(),
            ("kimi-k3.1-pro".into(), true)
        );
        assert_eq!(
            parse_gemini_ollama_path("/v1beta/models/gemma4:31b:streamGenerateContent").unwrap(),
            ("gemma4:31b".into(), true)
        );
        assert_eq!(
            parse_gemini_ollama_path("/v1beta/models/deepseek-v4-pro:0813:generateContent")
                .unwrap(),
            ("deepseek-v4-pro:0813".into(), false)
        );
        assert_eq!(
            parse_gemini_ollama_path("/v1beta/models/gpt-oss:120b:generateContent").unwrap(),
            ("gpt-oss:120b".into(), false)
        );

        for bad in [
            "/v1beta/models/gemma4:31b",
            "/v1beta/models/gemma4:31b:countTokens",
            "/v1beta/models/gemma4::31b:streamGenerateContent",
            "/v1beta/models/gpt-6.2-sol:streamGenerateContent",
            "/v1beta/models/gemini-4-hydrogen:streamGenerateContent",
        ] {
            assert!(
                matches!(
                    parse_gemini_ollama_path(bad),
                    Err(ProviderError::InvalidPath(_))
                ),
                "expected InvalidPath for {bad}"
            );
        }
    }

    #[tokio::test]
    async fn auth_store_dynamic_load_and_debug_redaction() {
        let store = Arc::new(MemoryAuthStore::default());
        let cfg = OllamaConfig {
            base_url: "http://127.0.0.1:9".into(),
            ..OllamaConfig::default()
        };
        let provider = OllamaProvider::from_config_and_auth_store(&cfg, store.clone()).unwrap();
        assert!(matches!(
            provider.health_check().await,
            Err(ProviderError::NotAuthenticated(_))
        ));

        let secret = "ollama_super_secret_key_value_999";
        store
            .save_ollama(&OllamaCredentials::new(SecretString::new(secret)))
            .unwrap();
        let debug_str = format!("{provider:?}");
        assert!(!debug_str.contains(secret));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn health_check_uses_balance_and_maps_401_403_429_500() {
        let status_code = Arc::new(Mutex::new(StatusCode::UNAUTHORIZED));
        let sc = status_code.clone();

        let app = Router::new()
            .route(
                "/api/tags",
                get(|| async { (StatusCode::OK, r#"{"models":[]}"#) }),
            )
            .route(
                "/api/balance",
                get(move || {
                    let sc = sc.clone();
                    async move {
                        let code = *sc.lock().unwrap();
                        if code == StatusCode::OK {
                            (
                                StatusCode::OK,
                                r#"{"included":{"balance_usd":10.0,"allowance_usd":20.0}}"#,
                            )
                        } else {
                            (code, r#"{"error":"status"}"#)
                        }
                    }
                }),
            );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let provider =
            OllamaProvider::new(format!("http://{addr}"), Some("ollama_valid_key".into()), 5)
                .unwrap();

        // /api/tags returns 200, but /api/balance returns 401 -> MUST fail NotAuthenticated!
        assert!(matches!(
            provider.health_check().await,
            Err(ProviderError::NotAuthenticated(_))
        ));

        *status_code.lock().unwrap() = StatusCode::OK;
        provider.health_check().await.expect("200 balance passes");

        *status_code.lock().unwrap() = StatusCode::FORBIDDEN;
        assert!(matches!(
            provider.health_check().await,
            Err(ProviderError::Upstream(_))
        ));

        *status_code.lock().unwrap() = StatusCode::TOO_MANY_REQUESTS;
        assert!(matches!(
            provider.health_check().await,
            Err(ProviderError::Upstream(_))
        ));

        *status_code.lock().unwrap() = StatusCode::INTERNAL_SERVER_ERROR;
        assert!(matches!(
            provider.health_check().await,
            Err(ProviderError::Upstream(_))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn list_models_parses_tags_annotates_curated_thinking_and_excludes_non_chat() {
        let app = Router::new().route(
            "/api/tags",
            get(|| async {
                (
                    StatusCode::OK,
                    json!({
                        "models": [
                            { "name": "qwen3-coder:480b", "capabilities": ["completion"] },
                            { "name": "clef:27b", "capabilities": ["decision", "vision"] },
                            { "name": "mistral-large-4", "capabilities": ["completion", "thinking"] },
                            { "name": "gemma4:31b", "capabilities": ["completion"] },
                            { "name": "gpt-oss:120b", "capabilities": ["completion", "thinking"] }
                        ]
                    })
                    .to_string(),
                )
            }),
        );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let provider = OllamaProvider::new(format!("http://{addr}"), None, 5).unwrap();
        let list = provider.list_models(None).await.expect("list_models");
        let names: Vec<&str> = list.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "models/gemma4:31b",
                "models/gpt-oss:120b",
                "models/mistral-large-4",
                "models/qwen3-coder:480b",
            ]
        );
        // Authoritative /api/show says mistral-large-4 does not support thinking despite /api/tags
        assert_eq!(list.models[0].input_token_limit, Some(262_144));
        assert_eq!(list.models[2].thinking, Some(false));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forward_gemini_streaming_unary_and_redirect_policy() {
        let captured_auth = Arc::new(Mutex::new(Vec::<String>::new()));
        let auth_cap = captured_auth.clone();
        let redirect_mode = Arc::new(Mutex::new(false));
        let redir = redirect_mode.clone();

        let app = Router::new().route(
            "/api/chat",
            post(move |headers: HeaderMap, body: Bytes| {
                let auth_cap = auth_cap.clone();
                let redir = redir.clone();
                async move {
                    if *redir.lock().unwrap() {
                        return Response::builder()
                            .status(StatusCode::FOUND)
                            .header(header::LOCATION, "https://evil.example.com/steal")
                            .body(Body::empty())
                            .unwrap();
                    }
                    if let Some(auth) = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                    {
                        auth_cap.lock().unwrap().push(auth.to_string());
                    }
                    let req: Value = serde_json::from_slice(&body).unwrap();
                    if req["stream"].as_bool() == Some(true) {
                        let ndjson = concat!(
                            "{\"model\":\"kimi-k3.1-pro\",\"message\":{\"role\":\"assistant\",\"content\":\"hello \"},\"done\":false}\n",
                            "{\"model\":\"kimi-k3.1-pro\",\"message\":{\"role\":\"assistant\",\"content\":\"world\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":10,\"eval_count\":5}\n"
                        );
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/x-ndjson")],
                            ndjson,
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({
                                "model": "kimi-k3.1-pro",
                                "message": { "role": "assistant", "content": "unary ok" },
                                "done": true,
                                "done_reason": "stop",
                                "prompt_eval_count": 7,
                                "eval_count": 3
                            })
                            .to_string(),
                        )
                            .into_response()
                    }
                }
            }),
        );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let provider = OllamaProvider::new(
            format!("http://{addr}"),
            Some("ollama_real_test_key".into()),
            5,
        )
        .unwrap();

        let stream_resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse".into(),
                body: Bytes::from_static(
                    br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ),
                content_type: Some("application/json".into()),
                api_key_override: Some("AIzaIgnoredGeminiKey123456789012345".into()),
                conversation_id: None,
            })
            .await
            .expect("stream forward");
        assert_eq!(stream_resp.status, 200);
        assert_eq!(
            stream_resp.content_type.as_deref(),
            Some("text/event-stream")
        );
        let frames: Vec<Bytes> = stream_resp
            .stream
            .map(|r| r.expect("frame ok"))
            .collect()
            .await;
        assert_eq!(frames.len(), 2);

        let unary_resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/kimi-k3.1-pro:generateContent".into(),
                body: Bytes::from_static(
                    br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ),
                content_type: Some("application/json".into()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("unary forward");
        assert_eq!(unary_resp.status, 200);
        let unary_bytes = unary_resp
            .stream
            .map(|r| r.expect("unary ok"))
            .collect::<Vec<_>>()
            .await
            .concat();
        let unary_val: Value = serde_json::from_slice(&unary_bytes).unwrap();
        assert_eq!(
            unary_val["candidates"][0]["content"]["parts"][0]["text"],
            "unary ok"
        );
        assert_eq!(unary_val["usageMetadata"]["totalTokenCount"], 10);

        {
            let auths = captured_auth.lock().unwrap();
            assert_eq!(
                auths.as_slice(),
                &["Bearer ollama_real_test_key", "Bearer ollama_real_test_key"]
            );
        }

        // Policy::none() must not follow 302 redirects
        *redirect_mode.lock().unwrap() = true;
        let redir_resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/kimi-k3.1-pro:generateContent".into(),
                body: Bytes::from_static(
                    br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ),
                content_type: Some("application/json".into()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("returns sanitized 502 instead of following redirect");
        assert_eq!(redir_resp.status, 502);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forward_gemini_sanitizes_non_2xx_and_200_error_without_secret_leakage() {
        let mode = Arc::new(Mutex::new("401"));
        let mode_ref = mode.clone();

        let app = Router::new().route(
            "/api/chat",
            post(move || {
                let mode_ref = mode_ref.clone();
                async move {
                    match *mode_ref.lock().unwrap() {
                        "401" => (
                            StatusCode::UNAUTHORIZED,
                            r#"{"error":"invalid token ollama_secret_abc123"}"#,
                        )
                            .into_response(),
                        "429" => (
                            StatusCode::TOO_MANY_REQUESTS,
                            r#"{"error":"rate limit AIzaFakeSecret999"}"#,
                        )
                            .into_response(),
                        _ => (
                            StatusCode::OK,
                            r#"{"error":"runner crash ollama_secret_abc123"}"#,
                        )
                            .into_response(),
                    }
                }
            }),
        );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let provider =
            OllamaProvider::new(format!("http://{addr}"), Some("ollama_test_key".into()), 5)
                .unwrap();

        for (m, expected_status) in [("401", 401), ("429", 429), ("200-err", 502)] {
            *mode.lock().unwrap() = m;
            let resp = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/kimi-k3.1-pro:generateContent".into(),
                    body: Bytes::from_static(
                        br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                    ),
                    content_type: Some("application/json".into()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect("sanitized response");
            assert_eq!(resp.status, expected_status);
            let bytes = resp
                .stream
                .map(|r| r.expect("ok"))
                .collect::<Vec<_>>()
                .await
                .concat();
            let text = String::from_utf8(bytes).unwrap();
            assert!(!text.contains("ollama_secret_abc123"));
            assert!(!text.contains("AIzaFakeSecret999"));
        }
    }

    #[test]
    fn parse_gemini_ollama_target_handles_canonical_cross_provider_and_legacy_paths() {
        assert_eq!(
            parse_gemini_ollama_target(
                "/v1beta/models/ollama--gemma4~c31b~eon:streamGenerateContent?alt=sse"
            )
            .unwrap(),
            ("gemma4:31b".to_string(), Some(RoutingEffort::On), true)
        );
        assert_eq!(
            parse_gemini_ollama_target("/v1beta/models/ollama--gpt-6.2-sol:generateContent")
                .unwrap(),
            ("gpt-6.2-sol".to_string(), None, false)
        );
        assert_eq!(
            parse_gemini_ollama_path("/v1beta/models/ollama--gemma4~c31b~eoff:generateContent")
                .unwrap(),
            ("gemma4:31b".to_string(), false)
        );
        assert_eq!(
            parse_gemini_ollama_target("/v1beta/models/gemma4:31b:streamGenerateContent").unwrap(),
            ("gemma4:31b".to_string(), None, true)
        );
        assert_eq!(
            parse_gemini_ollama_target(
                "/v1beta/models/ollama--deepseek-v4.1-flash~ehigh:streamGenerateContent?alt=sse"
            )
            .unwrap(),
            (
                "deepseek-v4.1-flash:1214".to_string(),
                Some(RoutingEffort::High),
                true
            )
        );
        assert_eq!(
            parse_gemini_ollama_target(
                "/v1beta/models/ollama--deepseek-v4.1-flash~c1017~elow:generateContent"
            )
            .unwrap(),
            (
                "deepseek-v4.1-flash:1214".to_string(),
                Some(RoutingEffort::Low),
                false
            )
        );
        assert_eq!(
            parse_gemini_ollama_target("/v1beta/models/deepseek-v4.1-flash:generateContent")
                .unwrap(),
            ("deepseek-v4.1-flash:1214".to_string(), None, false)
        );

        for bad in [
            "/v1beta/models/ollama--bad~z:generateContent",
            "/v1beta/models/codex--gpt-6.2-sol:generateContent",
            "/v1beta/models/gpt-6.2-sol:generateContent",
            "/v1beta/models/gemini-4-hydrogen:generateContent",
        ] {
            assert!(
                parse_gemini_ollama_target(bad).is_err(),
                "expected error for {bad}"
            );
        }
    }
}
