mod adapter;
mod dialect;
mod reasoning;
mod request;
mod response;
mod sse;

#[cfg(test)]
mod tests;

pub use adapter::{ChatCompletionAdapter, parse_gemini_chat_path};
pub(crate) use adapter::{read_bounded_body_strict, sanitize_chat_reqwest_error};
pub use dialect::{
    ChatCompletionDialect, MaxTokensField, ObservedCallCost, ReasoningRequestFormat,
    ResolvedChatModel, UsageCostObserver,
};
pub use reasoning::{
    CHAT_THOUGHT_SIGNATURE_PREFIX, MAX_CHAT_REASONING_SIGNATURE_BYTES, MAX_REASONING_DETAILS_ITEMS,
    ReasoningDetailsAccumulator, decode_reasoning_details_signature,
    encode_reasoning_details_signature,
};
pub use request::translate_gemini_to_chat_completions_request;
pub use response::{
    sanitize_chat_completion_error_json, sanitize_chat_completion_error_json_with_hint,
    synthesize_chat_response_id, translate_chat_completion_unary_response,
};
pub use sse::ChatCompletionSseTranslator;
