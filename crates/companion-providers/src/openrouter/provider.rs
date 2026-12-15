use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use companion_core::{
    AuthStore, CURATED_OPENROUTER_MODELS, FALLBACK_OPENROUTER_CONTEXT_WINDOW,
    FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS, OpenRouterConfig, OpenRouterCredentials, ProviderId,
    SecretString, WakeDetector, is_placeholder_api_key, is_printable_ascii_with_space,
    openrouter_to_proxy_slug, parse_routing_slug,
};
use http::header::{HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use url::Url;

use super::catalog::{OpenRouterCatalogCache, OpenRouterCatalogPriceObserver, OpenRouterModelInfo};
use super::key_info::{OpenRouterKeyInfo, fetch_openrouter_key_info_with_retry_delay};
use crate::chat_completions::{
    CHAT_THOUGHT_SIGNATURE_PREFIX, ChatCompletionAdapter, ChatCompletionDialect, MaxTokensField,
    ReasoningRequestFormat, ResolvedChatModel, UsageCostObserver,
};
use crate::http_client::PRECOMMIT_CONNECT_RETRY_DELAY;
use crate::{
    BoxFuture, ForwardRequest, ForwardResponse, GeminiModelInfo, GeminiModelList, ProviderAdapter,
    ProviderError,
};

/// S3-safe `HTTP-Referer` attribution header sent to OpenRouter.
pub const OPENROUTER_HTTP_REFERER: &str = "https://github.com/Jacksunwei/agy-companion";
/// S3-safe `X-Title` attribution header sent to OpenRouter.
pub const OPENROUTER_X_TITLE: &str = "Antigravity Companion";

const OPENROUTER_NOT_AUTHENTICATED_MSG: &str =
    "OpenRouter API key is not configured — add it in Antigravity Companion settings";

#[derive(Clone)]
pub(crate) enum OpenRouterAuthSource {
    Static(Option<OpenRouterCredentials>),
    Store(Arc<dyn AuthStore>),
}

impl OpenRouterAuthSource {
    fn from_static_creds(creds: Option<&OpenRouterCredentials>) -> Result<Self, ProviderError> {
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

    fn from_raw_api_key(api_key: Option<String>) -> Result<Self, ProviderError> {
        let Some(raw) = api_key else {
            return Ok(Self::Static(None));
        };
        if !is_printable_ascii_with_space(raw.as_bytes()) {
            return Err(ProviderError::InvalidConfig(
                "OpenRouter API key must contain only printable ASCII characters".to_string(),
            ));
        }
        let trimmed = raw.trim_matches(' ');
        if trimmed.is_empty() || is_placeholder_api_key(trimmed) {
            return Ok(Self::Static(None));
        }
        let creds = OpenRouterCredentials::parse(trimmed)
            .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
        Ok(Self::Static(Some(creds)))
    }

    pub(crate) fn resolve_bearer_secret(&self) -> Result<SecretString, ProviderError> {
        let creds_opt = match self {
            Self::Static(c) => c.clone(),
            Self::Store(store) => store
                .load_openrouter()
                .map_err(|err| ProviderError::AuthStore(err.to_string()))?,
        };
        let Some(creds) = creds_opt else {
            return Err(ProviderError::NotAuthenticated(
                OPENROUTER_NOT_AUTHENTICATED_MSG.to_string(),
            ));
        };
        if creds.validate().is_err() {
            return Err(ProviderError::NotAuthenticated(
                OPENROUTER_NOT_AUTHENTICATED_MSG.to_string(),
            ));
        }
        Ok(creds.api_key)
    }

    fn api_key_hint(&self) -> Option<String> {
        match self {
            Self::Static(Some(creds)) => creds.api_key_hint(),
            Self::Static(None) => None,
            Self::Store(_) => Some("<AuthStore>".to_string()),
        }
    }
}

/// OpenRouter-specific [`ChatCompletionDialect`] composing [`ChatCompletionAdapter`].
#[derive(Clone)]
pub struct OpenRouterDialect {
    auth: OpenRouterAuthSource,
    usage_cost_observer: Option<Arc<dyn UsageCostObserver>>,
    zdr_only: bool,
}

impl ChatCompletionDialect for OpenRouterDialect {
    fn provider_name(&self) -> &'static str {
        "openrouter"
    }

    fn provider_display_name(&self) -> &'static str {
        "OpenRouter"
    }

    fn completions_path(&self) -> &'static str {
        "/chat/completions"
    }

    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-or-"
    }

    fn thought_signature_prefix(&self) -> &'static str {
        CHAT_THOUGHT_SIGNATURE_PREFIX
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        let routed = parse_routing_slug(url_model).map_err(|_| {
            ProviderError::InvalidPath("unsupported or invalid OpenRouter model slug".to_string())
        })?;
        if routed.target.provider != ProviderId::OpenRouter {
            return Err(ProviderError::InvalidPath(
                "unsupported or invalid OpenRouter model slug".to_string(),
            ));
        }
        let upstream =
            companion_core::resolve_openrouter_upstream_model(&routed.target.upstream_model)
                .into_owned();
        Ok(ResolvedChatModel {
            upstream_model: upstream.clone(),
            canonical_model: upstream,
            effort_override: routed.effort,
        })
    }

    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError> {
        self.auth.resolve_bearer_secret().map(Some)
    }

    fn extra_headers(&self) -> Vec<(HeaderName, HeaderValue)> {
        vec![
            (
                HeaderName::from_static("http-referer"),
                HeaderValue::from_static(OPENROUTER_HTTP_REFERER),
            ),
            (
                HeaderName::from_static("x-title"),
                HeaderValue::from_static(OPENROUTER_X_TITLE),
            ),
        ]
    }

    fn max_tokens_field(&self) -> MaxTokensField {
        MaxTokensField::MaxTokens
    }

    fn send_stream_options_include_usage(&self) -> bool {
        true
    }

    fn reasoning_request_format(&self, _upstream_model: &str) -> ReasoningRequestFormat {
        ReasoningRequestFormat::OpenRouterObject
    }

    fn supports_reasoning_details_roundtrip(&self, _upstream_model: &str) -> bool {
        true
    }

    fn customize_request_body(&self, body: &mut Map<String, Value>, _resolved: &ResolvedChatModel) {
        // Request exact per-call USD cost (`usage.cost` & `usage.cost_details.upstream_inference_cost`).
        body.insert("usage".to_string(), json!({ "include": true }));
        if self.zdr_only {
            body.insert(
                "provider".to_string(),
                json!({ "zdr": true, "data_collection": "deny" }),
            );
        }
    }

    fn usage_cost_observer(&self) -> Option<Arc<dyn UsageCostObserver>> {
        self.usage_cost_observer.clone()
    }

    fn not_found_error_hint(&self) -> Option<&'static str> {
        self.zdr_only.then_some(
            "Zero Data Retention is enabled — this model may have no eligible ZDR endpoint for your account",
        )
    }
}

