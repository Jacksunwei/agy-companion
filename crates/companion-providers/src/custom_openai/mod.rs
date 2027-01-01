pub mod deepseek_balance;
pub mod discovery;
pub mod url;

#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ::url::Url;
use companion_core::{
    AuthStore, CanonicalModelRef, ChatCompletionCapabilities, CustomEndpointConfig,
    CustomReasoningEchoField, FALLBACK_OPENROUTER_CONTEXT_WINDOW,
    FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS, FileStamp, MemoryAuthStore, ProviderId, SecretString,
    WakeDetector, is_placeholder_api_key, parse_routing_slug, try_encode_routing_slug,
    validate_custom_endpoint_id, validate_custom_session_id_header,
};
use http::header::{HeaderName, HeaderValue};

use crate::chat_completions::{
    ChatCompletionAdapter, ChatCompletionDialect, MaxTokensField, ReasoningRequestFormat,
    ResolvedChatModel,
};
use crate::{
    BoxFuture, ForwardRequest, ForwardResponse, GeminiModelInfo, GeminiModelList, ProviderAdapter,
    ProviderError,
};

pub use deepseek_balance::{
    DEFAULT_DEEPSEEK_BALANCE_TIMEOUT, DeepSeekBalanceSnapshot, DeepSeekCurrencyBalance,
    MAX_DEEPSEEK_BALANCE_BODY_BYTES, deepseek_balance_url, fetch_deepseek_balance,
    fetch_deepseek_balance_from_url, is_deepseek_balance_auth_error, is_deepseek_official_host,
};
pub use discovery::{
    CustomEndpointTestOutcome, CustomModelsDiscoveryOutcome, DEFAULT_CUSTOM_DISCOVERY_TIMEOUT,
    DiscoveredCustomModel, MAX_CUSTOM_DISCOVERY_BODY_BYTES, MAX_DISCOVERED_CUSTOM_MODELS,
    discover_custom_endpoint_models, test_custom_endpoint_connection,
};
pub use url::{normalize_custom_openai_base_url, normalize_custom_openai_base_url_str};

struct CachedCustomEndpointKey {
    stamp: FileStamp,
    key: Option<SecretString>,
}

fn load_custom_endpoint_key_cached(
    store: &dyn AuthStore,
    endpoint_id: &str,
    cache: &Mutex<Option<CachedCustomEndpointKey>>,
) -> Result<Option<SecretString>, ProviderError> {
    let stamp = store.custom_endpoint_stamp(endpoint_id);
    if let Some(current) = stamp.as_ref() {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.as_ref()
            && cached.stamp == *current
        {
            return Ok(cached.key.clone());
        }
    }

    let key = store
        .load_custom_endpoint_api_key(endpoint_id)
        .map_err(|err| ProviderError::AuthStore(err.to_string()))?
        .filter(|s| !s.expose().trim().is_empty() && !is_placeholder_api_key(s.expose()));

    if let Some(stamp) = stamp {
        *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedCustomEndpointKey {
            stamp,
            key: key.clone(),
        });
    }
    Ok(key)
}

/// Generic OpenAI-compatible [`ChatCompletionDialect`] parameterized by [`ChatCompletionCapabilities`]
/// and scoped to a single configured `endpoint_id`.
#[derive(Clone)]
pub struct CustomOpenAiDialect {
    endpoint_id: String,
    endpoint_name: String,
    auth_store: Arc<dyn AuthStore>,
    capabilities: ChatCompletionCapabilities,
    session_id_header: Option<HeaderName>,
    key_cache: Arc<Mutex<Option<CachedCustomEndpointKey>>>,
}

impl CustomOpenAiDialect {
    pub fn new(
        endpoint_id: impl Into<String>,
        endpoint_name: impl Into<String>,
        auth_store: Arc<dyn AuthStore>,
        capabilities: ChatCompletionCapabilities,
    ) -> Self {
        Self {
            endpoint_id: endpoint_id.into(),
            endpoint_name: endpoint_name.into(),
            auth_store,
            capabilities,
            session_id_header: None,
            key_cache: Arc::default(),
        }
    }

    pub fn with_session_id_header(mut self, header: Option<HeaderName>) -> Self {
        self.session_id_header = header;
        self
    }

    pub fn endpoint_id(&self) -> &str {
        &self.endpoint_id
    }

    pub fn endpoint_name(&self) -> &str {
        &self.endpoint_name
    }

    pub fn capabilities(&self) -> ChatCompletionCapabilities {
        self.capabilities
    }
}

