pub mod ndjson;
pub mod provider;
pub mod quota;
pub mod translate;

#[cfg(test)]
mod resilience_tests;

pub use ndjson::{
    DEFAULT_MAX_NDJSON_LINE_BYTES, NdjsonByteStream, NdjsonLineDecoder, NdjsonToGeminiSseStream,
};
pub use provider::{OllamaProvider, curated_ollama_models_list, parse_gemini_ollama_path};
pub use quota::{
    DEFAULT_OLLAMA_QUOTA_TIMEOUT, MAX_OLLAMA_QUOTA_BODY_BYTES, OllamaQuotaClient, OllamaQuotaError,
    OllamaUsageBucket, OllamaUsageRange, OllamaUsageSnapshot, OllamaUsageTotals,
    parse_balance_response, parse_retry_after_ms, parse_usage_response,
};
pub use translate::{
    MAX_OLLAMA_CALL_ID_LEN, OllamaChatMessage, OllamaChatRequest, OllamaChatResponse,
    OllamaNdjsonTranslator, OllamaOptions, OllamaResponseMessage, OllamaResponseToolCall,
    OllamaResponseToolFunction, OllamaStreamTranslation, OllamaThinkValue, OllamaTool,
    OllamaToolCall, OllamaToolCallFunction, OllamaToolFunction, sanitize_ollama_error_json,
    synthesize_ollama_response_id, translate_gemini_to_ollama_request,
    translate_ollama_unary_response,
};
