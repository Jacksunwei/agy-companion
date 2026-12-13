#[cfg(test)]
mod tests;

use bytes::Bytes;
use serde_json::Value;

use crate::ProviderError;
#[cfg(test)]
pub(crate) use crate::responses::extract_safe_responses_error_fields as extract_safe_codex_error_fields;
pub use crate::responses::{
    DEFAULT_MAX_RESPONSES_SSE_EVENT_BYTES as DEFAULT_MAX_CODEX_SSE_EVENT_BYTES,
    DEFAULT_MAX_TOOL_CALL_ARGS_BYTES, DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES,
    DEFAULT_MAX_UNARY_RESPONSE_BYTES, MAX_CONCURRENT_TOOL_CALLS,
    MAX_RESPONSES_CACHE_KEY_LEN as MAX_CODEX_CACHE_KEY_LEN,
    MAX_RESPONSES_REASONING_SIGNATURE_BYTES as MAX_CODEX_REASONING_SIGNATURE_BYTES,
    ResponsesStreamTranslation as CodexStreamTranslation, UnaryGeminiAggregator,
};
use crate::responses::{
    ResolvedResponsesModel, ResponsesSseTranslator, ResponsesTranslatorConfig, SystemPromptMode,
    sanitize_responses_error_json_with_messages, translate_gemini_to_responses_request_with_config,
};
#[cfg(test)]
use crate::translate_common::sanitize_upstream_error_slug as sanitize_codex_error_slug;
pub use crate::translate_common::{
    MAX_TRANSLATED_CALL_ID_LEN as MAX_CODEX_CALL_ID_LEN, normalize_gemini_schema,
};

/// Constant top-level `instructions` sent to `chatgpt.com/backend-api/codex/responses` so implicit
/// KV-cache breakpoints after `input[0]` (`role: "developer"`) hit reliably.
pub const DEFAULT_CODEX_INSTRUCTIONS: &str = "You are a helpful coding assistant.";

/// Namespaced prefix identifying encrypted OpenAI Codex reasoning items serialized inside a
/// Gemini `thoughtSignature` for stateless (`store: false`) multi-turn circulation.
pub const CODEX_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:codex:v1:";

pub(crate) const CODEX_PROVIDER_DISPLAY_NAME: &str = "OpenAI Codex";
pub(crate) const CODEX_SESSION_EXPIRED_MSG: &str = "OpenAI Codex session expired — sign in again";
pub(crate) const CODEX_QUOTA_LIMIT_MSG: &str = "ChatGPT Codex quota limit reached";

pub(crate) fn codex_translator_config() -> ResponsesTranslatorConfig {
    ResponsesTranslatorConfig {
        provider_display_name: CODEX_PROVIDER_DISPLAY_NAME,
        auth_error_message: CODEX_SESSION_EXPIRED_MSG.to_string(),
        rate_limit_error_message: CODEX_QUOTA_LIMIT_MSG.to_string(),
        system_prompt_mode: SystemPromptMode::DeveloperInputWithConstantInstructions(
            DEFAULT_CODEX_INSTRUCTIONS,
        ),
        force_stream: true,
        store: Some(false),
        send_max_output_tokens: false,
        send_sampling_params: false,
        send_prompt_cache_key: true,
        default_reasoning_when_omitted: true,
        include_reasoning_summary: true,
        include_encrypted_reasoning: true,
        thought_signature_prefix: CODEX_THOUGHT_SIGNATURE_PREFIX,
    }
}

/// Translates an inbound Gemini GenerateContent JSON payload directly into an OpenAI Codex
/// Responses API JSON payload (`store: false`, `stream: true`) with a deterministic fallback
/// `prompt_cache_key`.
pub fn translate_gemini_to_codex_request(
    model: &str,
    gemini_body: &[u8],
) -> Result<Value, ProviderError> {
    translate_gemini_to_codex_request_with_cache_key(model, gemini_body, None)
}

/// Translates an inbound Gemini GenerateContent JSON payload directly into an OpenAI Codex
/// Responses API JSON payload (`store: false`, `stream: true`) with Codex prompt-cache
/// optimization (`DEFAULT_CODEX_INSTRUCTIONS` + `input[0]` developer message + `prompt_cache_key`).
pub fn translate_gemini_to_codex_request_with_cache_key(
    model: &str,
    gemini_body: &[u8],
    explicit_cache_key: Option<&str>,
) -> Result<Value, ProviderError> {
    let config = codex_translator_config();
    let resolved = ResolvedResponsesModel {
        upstream_model: model.to_string(),
        canonical_model: model.to_string(),
        effort_override: None,
        disable_reasoning: false,
    };
    let out = translate_gemini_to_responses_request_with_config(
        &config,
        &resolved,
        gemini_body,
        true,
        explicit_cache_key,
    )?;
    Ok(Value::Object(out))
}

/// Maps an upstream Codex HTTP status and bounded error body (or SSE `response.failed`/`error`
/// JSON) into a sanitized `(http_status, gemini_error_json)` tuple with zero token/credential
/// reflection.
pub fn sanitize_codex_error_json(status: u16, upstream_body: &[u8]) -> (u16, Value) {
    sanitize_responses_error_json_with_messages(
        CODEX_PROVIDER_DISPLAY_NAME,
        CODEX_SESSION_EXPIRED_MSG,
        CODEX_QUOTA_LIMIT_MSG,
        status,
        upstream_body,
    )
}

/// Bounded incremental SSE parser and translator (`Codex Responses SSE -> Gemini SSE JSON chunks`),
/// delegating to [`ResponsesSseTranslator`] with Codex dialect settings.
#[derive(Debug)]
pub struct CodexSseTranslator {
    inner: ResponsesSseTranslator,
}

impl Default for CodexSseTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexSseTranslator {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_MAX_CODEX_SSE_EVENT_BYTES,
            DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
        )
    }

    pub fn with_limits(max_event_bytes: usize, max_tool_args_bytes: usize) -> Self {
        Self {
            inner: ResponsesSseTranslator::with_config_and_limits(
                codex_translator_config(),
                max_event_bytes,
                max_tool_args_bytes,
            ),
        }
    }

    /// Formats a translated Gemini chunk JSON value into a wire SSE frame (`data: <json>\n\n`).
    pub fn format_gemini_sse_frame(chunk: &Value) -> Result<Bytes, ProviderError> {
        ResponsesSseTranslator::format_gemini_sse_frame(chunk)
    }

    /// Feeds raw bytes from the upstream Codex SSE stream and returns any translated Gemini
    /// response chunks completed by this byte slice.
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<Value>, ProviderError> {
        self.inner.push_chunk(chunk)
    }

    /// Feeds raw bytes from the upstream Codex SSE stream for streaming callers, surfacing any
    /// terminal `response.failed`/`error` event separately so the HTTP stream can abort cleanly.
    pub fn push_chunk_stream(
        &mut self,
        chunk: &[u8],
    ) -> Result<CodexStreamTranslation, ProviderError> {
        self.inner.push_chunk_stream(chunk)
    }

    /// Flushes any unterminated trailing line or event at EOF.
    ///
    /// Fails with `ProviderError::Upstream` if the stream ended before a terminal
    /// `response.completed`, `response.incomplete`, `response.failed`, or `error` event.
    pub fn finish(&mut self) -> Result<Vec<Value>, ProviderError> {
        self.inner.finish()
    }

    /// Flushes any unterminated trailing line or event at EOF for streaming callers.
    pub fn finish_stream(&mut self) -> Result<CodexStreamTranslation, ProviderError> {
        self.inner.finish_stream()
    }
}
