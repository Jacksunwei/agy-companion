use serde_json::{Map, Value, json};

use super::dialect::AnthropicTranslatorConfig;
use super::reasoning::{AnthropicThinkingAccumulator, AnthropicThinkingBlock};
use super::request::is_valid_anthropic_identifier;
pub use crate::translate_common::DEFAULT_MAX_UNARY_RESPONSE_BYTES;
use crate::translate_common::{
    DEFAULT_MAX_TOOL_CALL_ARGS_BYTES, DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES,
    sanitize_upstream_error_slug,
};
use crate::{ExtraUsageSlot, ProviderError};

pub(super) const MAX_TOOL_CALL_ID_BYTES: usize = 256;
pub(super) const MAX_TOOL_CALL_NAME_BYTES: usize = 1024;

/// Synthesizes a valid `responseId` with `prefix` when an upstream omits or sends an invalid `id`.
pub fn synthesize_messages_response_id(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4())
}

/// Extracts strictly sanitized `(error_code, error_type)` slug metadata from an Anthropic
/// error JSON payload (`error.code`, `error.type`) for safe structured logging (C1/S2/S9).
/// Never returns `error.message`.
pub fn extract_safe_messages_error_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return (None, None);
    };
    extract_safe_messages_error_fields_from_value(&parsed)
}

pub(crate) fn extract_safe_messages_error_fields_from_value(
    v: &Value,
) -> (Option<String>, Option<String>) {
    let Some(err_obj) = v.get("error").and_then(Value::as_object) else {
        return (None, None);
    };
    let code = sanitize_upstream_error_slug(err_obj.get("code").and_then(Value::as_str));
    let err_type = sanitize_upstream_error_slug(err_obj.get("type").and_then(Value::as_str));
    (code, err_type)
}

/// Maps an upstream Anthropic Messages HTTP status and bounded error body into a sanitized
/// `(http_status, gemini_error_json)` tuple with zero `error.message` reflection.
pub fn sanitize_messages_error_json(
    provider_display_name: &str,
    status: u16,
    upstream_body: &[u8],
) -> (u16, Value) {
    let auth_msg =
        format!("{provider_display_name} authentication failed — check API key or session");
    let rate_limit_msg = format!("{provider_display_name} rate limit or quota reached");
    sanitize_messages_error_json_with_messages(
        provider_display_name,
        &auth_msg,
        &rate_limit_msg,
        status,
        upstream_body,
    )
}

/// Maps an upstream Anthropic Messages HTTP status and bounded error body into a sanitized
/// `(http_status, gemini_error_json)` tuple with dialect-customized 401/429 messages and zero
/// token/credential/message reflection. Maps Anthropic `529` / `overloaded_error` to `503`.
pub fn sanitize_messages_error_json_with_messages(
    provider_display_name: &str,
    auth_error_message: &str,
    rate_limit_error_message: &str,
    status: u16,
    upstream_body: &[u8],
) -> (u16, Value) {
    let parsed = serde_json::from_slice::<Value>(upstream_body).ok();
    let slug = parsed
        .as_ref()
        .and_then(|v| v.get("error").and_then(Value::as_object))
        .and_then(|e| {
            e.get("type")
                .and_then(Value::as_str)
                .or_else(|| e.get("code").and_then(Value::as_str))
        })
        .and_then(|raw| sanitize_upstream_error_slug(Some(raw)));
    let slug_str = slug.as_deref().unwrap_or("");

    let (mapped_status, grpc_status, message) = match (status, slug_str) {
        (401, _)
        | (_, "authentication_error" | "invalid_api_key" | "token_expired" | "unauthorized") => {
            (401, "UNAUTHENTICATED", auth_error_message.to_string())
        }
        (403, _)
        | (
            _,
            "permission_error" | "permission_denied" | "EntitlementError" | "entitlement_error",
        ) => (
            403,
            "PERMISSION_DENIED",
            format!("{provider_display_name} access denied for this account or model"),
        ),
        (429, _)
        | (
            _,
            "rate_limit_error"
            | "rate_limit_exceeded"
            | "insufficient_quota"
            | "usage_limit_reached"
            | "quota_exceeded",
        ) => (
            429,
            "RESOURCE_EXHAUSTED",
            rate_limit_error_message.to_string(),
        ),
        (529, _) | (_, "overloaded_error" | "api_error") => (
            503,
            "UNAVAILABLE",
            format!("{provider_display_name} upstream service temporarily overloaded"),
        ),
        (_, "context_length_exceeded") => (
            400,
            "INVALID_ARGUMENT",
            format!("Request exceeds {provider_display_name} model context limit"),
        ),
        (404, _) | (_, "not_found_error" | "model_not_found") => (
            404,
            "NOT_FOUND",
            format!("Requested {provider_display_name} model or endpoint was not found"),
        ),
        (413, _) | (_, "request_too_large") => (
            413,
            "INVALID_ARGUMENT",
            format!("Request payload exceeds {provider_display_name} size limit"),
        ),
        (400, _) | (_, "invalid_request_error") => (
            400,
            "INVALID_ARGUMENT",
            format!("{provider_display_name} rejected the request as invalid"),
        ),
        (408, _) => (
            408,
            "DEADLINE_EXCEEDED",
            format!("{provider_display_name} upstream request timed out"),
        ),
        (504, _) => (
            504,
            "DEADLINE_EXCEEDED",
            format!("{provider_display_name} upstream request timed out"),
        ),
        (code, _) if (400..500).contains(&code) => (
            code,
            "INVALID_ARGUMENT",
            format!("{provider_display_name} rejected the request"),
        ),
        (501, _) => (
            501,
            "UNIMPLEMENTED",
            format!("{provider_display_name} upstream endpoint is not implemented"),
        ),
        _ => (
            503,
            "UNAVAILABLE",
            format!("{provider_display_name} upstream service error"),
        ),
    };

    (
        mapped_status,
        json!({
            "error": {
                "code": mapped_status,
                "message": message,
                "status": grpc_status
            }
        }),
    )
}

