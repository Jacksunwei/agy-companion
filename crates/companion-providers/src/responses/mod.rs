mod adapter;
mod dialect;
mod reasoning;
mod request;
mod response;
mod sse;

#[cfg(test)]
mod tests;

pub use adapter::{ResponsesAdapter, parse_gemini_responses_path};
pub use dialect::{
    PreparedRequestAuth, ResolvedResponsesModel, ResponsesDialect, ResponsesTranslatorConfig,
    SystemPromptMode,
};
pub use reasoning::{
    MAX_RESPONSES_REASONING_SIGNATURE_BYTES, RESPONSES_THOUGHT_SIGNATURE_PREFIX,
    ResponsesReasoningSignaturePayload, decode_responses_reasoning_signature,
    encode_responses_reasoning_signature,
};
pub use request::{
    MAX_RESPONSES_CACHE_KEY_LEN, translate_gemini_to_responses_request,
    translate_gemini_to_responses_request_with_config,
};
pub use response::{
    DEFAULT_MAX_UNARY_RESPONSE_BYTES, UnaryGeminiAggregator, extract_safe_responses_error_fields,
    sanitize_responses_error_json, sanitize_responses_error_json_with_messages,
    translate_responses_unary_json,
};
pub use sse::{
    DEFAULT_MAX_RESPONSES_SSE_EVENT_BYTES, DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
    DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES, MAX_CONCURRENT_TOOL_CALLS, ResponsesSseTranslator,
    ResponsesStreamTranslation,
};
