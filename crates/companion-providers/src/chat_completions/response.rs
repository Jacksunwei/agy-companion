use serde_json::{Map, Value, json};

use super::dialect::{ChatCompletionDialect, ObservedCallCost, ResolvedChatModel};
use super::reasoning::ReasoningDetailsAccumulator;
use crate::ProviderError;
use crate::translate_common::sanitize_upstream_error_slug;

/// Synthesizes a valid `responseId` with `prefix` when an upstream omits or sends an invalid `id`.
pub fn synthesize_chat_response_id(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4())
}

/// Parses a finite, non-negative USD float from a JSON number or string.
/// Rejects `NaN`, infinite, and negative values (`< 0.0`).
pub(crate) fn parse_finite_non_negative_f64(val: Option<&Value>) -> Option<f64> {
    let raw = match val? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if raw.is_finite() && raw >= 0.0 {
        Some(raw)
    } else {
        None
    }
}

/// Parses JSON tool call arguments per SPEC §3.4:
/// - Empty/whitespace `""` -> `{}` (0-arg tools)
/// - Malformed JSON or non-object JSON -> fail-closed `Err(ProviderError::Upstream)`
pub(crate) fn parse_tool_call_arguments(
    raw_args: &str,
    provider_display_name: &str,
) -> Result<Value, ProviderError> {
    if raw_args.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let val: Value = serde_json::from_str(raw_args).map_err(|_| {
        ProviderError::Upstream(format!(
            "upstream {provider_display_name} tool call emitted malformed JSON arguments"
        ))
    })?;
    if !val.is_object() {
        return Err(ProviderError::Upstream(format!(
            "upstream {provider_display_name} tool call arguments must be a JSON object"
        )));
    }
    Ok(val)
}

/// Maps an OpenAI/OpenRouter `finish_reason` to Gemini `finishReason`.
/// `"error"` aborts fail-closed via `Err(ProviderError::Upstream)`.
pub(crate) fn map_chat_finish_reason(
    raw: &str,
    provider_display_name: &str,
) -> Result<&'static str, ProviderError> {
    match raw {
        "stop" | "tool_calls" | "function_call" => Ok("STOP"),
        "length" => Ok("MAX_TOKENS"),
        "content_filter" => Ok("SAFETY"),
        "error" => Err(ProviderError::Upstream(format!(
            "upstream {provider_display_name} stream terminated with finish_reason=error"
        ))),
        _ => Ok("STOP"),
    }
}

/// Extracts Gemini `usageMetadata` JSON and [`ObservedCallCost`] from an OpenAI/OpenRouter
/// `usage` object.
pub(crate) fn extract_usage_and_cost(
    usage: &Map<String, Value>,
    response_id: Option<&str>,
    upstream_model: &str,
    canonical_model: &str,
) -> (Value, ObservedCallCost) {
    let prompt_tokens = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion_tokens = usage
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));

    let prompt_details = usage
        .get("prompt_tokens_details")
        .and_then(Value::as_object);
    let raw_cached_tokens = prompt_details
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // Guard against upstream reporting cached_tokens > prompt_tokens.
    let cached_tokens = raw_cached_tokens.min(prompt_tokens);
    let cache_write_tokens = prompt_details
        .and_then(|d| {
            d.get("cache_write_tokens")
                .or_else(|| d.get("cache_creation_input_tokens"))
        })
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let reasoning_tokens = usage
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // OpenAI Chat Completions `completion_tokens` includes `reasoning_tokens`, while canonical
    // `candidatesTokenCount` must exclude `thoughtsTokenCount` so downstream pricing does not
    // double-bill reasoning tokens.
    let candidates_tokens = completion_tokens.saturating_sub(reasoning_tokens);

    let cost_usd = parse_finite_non_negative_f64(usage.get("cost"));
    let upstream_inference_cost_usd = usage
        .get("cost_details")
        .and_then(|d| d.get("upstream_inference_cost"))
        .and_then(|v| parse_finite_non_negative_f64(Some(v)));
    let is_byok = usage
        .get("is_byok")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let gemini_usage = json!({
        "promptTokenCount": prompt_tokens,
        "cachedContentTokenCount": cached_tokens,
        "candidatesTokenCount": candidates_tokens,
        "thoughtsTokenCount": reasoning_tokens,
        "totalTokenCount": total_tokens,
    });

    let observed = ObservedCallCost {
        response_id: response_id.map(str::to_string),
        upstream_model: upstream_model.to_string(),
        canonical_model: canonical_model.to_string(),
        prompt_tokens,
        completion_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
        cost_usd,
        upstream_inference_cost_usd,
        is_byok,
    };

    (gemini_usage, observed)
}

