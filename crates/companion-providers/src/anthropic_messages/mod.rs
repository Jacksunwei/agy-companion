mod adapter;
mod dialect;
mod reasoning;
mod request;
mod request_params;
mod response;
mod sse;

#[cfg(test)]
mod tests;

pub use adapter::{AnthropicMessagesAdapter, parse_gemini_messages_path};
pub use dialect::{
    AnthropicMessagesDialect, AnthropicModelCapabilities, AnthropicTranslatorConfig,
    DEFAULT_ANTHROPIC_MESSAGES_PATH, DEFAULT_ANTHROPIC_VERSION, ResolvedMessagesModel,
};
pub use reasoning::{
    ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, AnthropicThinkingAccumulator, AnthropicThinkingBlock,
    MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES, MAX_ANTHROPIC_THINKING_BLOCKS,
    decode_anthropic_thinking_signature, encode_anthropic_thinking_signature,
};
pub use request::translate_gemini_to_messages_request;
pub use request_params::clamp_anthropic_tool_choice;
pub use response::{
    DEFAULT_MAX_UNARY_RESPONSE_BYTES, extract_safe_messages_error_fields,
    sanitize_messages_error_json, sanitize_messages_error_json_with_messages,
    synthesize_messages_response_id, translate_messages_unary_response,
};
pub use sse::{
    AnthropicSseTranslator, AnthropicStreamTranslation, DEFAULT_MAX_MESSAGES_SSE_EVENT_BYTES,
    DEFAULT_MAX_TOOL_CALL_ARGS_BYTES, DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES,
    MAX_CONCURRENT_TOOL_CALLS,
};