pub(super) fn map_messages_stop_reason(raw: Option<&str>) -> &'static str {
    match raw {
        Some("max_tokens") | Some("model_context_window_exceeded") => "MAX_TOKENS",
        Some("refusal") => "SAFETY",
        _ => "STOP",
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct AnthropicUsageAcc {
    pub(super) input_tokens: u64,
    pub(super) cache_write_tokens: u64,
    pub(super) cache_read_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) thinking_tokens: u64,
}

impl AnthropicUsageAcc {
    pub(super) fn update_from_object(&mut self, usage: &Map<String, Value>) {
        if let Some(v) = usage.get("input_tokens").and_then(Value::as_u64) {
            self.input_tokens = v;
        }
        if let Some(v) = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
        {
            self.cache_write_tokens = v;
        }
        if let Some(v) = usage.get("cache_read_input_tokens").and_then(Value::as_u64) {
            self.cache_read_tokens = v;
        }
        if let Some(v) = usage.get("output_tokens").and_then(Value::as_u64) {
            self.output_tokens = v;
        }
        if let Some(v) = usage
            .get("output_tokens_details")
            .and_then(|d| d.get("thinking_tokens"))
            .and_then(Value::as_u64)
            .or_else(|| {
                usage
                    .get("opencode")
                    .and_then(|o| o.get("tokens"))
                    .and_then(|t| t.get("reasoning"))
                    .and_then(Value::as_u64)
            })
        {
            self.thinking_tokens = v;
        }
    }

    pub(super) fn to_gemini_usage_metadata(self) -> Value {
        let prompt_token_count = self
            .input_tokens
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens);
        let cached_content_token_count = self.cache_read_tokens.min(prompt_token_count);
        let thoughts_token_count = self.thinking_tokens.min(self.output_tokens);
        let candidates_token_count = self.output_tokens.saturating_sub(thoughts_token_count);
        let total_token_count = prompt_token_count
            .saturating_add(candidates_token_count)
            .saturating_add(thoughts_token_count);

        json!({
            "promptTokenCount": prompt_token_count,
            "cachedContentTokenCount": cached_content_token_count,
            "candidatesTokenCount": candidates_token_count,
            "thoughtsTokenCount": thoughts_token_count,
            "totalTokenCount": total_token_count,
        })
    }
}