/// Extracts strictly sanitized `(error_code, error_type)` metadata from an upstream Chat
/// Completions error JSON body (`error.code` as integer or safe string slug, `error.type` as safe
/// slug) for safe structured logging (S2). Never returns `error.message` or `error.metadata`.
pub(crate) fn extract_safe_chat_error_fields(body: &[u8]) -> (Option<String>, Option<String>) {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return (None, None);
    };
    extract_safe_chat_error_fields_from_value(&parsed)
}

pub(crate) fn extract_safe_chat_error_fields_from_value(
    v: &Value,
) -> (Option<String>, Option<String>) {
    let Some(err_obj) = v.get("error").and_then(Value::as_object) else {
        return (None, None);
    };
    let code = match err_obj.get("code") {
        Some(Value::Number(n)) => n.as_u64().map(|c| c.to_string()),
        Some(Value::String(s)) => sanitize_upstream_error_slug(Some(s)),
        _ => None,
    };
    let err_type = sanitize_upstream_error_slug(err_obj.get("type").and_then(Value::as_str));
    (code, err_type)
}

/// Maps an upstream Chat Completions HTTP status and bounded error body into a sanitized
/// `(http_status, gemini_error_json)` tuple with zero reflection of `error.message` or
/// `error.metadata` (S2).
///
/// Accepts both JSON integer `error.code` (e.g. OpenRouter `402`, `502`) and JSON string
/// `error.code` / `error.type` slugs.
pub fn sanitize_chat_completion_error_json(
    provider_display_name: &str,
    status: u16,
    upstream_body: &[u8],
) -> (u16, Value) {
    sanitize_chat_completion_error_json_with_hint(
        provider_display_name,
        status,
        upstream_body,
        None,
    )
}

