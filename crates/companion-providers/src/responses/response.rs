use serde_json::{Map, Value, json};

use super::dialect::ResponsesTranslatorConfig;
use super::reasoning::encode_responses_reasoning_signature;
use crate::ProviderError;
pub use crate::translate_common::DEFAULT_MAX_UNARY_RESPONSE_BYTES;
use crate::translate_common::{DEFAULT_MAX_TOOL_CALL_ARGS_BYTES, sanitize_upstream_error_slug};

/// Extracts strictly sanitized `(error_code, error_type)` slug metadata from an upstream Responses
/// API error JSON payload (`error.{code,type}` or `response.error.{code,type}`) for safe logging
/// (S2). Never returns `error.message`, secrets, whitespace, or strings longer than 64 ASCII slug
/// chars.
pub fn extract_safe_responses_error_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return (None, None);
    };
    extract_safe_responses_error_fields_from_value(&parsed)
}

pub(crate) fn extract_safe_responses_error_fields_from_value(
    v: &Value,
) -> (Option<String>, Option<String>) {
    let Some(err_obj) = v
        .get("error")
        .or_else(|| v.get("response").and_then(|r| r.get("error")))
    else {
        return (None, None);
    };
    let code = sanitize_upstream_error_slug(err_obj.get("code").and_then(Value::as_str));
    let err_type = sanitize_upstream_error_slug(err_obj.get("type").and_then(Value::as_str));
    (code, err_type)
}

/// Maps an upstream Responses API HTTP status and bounded error body (or SSE
/// `response.failed`/`error` JSON) into a sanitized `(http_status, gemini_error_json)` tuple with
/// zero token/credential reflection using standard provider-named auth and rate-limit messages.
pub fn sanitize_responses_error_json(
    provider_display_name: &str,
    status: u16,
    upstream_body: &[u8],
) -> (u16, Value) {
    let auth_msg =
        format!("{provider_display_name} authentication failed — check API key or session");
    let rate_limit_msg = format!("{provider_display_name} rate limit or quota reached");
    sanitize_responses_error_json_with_messages(
        provider_display_name,
        &auth_msg,
        &rate_limit_msg,
        status,
        upstream_body,
    )
}

