use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use companion_core::RoutingEffort;
use serde_json::{Map, Value, json};

/// Namespaced prefix wrapping AI Studio `thoughtSignature` bytes inside standard base64 so
/// AI Studio signatures remain isolated from CloudCode, Codex, Anthropic, and OpenRouter turns.
pub const AISTUDIO_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:aistudio:v1:";

/// Google AI Studio sentinel bypassing `thoughtSignature` validation on unsigned `functionCall` parts.
pub const SKIP_THOUGHT_SIGNATURE_VALIDATOR: &str = "skip_thought_signature_validator";

const GENERATION_CONFIG_CAMEL_SNAKE_PAIRS: &[(&str, &str)] = &[
    ("thinkingConfig", "thinking_config"),
    ("maxOutputTokens", "max_output_tokens"),
    ("stopSequences", "stop_sequences"),
    ("topP", "top_p"),
    ("topK", "top_k"),
    ("responseMimeType", "response_mime_type"),
    ("responseSchema", "response_schema"),
    ("responseJsonSchema", "response_json_schema"),
    ("candidateCount", "candidate_count"),
];

/// Returns `true` ONLY for Gemini 4 Helium, Neon, and Hydrogen models (and their versioned/preview
/// variants). `gemini-4-carbon`, `gemini-4-argon`, Gemini 3/3.1/3.8/2.5, and unknown models
/// return `false` and clamp `XHIGH`/`MAX`/`EXTRA_HIGH` -> `"HIGH"`.
pub fn supports_xhigh_thinking(upstream_model: &str) -> bool {
    let lower = upstream_model.trim().to_ascii_lowercase();
    let clean = lower.strip_prefix("models/").unwrap_or(&lower).trim();
    matches_model_family(clean, "gemini-helium")
        || matches_model_family(clean, "gemini-4-helium")
        || matches_model_family(clean, "gemini-4-neon")
        || matches_model_family(clean, "gemini-4-hydrogen")
}

fn matches_model_family(clean: &str, prefix: &str) -> bool {
    clean == prefix
        || clean
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
}

pub(crate) fn decode_base64_tolerant(input: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(input)
        .or_else(|_| STANDARD_NO_PAD.decode(input))
        .or_else(|_| URL_SAFE.decode(input))
        .or_else(|_| URL_SAFE_NO_PAD.decode(input))
        .ok()
}

/// Wraps a base64 AI Studio `thoughtSignature` into `base64(prefix + raw_bytes)` for safe
/// multi-turn circulation through Antigravity's proto3 `bytes` decoder.
pub fn encode_aistudio_thought_signature(prefix: &str, raw_sig: &str) -> Option<String> {
    if prefix.is_empty() || raw_sig.is_empty() || raw_sig == SKIP_THOUGHT_SIGNATURE_VALIDATOR {
        return None;
    }
    let raw_bytes = decode_base64_tolerant(raw_sig)?;
    if raw_bytes.is_empty() {
        return None;
    }
    if raw_bytes.starts_with(prefix.as_bytes()) {
        return Some(STANDARD.encode(&raw_bytes));
    }
    let mut envelope = Vec::with_capacity(prefix.len().saturating_add(raw_bytes.len()));
    envelope.extend_from_slice(prefix.as_bytes());
    envelope.extend_from_slice(&raw_bytes);
    Some(STANDARD.encode(&envelope))
}

/// Unwraps a `base64(prefix + raw_bytes)` AI Studio `thoughtSignature` envelope back into the raw
/// standard-base64 signature expected by `generativelanguage.googleapis.com`.
///
/// Foreign prefixes (`agyc:codex:v1:`, `agyc:chat:v1:`, `agyc:ocgo:v1:`, `agyc:anthropic:v1:`,
/// `agyc:resp:v1:`), raw unprefixed CloudCode/Vertex signatures, and invalid base64 return `None`.
pub fn decode_aistudio_thought_signature(prefix: &str, sig: &str) -> Option<String> {
    if prefix.is_empty() || sig.is_empty() {
        return None;
    }
    let envelope = decode_base64_tolerant(sig)?;
    let raw_bytes = envelope.strip_prefix(prefix.as_bytes())?;
    if raw_bytes.is_empty() {
        return None;
    }
    Some(STANDARD.encode(raw_bytes))
}

pub(crate) fn dedup_camel_snake_key(map: &mut Map<String, Value>, camel: &str, snake: &str) {
    let Some(snake_val) = map.remove(snake) else {
        return;
    };
    let keep_camel = map.get(camel).is_some_and(|v| !v.is_null());
    if !keep_camel && (!map.contains_key(camel) || !snake_val.is_null()) {
        map.insert(camel.to_string(), snake_val);
    }
}

fn ensure_object_mut<'a>(
    parent: &'a mut Map<String, Value>,
    key: &str,
) -> &'a mut Map<String, Value> {
    if !parent.get(key).is_some_and(Value::is_object) {
        parent.insert(key.to_string(), Value::Object(Map::new()));
    }
    parent
        .get_mut(key)
        .and_then(Value::as_object_mut)
        .expect("object inserted above")
}

