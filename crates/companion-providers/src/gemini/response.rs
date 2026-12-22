use bytes::Bytes;
use serde_json::{Map, Value};

use super::reasoning::{SKIP_THOUGHT_SIGNATURE_VALIDATOR, encode_aistudio_thought_signature};

/// Fast byte-slice scan checking whether `thoughtSignature` or `thought_signature` appears.
pub(crate) fn contains_thought_signature_key(haystack: &[u8]) -> bool {
    const CAMEL: &[u8] = b"thoughtSignature";
    const SNAKE: &[u8] = b"thought_signature";
    let mut i = 0;
    while let Some(rel) = haystack[i..].iter().position(|&b| b == b't') {
        let pos = i + rel;
        let rest = &haystack[pos..];
        if rest.starts_with(CAMEL) || rest.starts_with(SNAKE) {
            return true;
        }
        i = pos + 1;
    }
    false
}

/// Walks a parsed Gemini unary response object, SSE chunk object, or JSON array (`:streamGenerateContent`
/// without `alt=sse`) and wraps any non-sentinel `thoughtSignature`/`thought_signature` values in
/// `candidates[].content.parts[]` (and `response.candidates[].content.parts[]`) using `prefix`.
///
/// Returns `true` if any `thoughtSignature` value was wrapped or any `thought_signature` key was
/// canonicalized.
pub(crate) fn wrap_gemini_response_value(value: &mut Value, prefix: &str) -> bool {
    match value {
        Value::Object(obj) => wrap_gemini_response_object(obj, prefix),
        Value::Array(items) => {
            let mut mutated = false;
            for item in items.iter_mut() {
                if let Some(obj) = item.as_object_mut()
                    && wrap_gemini_response_object(obj, prefix)
                {
                    mutated = true;
                }
            }
            mutated
        }
        _ => false,
    }
}

fn wrap_gemini_response_object(obj: &mut Map<String, Value>, prefix: &str) -> bool {
    let mut mutated = false;
    if let Some(Value::Array(candidates)) = obj.get_mut("candidates")
        && wrap_candidates_array(candidates, prefix)
    {
        mutated = true;
    }
    if let Some(Value::Object(resp_obj)) = obj.get_mut("response")
        && let Some(Value::Array(candidates)) = resp_obj.get_mut("candidates")
        && wrap_candidates_array(candidates, prefix)
    {
        mutated = true;
    }
    mutated
}

fn wrap_candidates_array(candidates: &mut [Value], prefix: &str) -> bool {
    let mut mutated = false;
    for candidate in candidates.iter_mut() {
        let Some(parts) = candidate
            .as_object_mut()
            .and_then(|c| c.get_mut("content"))
            .and_then(Value::as_object_mut)
            .and_then(|content| content.get_mut("parts"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };

        for part in parts.iter_mut() {
            let Some(part_map) = part.as_object_mut() else {
                continue;
            };
            if let Some(snake_val) = part_map.remove("thought_signature") {
                if !part_map.contains_key("thoughtSignature") {
                    part_map.insert("thoughtSignature".to_string(), snake_val);
                }
                mutated = true;
            }
            if let Some(Value::String(sig)) = part_map.get_mut("thoughtSignature")
                && sig != SKIP_THOUGHT_SIGNATURE_VALIDATOR
                && let Some(wrapped) = encode_aistudio_thought_signature(prefix, sig)
            {
                *sig = wrapped;
                mutated = true;
            }
        }
    }
    mutated
}

/// Fast-path unary (`:generateContent`) and non-SSE JSON array (`:streamGenerateContent` without
/// `alt=sse`) response rewriter. Returns `body` zero-copy untouched when no `thoughtSignature`
/// needs wrapping or canonicalization.
pub(crate) fn rewrite_gemini_unary_or_array_body(body: Bytes, prefix: &str) -> Bytes {
    if !contains_thought_signature_key(&body) {
        return body;
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    if !wrap_gemini_response_value(&mut value, prefix) {
        return body;
    }
    serde_json::to_vec(&value).map_or(body, Bytes::from)
}