impl ChatCompletionDialect for CustomOpenAiDialect {
    fn provider_name(&self) -> &'static str {
        "custom"
    }

    fn provider_display_name(&self) -> &'static str {
        "Custom OpenAI"
    }

    fn completions_path(&self) -> &'static str {
        "/chat/completions"
    }

    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-custom-"
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        let routed = parse_routing_slug(url_model).map_err(|_| {
            ProviderError::InvalidPath("unsupported or invalid custom endpoint model slug".into())
        })?;
        if routed.target.provider != ProviderId::CustomOpenAi
            || routed.target.endpoint_id.as_deref() != Some(self.endpoint_id.as_str())
        {
            return Err(ProviderError::InvalidPath(
                "custom endpoint model slug does not match this endpoint".to_string(),
            ));
        }
        Ok(ResolvedChatModel {
            upstream_model: routed.target.upstream_model.clone(),
            canonical_model: routed.target.upstream_model,
            effort_override: routed.effort,
        })
    }

    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError> {
        load_custom_endpoint_key_cached(
            self.auth_store.as_ref(),
            &self.endpoint_id,
            &self.key_cache,
        )
    }

    fn resolve_bearer_token(&self) -> BoxFuture<'_, Result<Option<SecretString>, ProviderError>> {
        let store = Arc::clone(&self.auth_store);
        let endpoint_id = self.endpoint_id.clone();
        let cache = Arc::clone(&self.key_cache);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                load_custom_endpoint_key_cached(store.as_ref(), &endpoint_id, &cache)
            })
            .await
            .map_err(|_| {
                ProviderError::AuthStore("custom endpoint key lookup task failed".into())
            })?
        })
    }

    fn max_tokens_field(&self) -> MaxTokensField {
        self.capabilities.max_tokens_field.into()
    }

    fn send_stream_options_include_usage(&self) -> bool {
        self.capabilities.send_stream_options_include_usage
    }

    fn reasoning_request_format(&self, _upstream_model: &str) -> ReasoningRequestFormat {
        self.capabilities.reasoning_request_format.into()
    }

    fn reasoning_text_echo_field(&self, _upstream_model: &str) -> Option<&'static str> {
        self.capabilities
            .reasoning_text_echo_field
            .map(CustomReasoningEchoField::as_str)
    }

    fn repair_stringified_tool_args(&self) -> bool {
        self.capabilities.repair_stringified_tool_args
    }

    fn request_headers(&self, req: &ForwardRequest) -> Vec<(HeaderName, HeaderValue)> {
        let Some(ref header_name) = self.session_id_header else {
            return Vec::new();
        };
        vec![(
            header_name.clone(),
            session_header_value(req.conversation_id.as_deref()),
        )]
    }
}

fn session_header_value(conversation_id: Option<&str>) -> HeaderValue {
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

/// Generic OpenAI-compatible `/chat/completions` provider wrapping
/// [`ChatCompletionAdapter<CustomOpenAiDialect>`].
pub struct CustomOpenAiProvider {
    adapter: ChatCompletionAdapter<CustomOpenAiDialect>,
    models_url: Url,
    config: CustomEndpointConfig,
}

impl fmt::Debug for CustomOpenAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomOpenAiProvider")
            .field("endpoint_id", &self.config.id)
            .field("endpoint_name", &self.config.name)
            .field("base_url", &self.adapter.normalized_base_url())
            .field("timeout_secs", &self.adapter.timeout().as_secs())
            .field("capabilities", &self.adapter.dialect().capabilities())
            .finish_non_exhaustive()
    }
}

impl CustomOpenAiProvider {
    pub fn from_config_and_auth_store(
        config: &CustomEndpointConfig,
        auth_store: Arc<dyn AuthStore>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_and_auth_store_with_wake_detector(
            config,
            auth_store,
            Arc::new(WakeDetector::new()),
        )
    }

    pub fn from_config_and_auth_store_with_wake_detector(
        config: &CustomEndpointConfig,
        auth_store: Arc<dyn AuthStore>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_and_auth_store_with_timeout(
            config,
            auth_store,
            Duration::from_secs(config.timeout_secs),
            wake_detector,
        )
    }