/// Normalizes `generationConfig` (deduping camel/snake sibling keys) and `thinkingConfig`
/// according to `routed.effort` precedence and per-model `supports_xhigh` clamping.
pub fn normalize_thinking_config(
    root: &mut Map<String, Value>,
    effort_override: Option<RoutingEffort>,
    supports_xhigh: bool,
) {
    dedup_camel_snake_key(root, "generationConfig", "generation_config");

    let explicit_effort = effort_override.filter(|e| *e != RoutingEffort::On);
    if let Some(effort) = explicit_effort {
        let gen_cfg = ensure_object_mut(root, "generationConfig");
        for &(camel, snake) in GENERATION_CONFIG_CAMEL_SNAKE_PAIRS {
            dedup_camel_snake_key(gen_cfg, camel, snake);
        }
        let thinking_cfg = ensure_object_mut(gen_cfg, "thinkingConfig");
        dedup_thinking_config_keys(thinking_cfg);

        match effort {
            RoutingEffort::Off => {
                thinking_cfg.remove("thinkingLevel");
                thinking_cfg.insert("thinkingBudget".to_string(), json!(0));
                thinking_cfg.insert("includeThoughts".to_string(), json!(false));
            }
            RoutingEffort::Minimal => set_thinking_level(thinking_cfg, "MINIMAL"),
            RoutingEffort::Low => set_thinking_level(thinking_cfg, "LOW"),
            RoutingEffort::Medium => set_thinking_level(thinking_cfg, "MEDIUM"),
            RoutingEffort::High => set_thinking_level(thinking_cfg, "HIGH"),
            RoutingEffort::XHigh | RoutingEffort::Max => {
                set_thinking_level(thinking_cfg, if supports_xhigh { "XHIGH" } else { "HIGH" });
            }
            RoutingEffort::On => unreachable!("filtered out above"),
        }
        return;
    }

    let Some(gen_cfg) = root
        .get_mut("generationConfig")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for &(camel, snake) in GENERATION_CONFIG_CAMEL_SNAKE_PAIRS {
        dedup_camel_snake_key(gen_cfg, camel, snake);
    }

    let Some(thinking_cfg) = gen_cfg
        .get_mut("thinkingConfig")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    dedup_thinking_config_keys(thinking_cfg);

    if let Some(level_val) = thinking_cfg.remove("thinkingLevel") {
        enum LevelOutcome {
            Set(&'static str),
            Off,
            Omit,
        }

        let outcome = match level_val {
            Value::Number(n) => match n.as_i64() {
                Some(1) => LevelOutcome::Set("LOW"),
                Some(2) => LevelOutcome::Set("MEDIUM"),
                Some(3) => LevelOutcome::Set("HIGH"),
                Some(4) => LevelOutcome::Set("MEDIUM"),
                Some(5 | 6 | 7 | 100 | 200) => {
                    LevelOutcome::Set(if supports_xhigh { "XHIGH" } else { "HIGH" })
                }
                _ => LevelOutcome::Omit,
            },
            Value::String(s) => {
                let normalized = s.trim().to_ascii_uppercase();
                let bare = normalized
                    .strip_prefix("THINKING_LEVEL_")
                    .unwrap_or(normalized.as_str());
                match bare {
                    "NONE" | "OFF" => LevelOutcome::Off,
                    "MINIMAL" => LevelOutcome::Set("MINIMAL"),
                    "LOW" => LevelOutcome::Set("LOW"),
                    "MEDIUM" => LevelOutcome::Set("MEDIUM"),
                    "HIGH" => LevelOutcome::Set("HIGH"),
                    "XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA" | "MAX" => {
                        LevelOutcome::Set(if supports_xhigh { "XHIGH" } else { "HIGH" })
                    }
                    _ => LevelOutcome::Omit,
                }
            }
            _ => LevelOutcome::Omit,
        };

        match outcome {
            LevelOutcome::Set(level) => set_thinking_level(thinking_cfg, level),
            LevelOutcome::Off => {
                thinking_cfg.remove("thinkingLevel");
                thinking_cfg.insert("thinkingBudget".to_string(), json!(0));
                thinking_cfg.insert("includeThoughts".to_string(), json!(false));
            }
            LevelOutcome::Omit => {}
        }
    }

    // Cleanup invariant: never emit both thinkingLevel and thinkingBudget, nor invalid null budget.
    if thinking_cfg.contains_key("thinkingLevel") {
        thinking_cfg.remove("thinkingBudget");
    } else if let Some(budget) = thinking_cfg.get("thinkingBudget")
        && budget.as_i64().is_none()
        && budget.as_u64().is_none()
    {
        thinking_cfg.remove("thinkingBudget");
    }

    if thinking_cfg.is_empty() {
        gen_cfg.remove("thinkingConfig");
    }
}

fn dedup_thinking_config_keys(thinking_cfg: &mut Map<String, Value>) {
    dedup_camel_snake_key(thinking_cfg, "thinkingLevel", "thinking_level");
    dedup_camel_snake_key(thinking_cfg, "thinkingBudget", "thinking_budget");
    dedup_camel_snake_key(thinking_cfg, "includeThoughts", "include_thoughts");
}

fn set_thinking_level(thinking_cfg: &mut Map<String, Value>, level: &'static str) {
    thinking_cfg.insert(
        "thinkingLevel".to_string(),
        Value::String(level.to_string()),
    );
    thinking_cfg.remove("thinkingBudget");
}
