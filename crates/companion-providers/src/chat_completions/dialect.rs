use std::sync::Arc;

use companion_core::{
    CustomMaxTokensField, CustomReasoningRequestFormat, RoutingEffort, SecretString,
};
use http::header::{HeaderName, HeaderValue};
use serde_json::{Map, Value};

use crate::{BoxFuture, ForwardRequest, ProviderError};

/// Exact per-call token and USD cost observation emitted on completed Chat Completions responses.
#[derive(Debug, Clone, PartialEq)]
pub struct ObservedCallCost {
    pub response_id: Option<String>,
    pub upstream_model: String,
    pub canonical_model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    /// Exact USD billed by OpenRouter (`usage.cost`), if finite & >= 0.0.
    /// Semantics: when `is_byok == false`, this is the TOTAL billed USD (do NOT add
    /// `upstream_inference_cost_usd` on top); when `is_byok == true`, this is OpenRouter's
    /// platform fee and `upstream_inference_cost_usd` is the separate upstream inference cost.
    pub cost_usd: Option<f64>,
    /// Upstream inference cost (`usage.cost_details.upstream_inference_cost`), finite & >= 0.0.
    /// For BYOK calls (`is_byok == true`), represents the upstream provider inference charge.
    pub upstream_inference_cost_usd: Option<f64>,
    pub is_byok: bool,
}

/// Pure non-SQLite observer callback invoked by `ChatCompletionAdapter` on completed responses.
pub trait UsageCostObserver: Send + Sync {
    fn on_call_usage(&self, observed: ObservedCallCost);
}

/// Resolved upstream/canonical model identifiers and optional reasoning effort override
/// decoded from an incoming Gemini proxy URL segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedChatModel {
    pub upstream_model: String,
    pub canonical_model: String,
    pub effort_override: Option<RoutingEffort>,
}

/// Controls whether `generationConfig.maxOutputTokens` maps to `max_tokens` or
/// `max_completion_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxTokensField {
    MaxTokens,
    MaxCompletionTokens,
}

impl From<CustomMaxTokensField> for MaxTokensField {
    fn from(value: CustomMaxTokensField) -> Self {
        match value {
            CustomMaxTokensField::MaxTokens => Self::MaxTokens,
            CustomMaxTokensField::MaxCompletionTokens => Self::MaxCompletionTokens,
        }
    }
}

/// Controls how Gemini `thinkingConfig` and slug effort overrides are encoded in
/// outbound `/v1/chat/completions` JSON bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningRequestFormat {
    /// No reasoning field emitted.
    None,
    /// OpenAI standard: `"reasoning_effort": "low"|"medium"|"high"`.
    OpenAiEffort,
    /// OpenRouter unified: `"reasoning": { "effort": ... }` or `"reasoning": { "max_tokens": ... }`.
    OpenRouterObject,
}

impl From<CustomReasoningRequestFormat> for ReasoningRequestFormat {
    fn from(value: CustomReasoningRequestFormat) -> Self {
        match value {
            CustomReasoningRequestFormat::None => Self::None,
            CustomReasoningRequestFormat::OpenAiEffort => Self::OpenAiEffort,
            CustomReasoningRequestFormat::OpenRouterObject => Self::OpenRouterObject,
        }
    }
}

/// Provider-specific dialect parameterizing [`super::ChatCompletionAdapter`].
pub trait ChatCompletionDialect: Send + Sync {
    /// Short provider identifier for logs/errors (e.g. `"openrouter"`).
    fn provider_name(&self) -> &'static str;

    /// Human-readable label for sanitized Gemini error messages (e.g. `"OpenRouter"`).
    fn provider_display_name(&self) -> &'static str;

