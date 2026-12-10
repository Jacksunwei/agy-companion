use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Default namespaced prefix identifying encrypted OpenAI Responses reasoning items serialized
/// inside a Gemini `thoughtSignature` for stateless (`store: false`) multi-turn circulation.
pub const RESPONSES_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:resp:v1:";
/// Maximum encoded byte length of a Responses API `thoughtSignature` (OOM guard).
pub const MAX_RESPONSES_REASONING_SIGNATURE_BYTES: usize = 512 * 1024;
const MAX_RESPONSES_REASONING_ID_LEN: usize = 256;
const MAX_RESPONSES_REASONING_SUMMARY_ITEMS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReasoningRequest {
    pub(crate) effort: Option<&'static str>,
    pub(crate) include_summary: bool,
}

/// Extracts Gemini `generationConfig.thinkingConfig` into an optional [`ReasoningRequest`].
///
/// When `thinkingConfig` is absent, returns `Some(ReasoningRequest { effort: None, include_summary: true })`
/// if `default_when_omitted` is `true`, or `None` otherwise.
pub(crate) fn extract_reasoning_config(
    root: &Map<String, Value>,
    default_when_omitted: bool,
) -> Option<ReasoningRequest> {
    let thinking_cfg = root
        .get("generationConfig")
        .or_else(|| root.get("generation_config"))
        .and_then(Value::as_object)
        .and_then(|gen_cfg| {
            gen_cfg
                .get("thinkingConfig")
                .or_else(|| gen_cfg.get("thinking_config"))
                .and_then(Value::as_object)
        });

    let Some(thinking_cfg) = thinking_cfg else {
        return default_when_omitted.then_some(ReasoningRequest {
            effort: None,
            include_summary: true,
        });
    };

    let include_summary = thinking_cfg
        .get("includeThoughts")
        .or_else(|| thinking_cfg.get("include_thoughts"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    if let Some(level) = thinking_cfg
        .get("thinkingLevel")
        .or_else(|| thinking_cfg.get("thinking_level"))
    {
        match level {
            Value::String(s) => {
                let normalized = s.trim().to_ascii_uppercase();
                let bare = normalized
                    .strip_prefix("THINKING_LEVEL_")
                    .unwrap_or(normalized.as_str());
                match bare {
                    "NONE" | "OFF" => return None,
                    "MINIMAL" | "LOW" => {
                        return Some(ReasoningRequest {
                            effort: Some("low"),
                            include_summary,
                        });
                    }
                    "MEDIUM" => {
                        return Some(ReasoningRequest {
                            effort: Some("medium"),
                            include_summary,
                        });
                    }
                    "HIGH" => {
                        return Some(ReasoningRequest {
                            effort: Some("high"),
                            include_summary,
                        });
                    }
                    "XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA" | "MAX" => {
                        return Some(ReasoningRequest {
                            effort: Some("xhigh"),
                            include_summary,
                        });
                    }
                    "MODEL_DEFAULT" | "UNSPECIFIED" => {
                        // Fall through to optional thinkingBudget, or default effort with summary.
                    }
                    _ => {}
                }
            }
            Value::Number(n) => match n.as_i64() {
                Some(1) => {
                    return Some(ReasoningRequest {
                        effort: Some("low"),
                        include_summary,
                    });
                }
                Some(2) => {
                    return Some(ReasoningRequest {
                        effort: Some("medium"),
                        include_summary,
                    });
                }
                Some(3) => {
                    return Some(ReasoningRequest {
                        effort: Some("high"),
                        include_summary,
                    });
                }
                Some(7) => {
                    return Some(ReasoningRequest {
                        effort: Some("xhigh"),
                        include_summary,
                    });
                }
                // 0 is THINKING_LEVEL_UNSPECIFIED in Antigravity's proto enum.
                _ => {}
            },
            _ => {}
        }
    }

    if let Some(budget) = thinking_cfg
        .get("thinkingBudget")
        .or_else(|| thinking_cfg.get("thinking_budget"))
        .and_then(Value::as_i64)
    {
        if budget <= 0 {
            return None;
        }
        let effort = if budget <= 2048 {
            "low"
        } else if budget <= 8192 {
            "medium"
        } else {
            "high"
        };
        return Some(ReasoningRequest {
            effort: Some(effort),
            include_summary,
        });
    }

    Some(ReasoningRequest {
        effort: None,
        include_summary,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponsesReasoningSignaturePayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub summary: Vec<Value>,
    pub encrypted_content: String,
}

/// Encodes an encrypted Responses API reasoning item into a base64-wrapped Gemini
/// `thoughtSignature` envelope namespaced by `prefix`.
pub fn encode_responses_reasoning_signature(
    prefix: &str,
    id: Option<&str>,
    summary: Vec<Value>,
    encrypted_content: &str,
) -> Option<String> {
    if prefix.is_empty() || encrypted_content.trim().is_empty() {
        return None;
    }
    let clean_id = id
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= MAX_RESPONSES_REASONING_ID_LEN)
        .map(str::to_string);
    let clean_summary: Vec<Value> = summary
        .into_iter()
        .filter(Value::is_object)
        .take(MAX_RESPONSES_REASONING_SUMMARY_ITEMS)
        .collect();

    let payload = ResponsesReasoningSignaturePayload {
        id: clean_id,
        summary: clean_summary,
        encrypted_content: encrypted_content.to_string(),
    };
    let json_bytes = serde_json::to_vec(&payload).ok()?;
    let raw_len = prefix.len().saturating_add(json_bytes.len());
    let encoded_len = raw_len.div_ceil(3).saturating_mul(4);
    if encoded_len > MAX_RESPONSES_REASONING_SIGNATURE_BYTES {
        tracing::warn!(
            encoded_len,
            max_bytes = MAX_RESPONSES_REASONING_SIGNATURE_BYTES,
            "dropping oversized Responses reasoning signature"
        );
        return None;
    }
    // Encode the entire `<prefix><json>` envelope as standard base64 so Gemini proto3
    // `bytes thought_signature` decoders (e.g. Antigravity's Go `protojson`) accept and
    // round-trip it cleanly without rejecting non-base64 separator characters.
    let mut envelope = Vec::with_capacity(raw_len);
    envelope.extend_from_slice(prefix.as_bytes());
    envelope.extend_from_slice(&json_bytes);
    let out = STANDARD.encode(&envelope);
    if out.len() > MAX_RESPONSES_REASONING_SIGNATURE_BYTES {
        return None;
    }
    Some(out)
}

fn decode_base64_tolerant(input: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(input)
        .or_else(|_| STANDARD_NO_PAD.decode(input))
        .or_else(|_| URL_SAFE.decode(input))
        .or_else(|_| URL_SAFE_NO_PAD.decode(input))
        .ok()
}

/// Decodes a Gemini `thoughtSignature` envelope namespaced by `prefix`, supporting both
/// proto3-compatible base64 envelopes (`base64(<prefix><json>)`) and legacy `<prefix><base64(json)>`.
pub fn decode_responses_reasoning_signature(
    prefix: &str,
    sig: &str,
) -> Option<ResponsesReasoningSignaturePayload> {
    if prefix.is_empty() || sig.is_empty() || sig.len() > MAX_RESPONSES_REASONING_SIGNATURE_BYTES {
        return None;
    }

    let json_bytes = if let Some(encoded) = sig.strip_prefix(prefix) {
        if encoded.is_empty() {
            return None;
        }
        decode_base64_tolerant(encoded)?
    } else {
        let envelope = decode_base64_tolerant(sig)?;
        let rest = envelope.strip_prefix(prefix.as_bytes())?;
        rest.to_vec()
    };

    let mut payload: ResponsesReasoningSignaturePayload =
        serde_json::from_slice(&json_bytes).ok()?;
    if payload.encrypted_content.trim().is_empty() {
        return None;
    }
    if let Some(ref id) = payload.id
        && (id.trim().is_empty() || id.len() > MAX_RESPONSES_REASONING_ID_LEN)
    {
        return None;
    }
    payload.summary.retain(Value::is_object);
    if payload.summary.len() > MAX_RESPONSES_REASONING_SUMMARY_ITEMS {
        payload
            .summary
            .truncate(MAX_RESPONSES_REASONING_SUMMARY_ITEMS);
    }
    Some(payload)
}