/// Maps an upstream Responses API HTTP status and bounded error body (or SSE
/// `response.failed`/`error` JSON) into a sanitized `(http_status, gemini_error_json)` tuple with
/// dialect-customized 401 and 429 messages and zero token/credential reflection.
pub fn sanitize_responses_error_json_with_messages(
    provider_display_name: &str,
    auth_error_message: &str,
    rate_limit_error_message: &str,
    status: u16,
    upstream_body: &[u8],
) -> (u16, Value) {
    let parsed = serde_json::from_slice::<Value>(upstream_body).ok();
    let code_str = parsed
        .as_ref()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("response").and_then(|r| r.get("error")))
                .and_then(|e| {
                    e.get("code")
                        .and_then(Value::as_str)
                        .or_else(|| e.get("type").and_then(Value::as_str))
                })
        })
        .unwrap_or("");

    let (mapped_status, grpc_status, message) = match (status, code_str) {
        (401, _)
        | (_, "authentication_error" | "invalid_api_key" | "token_expired" | "unauthorized") => {
            (401, "UNAUTHENTICATED", auth_error_message.to_string())
        }
        (429, _)
        | (
            _,
            "rate_limit_exceeded" | "insufficient_quota" | "usage_limit_reached" | "quota_exceeded",
        ) => (
            429,
            "RESOURCE_EXHAUSTED",
            rate_limit_error_message.to_string(),
        ),
        (_, "context_length_exceeded") => (
            400,
            "INVALID_ARGUMENT",
            format!("Request exceeds {provider_display_name} model context limit"),
        ),
        (_, "model_not_found") => (
            404,
            "NOT_FOUND",
            format!("Requested {provider_display_name} model is not available"),
        ),
        (400, _) | (_, "invalid_request_error") => (
            400,
            "INVALID_ARGUMENT",
            format!("{provider_display_name} rejected the request as invalid"),
        ),
        (403, _) => (
            403,
            "PERMISSION_DENIED",
            format!("{provider_display_name} access denied for this account or model"),
        ),
        (404, _) => (
            404,
            "NOT_FOUND",
            format!("{provider_display_name} endpoint or model not found"),
        ),
        (408, _) => (
            408,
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
        (504, _) => (
            504,
            "DEADLINE_EXCEEDED",
            format!("{provider_display_name} upstream request timed out"),
        ),
        (code, _) if (500..600).contains(&code) => (
            503,
            "UNAVAILABLE",
            format!("{provider_display_name} upstream service error"),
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

pub(super) fn map_responses_finish_reason(
    incomplete_reason: Option<&str>,
    is_incomplete: bool,
) -> &'static str {
    match incomplete_reason {
        Some("max_output_tokens") => "MAX_TOKENS",
        Some("content_filter") => "SAFETY",
        _ if is_incomplete => "MAX_TOKENS",
        _ => "STOP",
    }
}

pub(super) fn extract_responses_usage_metadata(usage: &Map<String, Value>) -> Value {
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_tokens = usage
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let reasoning_tokens = usage
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| input_tokens.saturating_add(output_tokens));
    // OpenAI Responses `output_tokens` includes `reasoning_tokens`, while canonical
    // `candidatesTokenCount` must exclude `thoughtsTokenCount` so downstream pricing does not
    // double-bill reasoning tokens.
    let candidates_tokens = output_tokens.saturating_sub(reasoning_tokens);

    json!({
        "promptTokenCount": input_tokens,
        "cachedContentTokenCount": cached_tokens,
        "candidatesTokenCount": candidates_tokens,
        "thoughtsTokenCount": reasoning_tokens,
        "totalTokenCount": total_tokens
    })
}

pub(super) fn join_reasoning_summary_parts(summary: &[Value]) -> String {
    join_reasoning_parts_of_type(summary, "summary_text")
}

pub(super) fn join_reasoning_content_parts(content: &[Value]) -> String {
    join_reasoning_parts_of_type(content, "reasoning_text")
}

fn join_reasoning_parts_of_type(parts: &[Value], part_type: &str) -> String {
    let mut combined = String::new();
    let mut trailing_newlines = 0u8;
    for text in parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some(part_type))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
    {
        if !combined.is_empty() {
            let leading_newlines = text.bytes().take_while(|&b| b == b'\n').count();
            let existing_newlines = usize::from(trailing_newlines).saturating_add(leading_newlines);
            let needed = 2usize.saturating_sub(existing_newlines);
            for _ in 0..needed {
                combined.push('\n');
            }
        }
        combined.push_str(text);
        trailing_newlines = update_trailing_newlines(trailing_newlines, text);
    }
    combined
}

pub(super) fn update_trailing_newlines(prev: u8, emitted: &str) -> u8 {
    let mut count = prev;
    for b in emitted.bytes() {
        if b == b'\n' {
            count = count.saturating_add(1).min(2);
        } else {
            count = 0;
        }
    }
    count
}

pub(super) fn parse_function_call_arguments(
    raw_args: &str,
    max_bytes: usize,
    provider_display_name: &str,
) -> Result<Value, ProviderError> {
    if raw_args.len() > max_bytes {
        return Err(ProviderError::Upstream(format!(
            "upstream {provider_display_name} function call arguments exceeded maximum size limit"
        )));
    }
    if raw_args.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let val: Value = serde_json::from_str(raw_args).map_err(|_| {
        ProviderError::Upstream(format!(
            "upstream {provider_display_name} function call emitted malformed JSON arguments"
        ))
    })?;
    if !val.is_object() {
        return Err(ProviderError::Upstream(format!(
            "upstream {provider_display_name} function call arguments must be a JSON object"
        )));
    }
    Ok(val)
}

