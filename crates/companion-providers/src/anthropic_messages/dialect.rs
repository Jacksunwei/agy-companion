use std::time::Duration;

use companion_core::RoutingEffort;
use http::HeaderMap;
use http::header::{HeaderName, HeaderValue};
use serde_json::{Map, Value};

use super::reasoning::{
    ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, scope_anthropic_thought_signature_prefix,
};
use crate::responses::PreparedRequestAuth;
use crate::{BoxFuture, ForwardRequest, ProviderError};

/// Default Anthropic Messages API relative endpoint path.
pub const DEFAULT_ANTHROPIC_MESSAGES_PATH: &str = "/v1/messages";
/// Default `anthropic-version` header required by Anthropic Messages API endpoints.
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

/// Model capability flags snapshotted once per request to avoid catalog tearing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicModelCapabilities {
    pub max_output_tokens: u64,
    pub reasoning_supported: bool,
    pub reasoning_toggle: bool,
    pub reasoning_budget_supported: bool,
    pub reasoning_budget_max: Option<u64>,
    pub efforts: Vec<&'static str>,
    pub tool_choices: Option<Vec<&'static str>>,
    pub supports_temperature: bool,
    pub supports_top_p: bool,
    pub supports_top_k: bool,
    pub supports_pdf: bool,
    pub supports_explicit_cache: bool,
    /// For Claude: disable thinking when a trailing `tool_result` chain's assistant turn
    /// does not begin with a `thinking` / `redacted_thinking` block.
    pub strict_thinking_tool_chain: bool,
    /// For Claude adaptive thinking: send `"display": "summarized"` to stream `thinking_delta`.
    pub adaptive_summarized_display: bool,
    /// For Claude: omit `top_p` when `temperature` is set.
    pub mutually_exclusive_temp_and_top_p: bool,
}

impl Default for AnthropicModelCapabilities {
    fn default() -> Self {
        Self {
            max_output_tokens: 32_768,
            reasoning_supported: false,
            reasoning_toggle: false,
            reasoning_budget_supported: false,
            reasoning_budget_max: None,
            efforts: Vec::new(),
            tool_choices: None,
            supports_temperature: true,
            supports_top_p: true,
            supports_top_k: true,
            supports_pdf: false,
            supports_explicit_cache: false,
            strict_thinking_tool_chain: false,
            adaptive_summarized_display: false,
            mutually_exclusive_temp_and_top_p: false,
        }
    }
}

/// Resolved upstream and canonical model identifiers plus capability snapshot for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMessagesModel {
    pub upstream_model: String,
    pub canonical_model: String,
    pub effort_override: Option<RoutingEffort>,
    pub caps: AnthropicModelCapabilities,
}

/// Pure, cloneable translator settings derived from an [`AnthropicMessagesDialect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicTranslatorConfig {
    pub provider_display_name: &'static str,
    pub auth_error_message: String,
    pub rate_limit_error_message: String,
    pub synthetic_response_id_prefix: &'static str,
    pub thought_signature_prefix: String,
}

impl AnthropicTranslatorConfig {
    /// Builds a standard Anthropic Messages translator config for the given provider label.
    pub fn standard(provider_display_name: &'static str) -> Self {
        Self {
            provider_display_name,
            auth_error_message: format!(
                "{provider_display_name} authentication failed — check API key or session"
            ),
            rate_limit_error_message: format!(
                "{provider_display_name} rate limit or quota reached"
            ),
            synthetic_response_id_prefix: "agyc-msg-",
            thought_signature_prefix: ANTHROPIC_THOUGHT_SIGNATURE_PREFIX.to_string(),
        }
    }

    /// Scopes `thought_signature_prefix` to the resolved upstream model identifier.
    pub fn with_upstream_model(mut self, upstream_model: &str) -> Self {
        self.thought_signature_prefix = scope_anthropic_thought_signature_prefix(
            &self.thought_signature_prefix,
            upstream_model,
        );
        self
    }
}

/// Provider-specific dialect parameterizing [`super::AnthropicMessagesAdapter`].
pub trait AnthropicMessagesDialect: Send + Sync {
    /// Opaque per-attempt context carried from `prepare_auth` to `on_response` (`()` if unused).
    type AuthContext: Send + Sync;

    /// Short provider identifier for logs/metrics (e.g. `"opencode-go"`, `"anthropic"`).
    fn provider_name(&self) -> &'static str;