    /// Relative path appended to `base_url` (e.g. `"/chat/completions"`).
    fn completions_path(&self) -> &'static str {
        "/chat/completions"
    }

    /// Synthetic `responseId` prefix when upstream omits/invalidates `id` (e.g. `"agyc-or-"`).
    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-cc-"
    }

    /// Base64-encoded `thoughtSignature` namespace prefix (e.g. `"agyc:chat:v1:"`).
    fn thought_signature_prefix(&self) -> &'static str {
        super::reasoning::CHAT_THOUGHT_SIGNATURE_PREFIX
    }

    /// Resolves incoming Gemini URL model slug into upstream/canonical model IDs and effort override.
    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError>;

    /// Retrieves Bearer token (if required). Returns `Err(ProviderError::NotAuthenticated(..))` when missing.
    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError>;

    /// Asynchronously resolves the Bearer token (if required).
    ///
    /// Defaults to [`Self::bearer_token`]; dialects backed by blocking disk I/O should override
    /// this to offload reads onto a blocking thread pool.
    fn resolve_bearer_token(&self) -> BoxFuture<'_, Result<Option<SecretString>, ProviderError>> {
        let result = self.bearer_token();
        Box::pin(async move { result })
    }

    /// Static extra HTTP headers (e.g., `HTTP-Referer`, `X-Title` for OpenRouter).
    fn extra_headers(&self) -> Vec<(HeaderName, HeaderValue)> {
        Vec::new()
    }

    fn max_tokens_field(&self) -> MaxTokensField {
        MaxTokensField::MaxTokens
    }

    fn send_stream_options_include_usage(&self) -> bool {
        true
    }

    fn reasoning_request_format(&self, upstream_model: &str) -> ReasoningRequestFormat {
        let _ = upstream_model;
        ReasoningRequestFormat::None
    }

    /// Whether this dialect supports round-tripping `reasoning_details[]` on assistant messages.
    fn supports_reasoning_details_roundtrip(&self, _upstream_model: &str) -> bool {
        false
    }

    /// Optional provider-specific body customization hook (e.g., `usage: { include: true }`).
    fn customize_request_body(
        &self,
        _body: &mut Map<String, Value>,
        _resolved: &ResolvedChatModel,
    ) {
    }

    /// Per-request HTTP headers derived from the inbound request (e.g. a session ID).
    fn request_headers(&self, _req: &ForwardRequest) -> Vec<(HeaderName, HeaderValue)> {
        Vec::new()
    }

    /// Optional body customization that needs the original Gemini request (e.g. a
    /// provider-specific reasoning field derived from `generationConfig.thinkingConfig`).
    /// Runs after [`Self::customize_request_body`].
    fn customize_request_from_gemini(
        &self,
        _body: &mut Map<String, Value>,
        _resolved: &ResolvedChatModel,
        _gemini_root: &Map<String, Value>,
    ) {
    }

    /// Field name under which prior assistant thought text is echoed back on assistant
    /// messages (e.g. `"reasoning_content"` for interleaved-thinking models), or `None`.
    fn reasoning_text_echo_field(&self, _upstream_model: &str) -> Option<&'static str> {
        None
    }

    /// Provider-specific mapping of a non-2xx upstream response into `(status, Gemini error
    /// JSON)`. `None` falls back to the shared Chat Completions sanitizer.
    fn sanitize_error_json(&self, _status: u16, _body: &[u8]) -> Option<(u16, Value)> {
        None
    }

    /// Optional observer invoked once per completed stream/unary response carrying `usage`.
    fn usage_cost_observer(&self) -> Option<Arc<dyn UsageCostObserver>> {
        None
    }

    /// Optional actionable hint appended to sanitized HTTP `404` / `model_not_found` error
    /// messages (e.g., when Zero Data Retention enforcement is active).
    fn not_found_error_hint(&self) -> Option<&'static str> {
        None
    }

    /// Whether to unwrap stringified nested JSON tool-call arguments against the declared tool
    /// schemas (default `false`, keeping OpenRouter and standard dialects untouched).
    fn repair_stringified_tool_args(&self) -> bool {
        false
    }
}