/// Translates a non-streaming OpenAI Responses API JSON object into a unary Gemini
/// `:generateContent` `(http_status, json)` tuple.
pub fn translate_responses_unary_json(
    config: &ResponsesTranslatorConfig,
    body: &[u8],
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

    if root.get("status").and_then(Value::as_str) == Some("failed")
        || root.get("error").is_some_and(Value::is_object)
    {
        return Ok(sanitize_responses_error_json_with_messages(
            config.provider_display_name,
            &config.auth_error_message,
            &config.rate_limit_error_message,
            503,
            body,
        ));
    }

    let mut parts: Vec<Value> = Vec::new();
    let mut synthetic_call_seq: u64 = 0;

    if let Some(output) = root.get("output").and_then(Value::as_array) {
        for item in output {
            let Some(item_obj) = item.as_object() else {
                continue;
            };
            match item_obj.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    let id = item_obj
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    let summary_arr = item_obj.get("summary").and_then(Value::as_array);
                    let mut summary_text = summary_arr
                        .map(|s| join_reasoning_summary_parts(s))
                        .unwrap_or_default();
                    if summary_text.is_empty()
                        && let Some(content_arr) = item_obj.get("content").and_then(Value::as_array)
                    {
                        summary_text = join_reasoning_content_parts(content_arr);
                    }
                    let thought_sig = if config.include_encrypted_reasoning {
                        item_obj
                            .get("encrypted_content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .and_then(|ec| {
                                encode_responses_reasoning_signature(
                                    config.thought_signature_prefix,
                                    id,
                                    summary_arr.cloned().unwrap_or_default(),
                                    ec,
                                )
                            })
                    } else {
                        None
                    };

                    if !summary_text.is_empty() || thought_sig.is_some() {
                        let mut part_map = Map::new();
                        part_map.insert("text".to_string(), Value::String(summary_text));
                        part_map.insert("thought".to_string(), Value::Bool(true));
                        if let Some(sig) = thought_sig {
                            part_map.insert("thoughtSignature".to_string(), Value::String(sig));
                        }
                        parts.push(Value::Object(part_map));
                    }
                }
                Some("message") => {
                    if let Some(content) = item_obj.get("content").and_then(Value::as_array) {
                        for block in content {
                            let Some(block_obj) = block.as_object() else {
                                continue;
                            };
                            if block_obj.get("type").and_then(Value::as_str) == Some("output_text")
                                && let Some(text) = block_obj.get("text").and_then(Value::as_str)
                                && !text.is_empty()
                            {
                                parts.push(json!({ "text": text }));
                            }
                        }
                    }
                }
                Some("function_call") => {
                    let item_id = item_obj.get("id").and_then(Value::as_str);
                    let call_id = item_obj
                        .get("call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| item_id.filter(|s| !s.is_empty()).map(str::to_string))
                        .unwrap_or_else(|| {
                            synthetic_call_seq = synthetic_call_seq.wrapping_add(1);
                            format!("call_out_{synthetic_call_seq}")
                        });

                    let name = item_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ProviderError::Upstream(format!(
                                "upstream {} function_call item missing name",
                                config.provider_display_name
                            ))
                        })?;

                    let raw_args = item_obj
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let parsed_args = parse_function_call_arguments(
                        raw_args,
                        DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
                        config.provider_display_name,
                    )?;

                    parts.push(json!({
                        "functionCall": {
                            "id": call_id,
                            "name": name,
                            "args": parsed_args
                        }
                    }));
                }
                _ => {}
            }
        }
    }

    let incomplete_reason = root
        .get("incomplete_details")
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str);
    let is_incomplete = root.get("status").and_then(Value::as_str) == Some("incomplete");
    let finish_reason = map_responses_finish_reason(incomplete_reason, is_incomplete);

    let mut candidate = Map::new();
    candidate.insert(
        "content".to_string(),
        json!({
            "role": "model",
            "parts": parts
        }),
    );
    candidate.insert(
        "finishReason".to_string(),
        Value::String(finish_reason.to_string()),
    );
    candidate.insert("index".to_string(), json!(0));

    let mut out = Map::new();
    out.insert(
        "candidates".to_string(),
        Value::Array(vec![Value::Object(candidate)]),
    );
    if let Some(usage) = root.get("usage").and_then(Value::as_object) {
        out.insert(
            "usageMetadata".to_string(),
            extract_responses_usage_metadata(usage),
        );
    }
    if let Some(resp_id) = root
        .get("id")
        .and_then(Value::as_str)
        .and_then(companion_core::sanitize_response_id)
    {
        out.insert("responseId".to_string(), Value::String(resp_id));
    }

    Ok((200, Value::Object(out)))
}

/// Aggregates translated Gemini SSE chunks into a single unary Gemini `:generateContent` JSON
/// response with a bounded memory budget.
#[derive(Debug)]
pub struct UnaryGeminiAggregator {
    parts: Vec<Value>,
    finish_reason: Option<String>,
    usage_metadata: Option<Value>,
    response_id: Option<String>,
    error_frame: Option<(u16, Value)>,
    accumulated_bytes: usize,
    max_bytes: usize,
}

impl Default for UnaryGeminiAggregator {
    fn default() -> Self {
        Self::new()
    }
}

