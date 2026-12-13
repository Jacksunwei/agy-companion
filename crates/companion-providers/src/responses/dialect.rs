use std::fmt;
use std::time::Duration;

use http::HeaderMap;
use http::header::{HeaderName, HeaderValue};
use serde_json::{Map, Value};

use crate::{BoxFuture, ForwardRequest, ProviderError};

/// Per-attempt auth/extra HTTP headers and optional opaque dialect context carried into
/// [`ResponsesDialect::on_response`].
pub struct PreparedRequestAuth<C = ()> {
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub context: C,
}

impl<C> fmt::Debug for PreparedRequestAuth<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedRequestAuth")
            .field("header_count", &self.headers.len())
            .finish_non_exhaustive()
    }
}

/// Resolved upstream and canonical model identifiers decoded from an incoming Gemini URL segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResponsesModel {
    pub upstream_model: String,
    pub canonical_model: String,
    /// Optional effort override decoded from a model slug (e.g. `"low"`, `"medium"`, `"high"`,
    /// `"xhigh"`).
    pub effort_override: Option<String>,
    /// When `true` (e.g. `RoutingEffort::Off`), suppresses both `"reasoning"` and `"include"`
    /// even when `default_reasoning_when_omitted()` is `true`.
    pub disable_reasoning: bool,
}

/// Controls how Gemini `systemInstruction` is placed in outbound Responses API JSON bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPromptMode {
    /// Standard OpenAI Responses API: emit Gemini `systemInstruction` in top-level `"instructions"`
    /// (omitted when absent/blank).
    TopLevelInstructions,
    /// ChatGPT Codex KV-cache quirk: emit constant `default_instructions` in top-level
    /// `"instructions"` and prepend non-empty `systemInstruction` as `input[0]` with
    /// `role: "developer"`.
    DeveloperInputWithConstantInstructions(&'static str),
}

/// Pure, cloneable translation settings derived from a [`ResponsesDialect`] for standalone
/// translator construction (`ResponsesSseTranslator::with_config`,
/// `translate_responses_unary_json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesTranslatorConfig {
    pub provider_display_name: &'static str,
    pub auth_error_message: String,
    pub rate_limit_error_message: String,
    pub system_prompt_mode: SystemPromptMode,
    pub force_stream: bool,
    pub store: Option<bool>,
    pub send_max_output_tokens: bool,
    pub send_sampling_params: bool,
    pub send_prompt_cache_key: bool,
    pub default_reasoning_when_omitted: bool,
    pub include_reasoning_summary: bool,
    pub include_encrypted_reasoning: bool,
    pub thought_signature_prefix: &'static str,
}

impl ResponsesTranslatorConfig {
    /// Builds a standard OpenAI Responses API translator configuration for the given provider
    /// display name.
    pub fn standard(provider_display_name: &'static str) -> Self {
        Self {
            provider_display_name,
            auth_error_message: format!(
                "{provider_display_name} authentication failed — check API key or session"
            ),
            rate_limit_error_message: format!(
                "{provider_display_name} rate limit or quota reached"
            ),
            system_prompt_mode: SystemPromptMode::TopLevelInstructions,
            force_stream: false,
            store: Some(false),
            send_max_output_tokens: true,
            send_sampling_params: false,
            send_prompt_cache_key: false,
            default_reasoning_when_omitted: false,
            include_reasoning_summary: false,
            include_encrypted_reasoning: false,
            thought_signature_prefix: super::reasoning::RESPONSES_THOUGHT_SIGNATURE_PREFIX,
        }
    }
}

/// Provider-specific dialect parameterizing [`super::ResponsesAdapter`].
pub trait ResponsesDialect: Send + Sync {
    /// Opaque per-attempt context carried from `prepare_auth` to `on_response` (use `()` if
    /// unused).
    type AuthContext: Send + Sync;

    /// Short provider identifier for logs/metrics (e.g. `"openai"`, `"openai-codex"`).
    fn provider_name(&self) -> &'static str;

    /// Human-readable label for sanitized Gemini error messages (e.g. `"OpenAI"`,
    /// `"OpenAI Codex"`).
    fn provider_display_name(&self) -> &'static str;