/// Same as [`sanitize_chat_completion_error_json`], appending an optional actionable parenthetical
/// hint when the sanitized response maps to HTTP `404` (`NOT_FOUND`).
pub fn sanitize_chat_completion_error_json_with_hint(
    provider_display_name: &str,
    status: u16,
    upstream_body: &[u8],
    not_found_hint: Option<&str>,
) -> (u16, Value) {
    let parsed = serde_json::from_slice::<Value>(upstream_body).ok();
    let err_obj = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(Value::as_object);

    let int_code: Option<u16> = err_obj
        .and_then(|e| e.get("code"))
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok());

    let str_slug: Option<String> = err_obj.and_then(|e| {
        e.get("code")
            .and_then(Value::as_str)
            .and_then(|s| sanitize_upstream_error_slug(Some(s)))
            .or_else(|| {
                e.get("type")
                    .and_then(Value::as_str)
                    .and_then(|s| sanitize_upstream_error_slug(Some(s)))
            })
    });
    let code_str = str_slug.as_deref().unwrap_or("");

    // When upstream returned HTTP 200 with an embedded JSON `error.code` (e.g. OpenRouter mid-stream
    // or unary error object with `"code": 502` or `"code": 402`), prefer the embedded HTTP code.
    let effective_status = if (200..300).contains(&status) {
        int_code.unwrap_or(503)
    } else if int_code == Some(402) {
        402
    } else {
        status
    };

    let (mapped_status, grpc_status, base_message) = match (effective_status, code_str) {
        (402, _) | (_, "insufficient_credits" | "payment_required") => (
            402,
            "RESOURCE_EXHAUSTED",
            format!("{provider_display_name} account has insufficient credits"),
        ),
        (401, _)
        | (_, "authentication_error" | "invalid_api_key" | "token_expired" | "unauthorized") => (
            401,
            "UNAUTHENTICATED",
            format!(
                "{provider_display_name} API key was rejected — check your key in Antigravity Companion settings"
            ),
        ),
        (429, _)
        | (
            _,
            "rate_limit_exceeded" | "insufficient_quota" | "usage_limit_reached" | "quota_exceeded",
        ) => (
            429,
            "RESOURCE_EXHAUSTED",
            format!("{provider_display_name} rate limit or quota exceeded"),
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

    let message = if mapped_status == 404
        && let Some(hint) = not_found_hint.map(str::trim).filter(|s| !s.is_empty())
    {
        format!("{base_message} ({hint})")
    } else {
        base_message
    };

    (
        mapped_status,
        json!({
            "error": {
                "code": mapped_status,
                "message": message,
                "status": grpc_status,
            }
        }),
    )
}

/// Translates a unary `/v1/chat/completions` JSON response body into `(http_status, gemini_json)`,
/// firing the dialect's optional [`super::UsageCostObserver`] once when `usage` is present.
pub fn translate_chat_completion_unary_response<D: ChatCompletionDialect>(
    dialect: &D,
    resolved: &ResolvedChatModel,
    body: &[u8],
) -> Result<(u16, Value), ProviderError> {
    let provider_display = dialect.provider_display_name();
    let parsed: Value = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream(format!(
            "upstream {provider_display} unary response contained invalid JSON"
        ))
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::Upstream(format!(
            "upstream {provider_display} unary response must be a JSON object"
        ))
    })?;

    if root.get("error").is_some_and(|v| !v.is_null()) {
        return Ok(sanitize_chat_completion_error_json_with_hint(
            provider_display,
            200,
            body,
            dialect.not_found_error_hint(),
        ));
    }

    let response_id = root
        .get("id")
        .and_then(Value::as_str)
        .and_then(companion_core::sanitize_response_id)
        .unwrap_or_else(|| synthesize_chat_response_id(dialect.synthetic_response_id_prefix()));

    let choice = root
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ProviderError::Upstream(format!(
                "upstream {provider_display} unary response missing choices[0]"
            ))
        })?;

    let raw_finish = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop");
    let finish_reason = map_chat_finish_reason(raw_finish, provider_display)?;

    let message = choice
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ProviderError::Upstream(format!(
                "upstream {provider_display} unary response missing choices[0].message"
            ))
        })?;

    let mut parts: Vec<Value> = Vec::new();
    let mut reasoning_acc = ReasoningDetailsAccumulator::new();

    // 1. Collect reasoning text & polymorphic reasoning_details[].
    let mut thought_texts: Vec<String> = Vec::new();
    if let Some(details) = message.get("reasoning_details").and_then(Value::as_array) {
        thought_texts.extend(reasoning_acc.push_details(details));
    }
    if thought_texts.is_empty()
        && let Some(plain_reasoning) = message
            .get("reasoning")
            .or_else(|| message.get("reasoning_content"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        thought_texts.push(plain_reasoning.to_string());
    }

    let thought_sig = if dialect.supports_reasoning_details_roundtrip(&resolved.upstream_model) {
        reasoning_acc.encode_signature(dialect.thought_signature_prefix())
    } else {
        None
    };

    let joined_thought = thought_texts.join("");
    let mut sig_attached = false;
    if !joined_thought.is_empty() {
        let mut thought_part = Map::new();
        thought_part.insert("text".to_string(), Value::String(joined_thought));
        thought_part.insert("thought".to_string(), Value::Bool(true));
        if let Some(ref sig) = thought_sig {
            thought_part.insert("thoughtSignature".to_string(), Value::String(sig.clone()));
            sig_attached = true;
        }
        parts.push(Value::Object(thought_part));
    }

    // 2. Visible assistant text.
    if let Some(content) = message.get("content").and_then(Value::as_str)
        && !content.is_empty()
    {
        parts.push(json!({ "text": content }));
    }

    // 3. Tool calls.
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for (idx, tc) in tool_calls.iter().enumerate() {
            let Some(tc_obj) = tc.as_object() else {
                continue;
            };
            let func = tc_obj
                .get("function")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    ProviderError::Upstream(format!(
                        "upstream {provider_display} tool call missing function object"
                    ))
                })?;
            let name = func
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ProviderError::Upstream(format!(
                        "upstream {provider_display} tool call missing function name"
                    ))
                })?;
            let raw_args = func.get("arguments").and_then(Value::as_str).unwrap_or("");
            let args = parse_tool_call_arguments(raw_args, provider_display)?;
            let call_id = tc_obj
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_out_{}", idx + 1));

            let mut part = Map::new();
            part.insert(
                "functionCall".to_string(),
                json!({
                    "id": call_id,
                    "name": name,
                    "args": args,
                }),
            );
            // If encrypted-only reasoning_details arrived with no preceding text/thought part,
            // attach thoughtSignature onto the first functionCall part per SPEC §3.4.
            if !sig_attached
                && parts.is_empty()
                && let Some(ref sig) = thought_sig
            {
                part.insert("thoughtSignature".to_string(), Value::String(sig.clone()));
                sig_attached = true;
            }
            parts.push(Value::Object(part));
        }
    }

    // If reasoning_details was encrypted-only and preceded by text (or no functionCall existed),
    // carry thoughtSignature on an empty thought part so it round-trips cleanly.
    if !sig_attached && let Some(sig) = thought_sig {
        parts.insert(
            0,
            json!({
                "text": "",
                "thought": true,
                "thoughtSignature": sig,
            }),
        );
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
    out.insert("responseId".to_string(), Value::String(response_id.clone()));

    if let Some(usage_obj) = root.get("usage").and_then(Value::as_object) {
        let (gemini_usage, observed) = extract_usage_and_cost(
            usage_obj,
            Some(&response_id),
            &resolved.upstream_model,
            &resolved.canonical_model,
        );
        out.insert("usageMetadata".to_string(), gemini_usage);
        if let Some(observer) = dialect.usage_cost_observer() {
            observer.on_call_usage(observed);
        }
    }

    Ok((200, Value::Object(out)))
}