impl UnaryGeminiAggregator {
    pub fn new() -> Self {
        Self::with_max_bytes(DEFAULT_MAX_UNARY_RESPONSE_BYTES)
    }

    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            parts: Vec::new(),
            finish_reason: None,
            usage_metadata: None,
            response_id: None,
            error_frame: None,
            accumulated_bytes: 0,
            max_bytes,
        }
    }

    pub fn push_chunk(&mut self, chunk: Value) -> Result<(), ProviderError> {
        if let Some(err_obj) = chunk.get("error").and_then(Value::as_object) {
            let code = err_obj
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|c| u16::try_from(c).ok())
                .unwrap_or(503);
            self.error_frame = Some((code, chunk));
            return Ok(());
        }

        if let Some(resp_id) = chunk
            .get("responseId")
            .and_then(Value::as_str)
            .and_then(companion_core::sanitize_response_id)
        {
            self.response_id = Some(resp_id);
        }

        if let Some(usage) = chunk.get("usageMetadata")
            && usage.is_object()
        {
            self.usage_metadata = Some(usage.clone());
        }

        if let Some(candidate) = chunk
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_object)
        {
            if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                self.finish_reason = Some(reason.to_string());
            }

            if let Some(parts) = candidate
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    self.push_part(part)?;
                }
            }
        }

        Ok(())
    }

    fn push_part(&mut self, part: &Value) -> Result<(), ProviderError> {
        let Some(obj) = part.as_object() else {
            return Ok(());
        };

        if let Some(text) = obj.get("text").and_then(Value::as_str) {
            let thought_sig = obj
                .get("thoughtSignature")
                .or_else(|| obj.get("thought_signature"))
                .and_then(Value::as_str);
            let added_bytes = text.len().saturating_add(thought_sig.map_or(0, str::len));
            self.account_bytes(added_bytes)?;
            let is_thought = obj.get("thought").and_then(Value::as_bool) == Some(true);
            if let Some(last) = self.parts.last_mut().and_then(Value::as_object_mut)
                && last.get("text").is_some()
                && (last.get("thought").and_then(Value::as_bool) == Some(true)) == is_thought
                && !last.contains_key("thoughtSignature")
            {
                if let Some(Value::String(existing)) = last.get_mut("text") {
                    existing.push_str(text);
                }
                if let Some(sig) = thought_sig {
                    last.insert(
                        "thoughtSignature".to_string(),
                        Value::String(sig.to_string()),
                    );
                }
                return Ok(());
            }
            let mut part_map = Map::new();
            part_map.insert("text".to_string(), Value::String(text.to_string()));
            if is_thought {
                part_map.insert("thought".to_string(), Value::Bool(true));
            }
            if let Some(sig) = thought_sig {
                part_map.insert(
                    "thoughtSignature".to_string(),
                    Value::String(sig.to_string()),
                );
            }
            self.parts.push(Value::Object(part_map));
            return Ok(());
        }

        if obj.contains_key("functionCall") {
            let approx_len = serde_json::to_string(part).map(|s| s.len()).unwrap_or(0);
            self.account_bytes(approx_len)?;
            self.parts.push(part.clone());
        }

        Ok(())
    }

    fn account_bytes(&mut self, added: usize) -> Result<(), ProviderError> {
        let next = self.accumulated_bytes.saturating_add(added);
        if next > self.max_bytes {
            return Err(ProviderError::Upstream(
                "upstream unary response exceeded maximum size limit".to_string(),
            ));
        }
        self.accumulated_bytes = next;
        Ok(())
    }

    pub fn has_error_frame(&self) -> bool {
        self.error_frame.is_some()
    }

    pub fn finish(self) -> Result<(u16, Value), ProviderError> {
        if let Some((status, err_json)) = self.error_frame {
            return Ok((status, err_json));
        }

        let mut candidate = Map::new();
        candidate.insert(
            "content".to_string(),
            json!({
                "role": "model",
                "parts": self.parts
            }),
        );
        if let Some(reason) = self.finish_reason {
            candidate.insert("finishReason".to_string(), Value::String(reason));
        }
        candidate.insert("index".to_string(), json!(0));

        let mut root = Map::new();
        root.insert(
            "candidates".to_string(),
            Value::Array(vec![Value::Object(candidate)]),
        );
        if let Some(usage) = self.usage_metadata {
            root.insert("usageMetadata".to_string(), usage);
        }
        if let Some(resp_id) = self.response_id {
            root.insert("responseId".to_string(), Value::String(resp_id));
        }

        Ok((200, Value::Object(root)))
    }
}