    /// Relative endpoint path appended to normalized `base_url` (default `"/responses"`).
    /// Must be non-empty, start with `'/'`, and not end with `'/'` (validated fail-closed in
    /// `ResponsesAdapter::new`). Base URL normalization strips redundant trailing occurrences of
    /// this suffix so both `https://api.openai.com/v1` and `https://api.openai.com/v1/responses`
    /// yield `.../v1/responses`.
    fn responses_path(&self) -> &'static str {
        "/responses"
    }

    /// Resolves incoming Gemini URL model segment into upstream/canonical model IDs.
    fn resolve_model(&self, url_model: &str) -> Result<ResolvedResponsesModel, ProviderError>;

    /// Prepares per-attempt HTTP headers (e.g., sensitive `Authorization: Bearer ...`, static or
    /// dynamic headers like `session_id`, `chatgpt-account-id`) and optional opaque `AuthContext`.
    /// `force_refresh` is `false` on the initial attempt and `true` on the single 401 retry
    /// (called only when `supports_auth_refresh_retry()` returns `true`).
    fn prepare_auth<'a>(
        &'a self,
        session_id: Option<&'a str>,
        force_refresh: bool,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>>;

    /// Whether `ResponsesAdapter` performs a single `prepare_auth(..., true)` retry on HTTP 401.
    fn supports_auth_refresh_retry(&self) -> bool {
        false
    }

    /// Optional passive hook invoked with raw HTTP status & headers immediately after each upstream
    /// response (before body consumption). Used by `CodexDialect` for passive quota capture.
    fn on_response(&self, _status: u16, _headers: &HeaderMap, _auth_ctx: Self::AuthContext) {}

    /// Optional HTTP/2 keepalive `(interval, timeout)` with `http2_keep_alive_while_idle(true)`.
    fn http2_keep_alive(&self) -> Option<(Duration, Duration)> {
        None
    }

    /// System prompt placement policy (default: standard top-level `instructions`).
    fn system_prompt_mode(&self) -> SystemPromptMode {
        SystemPromptMode::TopLevelInstructions
    }

    /// When `true`, always send `"stream": true` + `Accept: text/event-stream` upstream and
    /// aggregate SSE via `UnaryGeminiAggregator` for Gemini `:generateContent` calls.
    /// When `false` (default), send `"stream": is_streaming` and translate unary JSON responses
    /// directly via `translate_responses_unary_json`.
    fn force_stream(&self) -> bool {
        false
    }

    /// Value for `"store"` in request JSON (`Some(false)` by default for Charter C1 statelessness;
    /// `None` omits the field).
    fn store_responses(&self) -> Option<bool> {
        Some(false)
    }

    /// Extra per-request HTTP headers (e.g. session correlation headers derived from
    /// `req.conversation_id`).
    fn request_headers(&self, _req: &ForwardRequest) -> Vec<(HeaderName, HeaderValue)> {
        Vec::new()
    }

    /// Whether `generationConfig.maxOutputTokens` is mapped to `"max_output_tokens"` (default
    /// `true`).
    fn send_max_output_tokens(&self) -> bool {
        true
    }

    /// Whether `generationConfig.temperature` and `generationConfig.topP` are forwarded (default
    /// `false`, preserving Codex behavior).
    fn send_sampling_params(&self) -> bool {
        false
    }

    /// Whether to unwrap stringified nested JSON tool-call arguments against the declared tool
    /// schemas (default `false`, preserving Codex behavior).
    fn repair_stringified_tool_args(&self) -> bool {
        false
    }

    /// Whether to emit `"prompt_cache_key"` (and pass it as `session_id` to `prepare_auth`).
    fn send_prompt_cache_key(&self) -> bool {
        false
    }

    /// Whether omitting `thinkingConfig` still emits default reasoning config (default `false`).
    fn default_reasoning_when_omitted(&self) -> bool {
        false
    }

    /// Whether to request `reasoning.summary = "auto"` when `includeThoughts != false` (default
    /// `false`).
    fn include_reasoning_summary(&self) -> bool {
        false
    }

    /// Whether to emit `include: ["reasoning.encrypted_content"]` and round-trip encrypted
    /// reasoning items via `thoughtSignature` (default `false`).
    fn include_encrypted_reasoning(&self) -> bool {
        false
    }

    /// Namespaced prefix inside base64-encoded Gemini `thoughtSignature` envelopes
    /// (default: `RESPONSES_THOUGHT_SIGNATURE_PREFIX = "agyc:resp:v1:"`).
    fn thought_signature_prefix(&self) -> &'static str {
        super::reasoning::RESPONSES_THOUGHT_SIGNATURE_PREFIX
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

    /// Optional provider-specific body customization hook executed after core translation.
    fn customize_request_body(
        &self,
        _body: &mut Map<String, Value>,
        _resolved: &ResolvedResponsesModel,
    ) {
    }

    /// Optional provider-specific body customization hook that also sees the parsed Gemini
    /// request object (e.g. for per-model reasoning effort clamping).
    fn customize_request_from_gemini(
        &self,
        _body: &mut Map<String, Value>,
        _resolved: &ResolvedResponsesModel,
        _gemini_root: &Map<String, Value>,
    ) {
    }

    /// Optional provider-specific non-2xx error mapper. Returning `None` falls back to
    /// [`super::sanitize_responses_error_json_with_messages`].
    fn sanitize_error_json(&self, _status: u16, _body: &[u8]) -> Option<(u16, Value)> {
        None
    }

    /// Builds a [`ResponsesTranslatorConfig`] snapshot from this dialect's settings.
    fn translator_config(&self) -> ResponsesTranslatorConfig {
        ResponsesTranslatorConfig {
            provider_display_name: self.provider_display_name(),
            auth_error_message: self.auth_error_message(),
            rate_limit_error_message: self.rate_limit_error_message(),
            system_prompt_mode: self.system_prompt_mode(),
            force_stream: self.force_stream(),
            store: self.store_responses(),
            send_max_output_tokens: self.send_max_output_tokens(),
            send_sampling_params: self.send_sampling_params(),
            send_prompt_cache_key: self.send_prompt_cache_key(),
            default_reasoning_when_omitted: self.default_reasoning_when_omitted(),
            include_reasoning_summary: self.include_reasoning_summary(),
            include_encrypted_reasoning: self.include_encrypted_reasoning(),
            thought_signature_prefix: self.thought_signature_prefix(),
        }
    }
}