/// OpenRouter backend provider composing [`ChatCompletionAdapter<OpenRouterDialect>`],
/// [`OpenRouterCatalogCache`], and `GET /api/v1/key` status lookups.
pub struct OpenRouterProvider {
    adapter: ChatCompletionAdapter<OpenRouterDialect>,
    catalog_cache: OpenRouterCatalogCache,
    key_url: Url,
    #[cfg(test)]
    connect_retry_delay: Duration,
}

impl fmt::Debug for OpenRouterProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenRouterProvider")
            .field("base_url", &self.adapter.normalized_base_url())
            .field("timeout_secs", &self.adapter.timeout().as_secs())
            .field("zdr_only", &self.zdr_only())
            .field("api_key", &self.adapter.dialect().auth.api_key_hint())
            .finish_non_exhaustive()
    }
}

impl OpenRouterProvider {
    pub fn from_config(
        config: &OpenRouterConfig,
        creds: Option<&OpenRouterCredentials>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_with_wake_detector(config, creds, Arc::new(WakeDetector::new()))
    }

    pub fn from_config_with_wake_detector(
        config: &OpenRouterConfig,
        creds: Option<&OpenRouterCredentials>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let auth = OpenRouterAuthSource::from_static_creds(creds)?;
        Self::build(
            config.base_url.as_str(),
            auth,
            Duration::from_secs(config.timeout_secs),
            wake_detector,
            config.zdr_only,
        )
    }