    pub fn from_config_and_auth_store_with_timeout(
        config: &CustomEndpointConfig,
        auth_store: Arc<dyn AuthStore>,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        validate_custom_endpoint_id(&config.id)
            .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;

        let (_, normalized_base_url, _) = normalize_custom_openai_base_url(&config.base_url)?;
        let session_id_header = if let Some(raw_header) = config.effective_session_id_header() {
            let clean = validate_custom_session_id_header(raw_header)
                .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
            if clean.is_empty() {
                None
            } else {
                Some(HeaderName::from_bytes(clean.as_bytes()).map_err(|_| {
                    ProviderError::InvalidConfig(
                        "custom endpoint session_id_header is not a valid HTTP header name"
                            .to_string(),
                    )
                })?)
            }
        } else {
            None
        };
        let capabilities = config.effective_capabilities();
        let dialect = CustomOpenAiDialect::new(
            config.id.clone(),
            config.name.clone(),
            auth_store,
            capabilities,
        )
        .with_session_id_header(session_id_header);

        let adapter =
            ChatCompletionAdapter::new(&normalized_base_url, dialect, timeout, wake_detector)?;
        let models_url = adapter.endpoint_url("/models")?;

        Ok(Self {
            adapter,
            models_url,
            config: config.clone(),
        })
    }

    pub fn from_config_with_api_key(
        config: &CustomEndpointConfig,
        api_key: Option<SecretString>,
    ) -> Result<Self, ProviderError> {
        validate_custom_endpoint_id(&config.id)
            .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
        let store = Arc::new(MemoryAuthStore::default());
        if let Some(key) = api_key {
            let raw = key.expose();
            if !raw.trim().is_empty() && !is_placeholder_api_key(raw) {
                store
                    .set_custom_endpoint_api_key(&config.id, key)
                    .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
            }
        }
        Self::from_config_and_auth_store(config, store)
    }

    #[cfg(test)]
    pub(crate) fn with_connect_retry_delay(mut self, delay: Duration) -> Self {
        self.adapter = self.adapter.with_connect_retry_delay(delay);
        self
    }

    pub fn endpoint_id(&self) -> &str {
        &self.config.id
    }

    pub fn endpoint_name(&self) -> &str {
        &self.config.name
    }

    pub fn normalized_base_url(&self) -> &str {
        self.adapter.normalized_base_url()
    }

    pub fn completions_url(&self) -> &Url {
        self.adapter.completions_url()
    }

    pub fn models_url(&self) -> &Url {
        &self.models_url
    }

    pub fn timeout(&self) -> Duration {
        self.adapter.timeout()
    }

    pub fn capabilities(&self) -> ChatCompletionCapabilities {
        self.adapter.dialect().capabilities()
    }

    pub fn dialect(&self) -> &CustomOpenAiDialect {
        self.adapter.dialect()
    }

    pub fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        self.adapter.dialect().resolve_model(url_model)
    }

    pub fn resolve_model_for_test(
        &self,
        url_model: &str,
    ) -> Result<ResolvedChatModel, ProviderError> {
        self.resolve_model(url_model)
    }

    pub async fn generate_content(
        &self,
        req: ForwardRequest,
    ) -> Result<ForwardResponse, ProviderError> {
        self.adapter.forward_gemini(req).await
    }

    pub async fn stream_generate_content(
        &self,
        req: ForwardRequest,
    ) -> Result<ForwardResponse, ProviderError> {
        self.adapter.forward_gemini(req).await
    }
}

/// Builds a Gemini-compatible [`GeminiModelList`] for a configured [`CustomEndpointConfig`].
pub fn custom_endpoint_models_list(config: &CustomEndpointConfig) -> GeminiModelList {
    let caps = config.effective_capabilities();
    let supports_thinking = caps.reasoning_request_format
        != companion_core::CustomReasoningRequestFormat::None
        || caps.reasoning_text_echo_field.is_some();

    let mut models = Vec::with_capacity(config.enabled_models.len());
    for model_id in &config.enabled_models {
        let Ok(slug) =
            try_encode_routing_slug(&CanonicalModelRef::custom(&config.id, model_id), None)
        else {
            continue;
        };
        let label = config
            .manual_models
            .iter()
            .find(|m| m.id == *model_id)
            .and_then(|m| m.display_name.as_deref())
            .unwrap_or(model_id);
        models.push(GeminiModelInfo {
            name: format!("models/{slug}"),
            display_name: Some(format!("{label} ({})", config.name)),
            description: None,
            input_token_limit: Some(FALLBACK_OPENROUTER_CONTEXT_WINDOW),
            output_token_limit: Some(FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS),
            supported_generation_methods: vec!["generateContent".to_string()],
            thinking: Some(supports_thinking),
        });
    }
    GeminiModelList { models }
}

impl ProviderAdapter for CustomOpenAiProvider {
    fn name(&self) -> &'static str {
        "custom"
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        self.adapter.forward_gemini(req)
    }

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        self.adapter.health_check()
    }

    fn list_models(
        &self,
        _api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        let list = custom_endpoint_models_list(&self.config);
        Box::pin(async move { Ok(list) })
    }
}
