use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Namespaced prefix identifying encrypted OpenAI Codex reasoning items serialized inside a
/// Gemini `thoughtSignature` for stateless (`store: false`) multi-turn circulation.
pub const CODEX_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:codex:v1:";
/// Maximum encoded byte length of a Codex `thoughtSignature` (OOM guard).
pub const MAX_CODEX_REASONING_SIGNATURE_BYTES: usize = 512 * 1024;
const MAX_CODEX_REASONING_ID_LEN: usize = 256;
const MAX_CODEX_REASONING_SUMMARY_ITEMS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReasoningRequest {
    pub(super) effort: Option<&'static str>,
    pub(super) include_summary: bool,
}

pub(super) fn extract_reasoning_config(root: &Map<String, Value>) -> Option<ReasoningRequest> {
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
        // Default for reasoning-capable Codex models when thinkingConfig is omitted:
        // request model-default effort with auto thought summaries + encrypted reasoning.
        return Some(ReasoningRequest {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CodexReasoningSignaturePayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) summary: Vec<Value>,
    pub(super) encrypted_content: String,
}

pub(super) fn encode_codex_reasoning_signature(
    id: Option<&str>,
    summary: Vec<Value>,
    encrypted_content: &str,
) -> Option<String> {
    if encrypted_content.trim().is_empty() {
        return None;
    }
    let clean_id = id
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= MAX_CODEX_REASONING_ID_LEN)
        .map(str::to_string);
    let clean_summary: Vec<Value> = summary
        .into_iter()
        .filter(Value::is_object)
        .take(MAX_CODEX_REASONING_SUMMARY_ITEMS)
        .collect();

    let payload = CodexReasoningSignaturePayload {
        id: clean_id,
        summary: clean_summary,
        encrypted_content: encrypted_content.to_string(),
    };
    let json_bytes = serde_json::to_vec(&payload).ok()?;
    let raw_len = CODEX_THOUGHT_SIGNATURE_PREFIX
        .len()
        .saturating_add(json_bytes.len());
    let encoded_len = raw_len.div_ceil(3).saturating_mul(4);
    if encoded_len > MAX_CODEX_REASONING_SIGNATURE_BYTES {
        tracing::warn!(
            encoded_len,
            max_bytes = MAX_CODEX_REASONING_SIGNATURE_BYTES,
            "dropping oversized Codex reasoning signature"
        );
        return None;
    }
    // Encode the entire `agyc:codex:v1:<json>` envelope as standard base64 so Gemini proto3
    // `bytes thought_signature` decoders (e.g. Antigravity's Go `protojson`) accept and
    // round-trip it cleanly without rejecting non-base64 separator characters.
    let mut envelope = Vec::with_capacity(raw_len);
    envelope.extend_from_slice(CODEX_THOUGHT_SIGNATURE_PREFIX.as_bytes());
    envelope.extend_from_slice(&json_bytes);
    let out = STANDARD.encode(&envelope);
    if out.len() > MAX_CODEX_REASONING_SIGNATURE_BYTES {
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

pub(super) fn decode_codex_reasoning_signature(
    sig: &str,
) -> Option<CodexReasoningSignaturePayload> {
    if sig.is_empty() || sig.len() > MAX_CODEX_REASONING_SIGNATURE_BYTES {
        return None;
    }

    let json_bytes = if let Some(encoded) = sig.strip_prefix(CODEX_THOUGHT_SIGNATURE_PREFIX) {
        if encoded.is_empty() {
            return None;
        }
        decode_base64_tolerant(encoded)?
    } else {
        let envelope = decode_base64_tolerant(sig)?;
        let rest = envelope.strip_prefix(CODEX_THOUGHT_SIGNATURE_PREFIX.as_bytes())?;
        rest.to_vec()
    };

    let mut payload: CodexReasoningSignaturePayload = serde_json::from_slice(&json_bytes).ok()?;
    if payload.encrypted_content.trim().is_empty() {
        return None;
    }
    if let Some(ref id) = payload.id
        && (id.trim().is_empty() || id.len() > MAX_CODEX_REASONING_ID_LEN)
    {
        return None;
    }
    payload.summary.retain(Value::is_object);
    if payload.summary.len() > MAX_CODEX_REASONING_SUMMARY_ITEMS {
        payload.summary.truncate(MAX_CODEX_REASONING_SUMMARY_ITEMS);
    }
    Some(payload)
}