    pub fn from_config_with_timeout(
        config: &OpenRouterConfig,
        creds: Option<&OpenRouterCredentials>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let auth = OpenRouterAuthSource::from_static_creds(creds)?;
        Self::build(
            config.base_url.as_str(),
            auth,
            timeout,
            Arc::new(WakeDetector::new()),
            config.zdr_only,
        )
    }

    pub fn from_config_and_auth_store(
        config: &OpenRouterConfig,
        auth_store: Arc<dyn AuthStore>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_and_auth_store_with_timeout(
            config,
            auth_store,
            Duration::from_secs(config.timeout_secs),
        )
    }

    pub fn from_config_and_auth_store_with_timeout(
        config: &OpenRouterConfig,
        auth_store: Arc<dyn AuthStore>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::build(
            config.base_url.as_str(),
            OpenRouterAuthSource::Store(auth_store),
            timeout,
            Arc::new(WakeDetector::new()),
            config.zdr_only,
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
        let auth = OpenRouterAuthSource::from_raw_api_key(api_key)?;
        Self::build(
            &base_url.into(),
            auth,
            timeout,
            Arc::new(WakeDetector::new()),
            false,
        )
    }

    fn build(
        raw_base_url: &str,
        auth: OpenRouterAuthSource,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
        zdr_only: bool,
    ) -> Result<Self, ProviderError> {
        let dialect = OpenRouterDialect {
            auth: auth.clone(),
            usage_cost_observer: None,
            zdr_only,
        };
        let adapter = ChatCompletionAdapter::new(raw_base_url, dialect, timeout, wake_detector)?;
        let models_url = adapter.endpoint_url("/models")?;
        let zdr_url = adapter.endpoint_url("/endpoints/zdr")?;
        let key_url = adapter.endpoint_url("/key")?;
        let catalog_cache = OpenRouterCatalogCache::new(
            adapter.client().clone(),
            models_url,
            zdr_url,
            auth,
            timeout,
            None,
        );

        Ok(Self {
            adapter,
            catalog_cache,
            key_url,
            #[cfg(test)]
            connect_retry_delay: PRECOMMIT_CONNECT_RETRY_DELAY,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_connect_retry_delay(mut self, delay: Duration) -> Self {
        self.connect_retry_delay = delay;
        self.adapter = self.adapter.with_connect_retry_delay(delay);
        self.catalog_cache = self.catalog_cache.with_connect_retry_delay(delay);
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

    /// Attaches a pure non-SQLite [`UsageCostObserver`] fired once per completed response.
    pub fn with_usage_cost_observer(mut self, observer: Arc<dyn UsageCostObserver>) -> Self {
        self.adapter.dialect_mut().usage_cost_observer = Some(observer);
        self
    }

    /// Attaches a pure non-SQLite [`OpenRouterCatalogPriceObserver`] fired on `/models` refresh.
    pub fn with_catalog_price_observer(
        mut self,
        observer: Arc<dyn OpenRouterCatalogPriceObserver>,
    ) -> Self {
        self.catalog_cache = self.catalog_cache.with_price_observer(observer);
        self
    }

    /// Enables or disables Tier 3 Zero Data Retention request-time enforcement
    /// (`provider: { zdr: true, data_collection: "deny" }`).
    pub fn with_zdr_only(mut self, zdr_only: bool) -> Self {
        self.adapter.dialect_mut().zdr_only = zdr_only;
        self
    }

    /// Returns whether Tier 3 Zero Data Retention request-time enforcement is active.
    pub fn zdr_only(&self) -> bool {
        self.adapter.dialect().zdr_only
    }

    pub fn with_credentials(
        mut self,
        creds: Option<OpenRouterCredentials>,
    ) -> Result<Self, ProviderError> {
        let auth = OpenRouterAuthSource::from_static_creds(creds.as_ref())?;
        self.adapter.dialect_mut().auth = auth.clone();
        self.catalog_cache.set_auth(auth);
        Ok(self)
    }

    pub fn normalized_base_url(&self) -> &str {
        self.adapter.normalized_base_url()
    }

    pub fn timeout(&self) -> Duration {
        self.adapter.timeout()
    }

    pub fn api_key_hint(&self) -> Option<String> {
        match &self.adapter.dialect().auth {
            OpenRouterAuthSource::Static(Some(creds)) => creds.api_key_hint(),
            OpenRouterAuthSource::Static(None) | OpenRouterAuthSource::Store(_) => None,
        }
    }

    #[cfg(test)]
    pub(super) fn dialect(&self) -> &OpenRouterDialect {
        self.adapter.dialect()
    }

    pub fn catalog_cache(&self) -> &OpenRouterCatalogCache {
        &self.catalog_cache
    }

    /// Fetches cached/refreshed OpenRouter catalog entries matching an optional substring filter.
    pub async fn list_catalog_models(
        &self,
        filter: Option<&str>,
    ) -> Result<Vec<OpenRouterModelInfo>, ProviderError> {
        self.catalog_cache.list_models(filter).await
    }

    /// Fetches live key spend, credit limit, and BYOK status from `GET <base_url>/key`.
    pub async fn fetch_key_info(&self) -> Result<OpenRouterKeyInfo, ProviderError> {
        let api_key = self.adapter.dialect().auth.resolve_bearer_secret()?;
        fetch_openrouter_key_info_with_retry_delay(
            self.adapter.client(),
            &self.key_url,
            &api_key,
            self.adapter.timeout(),
            self.connect_retry_delay(),
        )
        .await
    }
}

impl ProviderAdapter for OpenRouterProvider {
    fn name(&self) -> &'static str {
        "openrouter"
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        self.adapter.forward_gemini(req)
    }

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async move {
            let _ = self.fetch_key_info().await?;
            Ok(())
        })
    }

    fn list_models(
        &self,
        _api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        Box::pin(async move {
            let catalog = self.catalog_cache.get_or_refresh().await?;
            let models = catalog
                .into_iter()
                .map(|m| GeminiModelInfo {
                    name: format!("models/{}", openrouter_to_proxy_slug(&m.id, None)),
                    display_name: Some(m.name),
                    description: None,
                    input_token_limit: Some(
                        m.context_length
                            .unwrap_or(FALLBACK_OPENROUTER_CONTEXT_WINDOW),
                    ),
                    output_token_limit: Some(
                        m.max_output_tokens
                            .unwrap_or(FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS),
                    ),
                    supported_generation_methods: vec!["generateContent".to_string()],
                    thinking: Some(m.supports_reasoning),
                })
                .collect();
            Ok(GeminiModelList { models })
        })
    }
}

/// Builds the curated starter OpenRouter catalog as a `GeminiModelList` using proxy slugs.
pub fn curated_openrouter_models_list() -> GeminiModelList {
    let models = CURATED_OPENROUTER_MODELS
        .iter()
        .map(|m| GeminiModelInfo {
            name: format!("models/{}", openrouter_to_proxy_slug(m.id, None)),
            display_name: Some(m.display_name.to_string()),
            description: None,
            input_token_limit: Some(m.context_window),
            output_token_limit: Some(m.max_output_tokens),
            supported_generation_methods: vec!["generateContent".to_string()],
            thinking: Some(m.default_reasoning),
        })
        .collect();
    GeminiModelList { models }
}
