use serde_json::{Map, Value, json};

use crate::ProviderError;

/// Maximum aggregated payload budget for unary `:generateContent` translation.
pub const DEFAULT_MAX_UNARY_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Extracts strictly sanitized `(error_code, error_type)` slug metadata from an upstream Codex
/// error JSON payload (`error.{code,type}` or `response.error.{code,type}`) for safe logging (S2).
/// Never returns `error.message`, secrets, whitespace, or strings longer than 64 ASCII slug chars.
pub(crate) fn extract_safe_codex_error_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return (None, None);
    };
    extract_safe_codex_error_fields_from_value(&parsed)
}

pub(super) fn extract_safe_codex_error_fields_from_value(
    v: &Value,
) -> (Option<String>, Option<String>) {
    let Some(err_obj) = v
        .get("error")
        .or_else(|| v.get("response").and_then(|r| r.get("error")))
    else {
        return (None, None);
    };
    let code = sanitize_codex_error_slug(err_obj.get("code").and_then(Value::as_str));
    let err_type = sanitize_codex_error_slug(err_obj.get("type").and_then(Value::as_str));
    (code, err_type)
}

pub(super) fn sanitize_codex_error_slug(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if trimmed.starts_with("AIza")
        || trimmed.starts_with("sk-")
        || trimmed.starts_with("eyJ")
        || trimmed.starts_with("ghp_")
    {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Maps an upstream Codex HTTP status and bounded error body (or SSE `response.failed`/`error`
/// JSON) into a sanitized `(http_status, gemini_error_json)` tuple with zero token/credential
/// reflection.
pub fn sanitize_codex_error_json(status: u16, upstream_body: &[u8]) -> (u16, Value) {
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
        | (_, "authentication_error" | "invalid_api_key" | "token_expired" | "unauthorized") => (
            401,
            "UNAUTHENTICATED",
            "OpenAI Codex session expired — sign in again",
        ),
        (429, _)
        | (
            _,
            "rate_limit_exceeded" | "insufficient_quota" | "usage_limit_reached" | "quota_exceeded",
        ) => (
            429,
            "RESOURCE_EXHAUSTED",
            "ChatGPT Codex quota limit reached",
        ),
        (_, "context_length_exceeded") => (
            400,
            "INVALID_ARGUMENT",
            "Request exceeds OpenAI Codex model context limit",
        ),
        (_, "model_not_found") => (
            404,
            "NOT_FOUND",
            "Requested OpenAI Codex model is not available",
        ),
        (400, _) | (_, "invalid_request_error") => (
            400,
            "INVALID_ARGUMENT",
            "OpenAI Codex rejected the request as invalid",
        ),
        (403, _) => (
            403,
            "PERMISSION_DENIED",
            "OpenAI Codex access denied for this account or model",
        ),
        (404, _) => (404, "NOT_FOUND", "OpenAI Codex endpoint or model not found"),
        (408, _) => (
            408,
            "DEADLINE_EXCEEDED",
            "OpenAI Codex upstream request timed out",
        ),
        (code, _) if (400..500).contains(&code) => (
            code,
            "INVALID_ARGUMENT",
            "OpenAI Codex rejected the request",
        ),
        (501, _) => (
            501,
            "UNIMPLEMENTED",
            "OpenAI Codex upstream endpoint is not implemented",
        ),
        (504, _) => (
            504,
            "DEADLINE_EXCEEDED",
            "OpenAI Codex upstream request timed out",
        ),
        (code, _) if (500..600).contains(&code) => {
            (503, "UNAVAILABLE", "OpenAI Codex upstream service error")
        }
        _ => (503, "UNAVAILABLE", "OpenAI Codex upstream service error"),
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
                "upstream Codex unary response exceeded maximum size limit".to_string(),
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