    /// Human-readable label for sanitized Gemini error messages (e.g. `"OpenCode Go"`).
    fn provider_display_name(&self) -> &'static str;

    /// Relative endpoint path appended to normalized `base_url` (default `"/v1/messages"`).
    fn messages_path(&self) -> &'static str {
        DEFAULT_ANTHROPIC_MESSAGES_PATH
    }

    /// Value sent in the `anthropic-version` request header (default `"2023-06-01"`).
    fn anthropic_version(&self) -> &'static str {
        DEFAULT_ANTHROPIC_VERSION
    }

    /// Prefix used when synthesizing fallback Gemini `responseId` values.
    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-msg-"
    }

    /// Namespaced prefix inside base64-encoded Gemini `thoughtSignature` envelopes.
    fn thought_signature_prefix(&self) -> &'static str {
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX
    }

    /// Performs a single-snapshot catalog lookup for the incoming Gemini URL model segment.
    fn resolve_model(&self, url_model: &str) -> Result<ResolvedMessagesModel, ProviderError>;

    /// Prepares per-attempt auth headers (e.g. sensitive `x-api-key`) and optional `AuthContext`.
    fn prepare_auth<'a>(
        &'a self,
        session_id: Option<&'a str>,
        force_refresh: bool,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>>;

    /// Whether `AnthropicMessagesAdapter` performs a single `prepare_auth(..., true)` retry on 401.
    fn supports_auth_refresh_retry(&self) -> bool {
        false
    }

    /// Passive hook invoked with raw HTTP status & headers right after each upstream response.
    fn on_response(&self, _status: u16, _headers: &HeaderMap, _auth_ctx: Self::AuthContext) {}

    /// Optional HTTP/2 keepalive `(interval, timeout)`.
    fn http2_keep_alive(&self) -> Option<(Duration, Duration)> {
        None
    }

    /// Extra per-request HTTP headers (e.g. `x-opencode-session`).
    fn request_headers(&self, _req: &ForwardRequest) -> Vec<(HeaderName, HeaderValue)> {
        Vec::new()
    }

    /// Sanitized message returned on HTTP 401 / auth errors.
    fn auth_error_message(&self) -> String {
        format!(
            "{} authentication failed — check API key or session",
            self.provider_display_name()
        )
    }

    /// Sanitized message returned on HTTP 429 / quota errors.
    fn rate_limit_error_message(&self) -> String {
        format!(
            "{} rate limit or quota reached",
            self.provider_display_name()
        )
    }

    /// Optional provider-specific non-2xx error mapper. Returning `None` falls back to
    /// [`super::sanitize_messages_error_json_with_messages`].
    fn sanitize_error_json(&self, _status: u16, _body: &[u8]) -> Option<(u16, Value)> {
        None
    }

    /// Whether to unwrap stringified nested JSON tool arguments against `tools[].input_schema`.
    fn repair_stringified_tool_args(&self) -> bool {
        false
    }

    /// Optional provider-specific body customization hook executed after core translation.
    fn customize_request_body(
        &self,
        _body: &mut Map<String, Value>,
        _resolved: &ResolvedMessagesModel,
    ) {
    }

    /// Optional provider-specific body customization hook that also inspects the Gemini root.
    fn customize_request_from_gemini(
        &self,
        _body: &mut Map<String, Value>,
        _resolved: &ResolvedMessagesModel,
        _gemini_root: &Map<String, Value>,
    ) {
    }

    /// Builds an [`AnthropicTranslatorConfig`] snapshot from this dialect's settings.
    fn translator_config(&self) -> AnthropicTranslatorConfig {
        AnthropicTranslatorConfig {
            provider_display_name: self.provider_display_name(),
            auth_error_message: self.auth_error_message(),
            rate_limit_error_message: self.rate_limit_error_message(),
            synthetic_response_id_prefix: self.synthetic_response_id_prefix(),
            thought_signature_prefix: self.thought_signature_prefix().to_string(),
        }
    }

    /// Builds a model-scoped [`AnthropicTranslatorConfig`] snapshot for the resolved upstream model.
    fn translator_config_for_model(&self, upstream_model: &str) -> AnthropicTranslatorConfig {
        self.translator_config().with_upstream_model(upstream_model)
    }
}