/// Translates a non-streaming Anthropic Messages JSON response into a unary Gemini
/// `:generateContent` `(http_status, json)` tuple and populates `extra_usage` with
/// `cache_creation_input_tokens` when present.
pub fn translate_messages_unary_response(
    config: &AnthropicTranslatorConfig,
    body: &[u8],
    extra_usage: Option<&ExtraUsageSlot>,
) -> Result<(u16, Value), ProviderError> {
    let parsed: Value = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream(format!(
            "upstream {} unary response contained malformed JSON",
            config.provider_display_name
        ))
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::Upstream(format!(
            "upstream {} unary response must be a JSON object",
            config.provider_display_name
        ))
    })?;

    if root.get("type").and_then(Value::as_str) == Some("error")
        || root.get("error").is_some_and(Value::is_object)
    {
        return Ok(sanitize_messages_error_json_with_messages(
            config.provider_display_name,
            &config.auth_error_message,
            &config.rate_limit_error_message,
            503,
            body,
        ));
    }

    let response_id = root
        .get("id")
        .and_then(Value::as_str)
        .and_then(companion_core::sanitize_response_id)
        .unwrap_or_else(|| synthesize_messages_response_id(config.synthetic_response_id_prefix));

    let finish_reason = map_messages_stop_reason(root.get("stop_reason").and_then(Value::as_str));

    let mut parts: Vec<Value> = Vec::new();
    let mut thinking_acc = AnthropicThinkingAccumulator::new();
    let mut synthetic_call_seq: u64 = 0;
    let mut total_tool_args_bytes: usize = 0;

    if let Some(content) = root.get("content").and_then(Value::as_array) {
        for block in content {
            let Some(block_obj) = block.as_object() else {
                continue;
            };
            match block_obj.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    let thinking_text = block_obj
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let signature = block_obj
                        .get("signature")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !thinking_text.is_empty() {
                        parts.push(json!({
                            "text": thinking_text,
                            "thought": true,
                        }));
                    }
                    if !signature.is_empty() {
                        thinking_acc.push_block(AnthropicThinkingBlock::Thinking {
                            thinking: thinking_text.to_string(),
                            signature: signature.to_string(),
                        });
                    }
                }
                Some("redacted_thinking") => {
                    if let Some(data) = block_obj
                        .get("data")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        thinking_acc.push_block(AnthropicThinkingBlock::RedactedThinking {
                            data: data.to_string(),
                        });
                    }
                }
                Some("text") => {
                    if let Some(text) = block_obj
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(sig) =
                            thinking_acc.drain_signature(&config.thought_signature_prefix)
                        {
                            parts.push(json!({
                                "text": "",
                                "thought": true,
                                "thoughtSignature": sig,
                            }));
                        }
                        parts.push(json!({ "text": text }));
                    }
                }
                Some("tool_use") => {
                    let raw_name = block_obj.get("name").and_then(Value::as_str).unwrap_or("");
                    if raw_name.len() > MAX_TOOL_CALL_NAME_BYTES {
                        return Err(ProviderError::Upstream(format!(
                            "upstream {} tool call name exceeded maximum size limit",
                            config.provider_display_name
                        )));
                    }
                    let name = raw_name.trim();
                    if name.is_empty() {
                        return Err(ProviderError::Upstream(format!(
                            "upstream {} tool_use block missing name",
                            config.provider_display_name
                        )));
                    }
                    if !is_valid_anthropic_identifier(name) {
                        return Err(ProviderError::Upstream(format!(
                            "upstream {} tool_use emitted invalid tool name",
                            config.provider_display_name
                        )));
                    }
                    let raw_id = block_obj.get("id").and_then(Value::as_str).unwrap_or("");
                    if raw_id.len() > MAX_TOOL_CALL_ID_BYTES {
                        return Err(ProviderError::Upstream(format!(
                            "upstream {} tool call id exceeded maximum size limit",
                            config.provider_display_name
                        )));
                    }
                    let call_id = if !raw_id.is_empty() {
                        raw_id.to_string()
                    } else {
                        synthetic_call_seq = synthetic_call_seq.wrapping_add(1);
                        format!("toolu_out_{synthetic_call_seq}")
                    };
                    let args = match block_obj.get("input") {
                        None | Some(Value::Null) => Value::Object(Map::new()),
                        Some(val @ Value::Object(_)) => {
                            let approx_len = serde_json::to_vec(val).map(|b| b.len()).unwrap_or(0);
                            let next_total = total_tool_args_bytes.saturating_add(approx_len);
                            if approx_len > DEFAULT_MAX_TOOL_CALL_ARGS_BYTES
                                || next_total > DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES
                            {
                                return Err(ProviderError::Upstream(format!(
                                    "upstream {} tool_use input exceeded maximum size limit",
                                    config.provider_display_name
                                )));
                            }
                            total_tool_args_bytes = next_total;
                            val.clone()
                        }
                        Some(_) => {
                            return Err(ProviderError::Upstream(format!(
                                "upstream {} tool_use input must be a JSON object",
                                config.provider_display_name
                            )));
                        }
                    };

                    let mut fc_part = Map::new();
                    fc_part.insert(
                        "functionCall".to_string(),
                        json!({
                            "id": call_id,
                            "name": name,
                            "args": args,
                        }),
                    );
                    if let Some(sig) =
                        thinking_acc.drain_signature(&config.thought_signature_prefix)
                    {
                        fc_part.insert("thoughtSignature".to_string(), Value::String(sig));
                    }
                    parts.push(Value::Object(fc_part));
                }
                _ => {}
            }
        }
    }

    if let Some(sig) = thinking_acc.drain_signature(&config.thought_signature_prefix) {
        parts.push(json!({
            "text": "",
            "thought": true,
            "thoughtSignature": sig,
        }));
    }

    let mut out = Map::new();
    out.insert(
        "candidates".to_string(),
        json!([{
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": finish_reason,
            "index": 0,
        }]),
    );
    out.insert("responseId".to_string(), Value::String(response_id));

    if let Some(usage_obj) = root.get("usage").and_then(Value::as_object) {
        let mut usage_acc = AnthropicUsageAcc::default();
        usage_acc.update_from_object(usage_obj);
        if let Some(slot) = extra_usage {
            slot.set_cache_write_tokens(usage_acc.cache_write_tokens);
        }
        out.insert(
            "usageMetadata".to_string(),
            usage_acc.to_gemini_usage_metadata(),
        );
    }

    Ok((200, Value::Object(out)))
}
