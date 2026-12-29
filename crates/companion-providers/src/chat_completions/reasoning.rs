use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use companion_core::RoutingEffort;
use serde_json::{Map, Value};

use super::dialect::{ChatCompletionDialect, ReasoningRequestFormat, ResolvedChatModel};
use crate::translate_common::fnv1a_64;

/// Namespaced prefix inside base64-encoded Gemini `thoughtSignature` payloads for
/// Chat Completions `reasoning_details[]` round-tripping.
pub const CHAT_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:chat:v1:";

fn decode_base64_tolerant(input: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(input)
        .or_else(|_| STANDARD_NO_PAD.decode(input))
        .or_else(|_| URL_SAFE.decode(input))
        .or_else(|_| URL_SAFE_NO_PAD.decode(input))
        .ok()
}

/// Encodes `reasoning_details[]` items as standard base64(`"<prefix><json>"`) so Go `protojson`
/// `bytes thought_signature` decoders accept and round-trip it cleanly.
///
/// Returns `None` if `details` contains no JSON objects.
pub fn encode_reasoning_details_signature(prefix: &str, details: &[Value]) -> Option<String> {
    let clean: Vec<&Value> = details.iter().filter(|v| v.is_object()).collect();
    if clean.is_empty() {
        return None;
    }

    let json_bytes = serde_json::to_vec(&clean).ok()?;
    let mut envelope = Vec::with_capacity(prefix.len().saturating_add(json_bytes.len()));
    envelope.extend_from_slice(prefix.as_bytes());
    envelope.extend_from_slice(&json_bytes);

    Some(STANDARD.encode(&envelope))
}

/// Decodes a base64-encoded `thoughtSignature` starting with `prefix` into validated
/// `reasoning_details[]` JSON objects.
///
/// Foreign signatures (Gemini native signatures, Codex `agyc:codex:v1:`, malformed base64/JSON)
/// return `None`.
pub fn decode_reasoning_details_signature(prefix: &str, sig: &str) -> Option<Vec<Value>> {
    if prefix.is_empty() || sig.is_empty() {
        return None;
    }

    let envelope = decode_base64_tolerant(sig)?;
    let rest = envelope.strip_prefix(prefix.as_bytes())?;
    let parsed: Value = serde_json::from_slice(rest).ok()?;
    let arr = parsed.as_array()?;

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if item.is_object() {
            out.push(item.clone());
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Computes a stable deduplication key for a `reasoning_details[]` item during outbound replay.
pub(crate) fn reasoning_detail_dedup_key(item: &Value) -> u64 {
    serde_json::to_vec(item)
        .map(|bytes| fnv1a_64(&bytes))
        .unwrap_or(0)
}

/// Polymorphic incremental accumulator & merger for OpenRouter / OpenAI-compatible
/// `reasoning_details[]` items across streaming deltas and unary responses.
///
/// Merges items matching `(index, id, type)`:
/// - `reasoning.summary`: concatenates `summary` chunks and emits visible thought text
/// - `reasoning.text`: concatenates `text` chunks, preserving `signature`/`format`/`id`/`index`
///   and unknown provider fields, and emits visible thought text
/// - `reasoning.encrypted`: preserves `data` and all metadata/unknown fields verbatim (never
///   emits visible text)
/// - Any unknown `type`: preserved verbatim in order
#[derive(Debug, Default)]
pub struct ReasoningDetailsAccumulator {
    items: Vec<Map<String, Value>>,
}

impl ReasoningDetailsAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Feeds a `reasoning_details` array from a streaming delta or unary message.
    ///
    /// Returns any newly arrived visible thought text segments (from `reasoning.summary` or
    /// `reasoning.text`) to emit as Gemini `{ "thought": true, "text": "..." }` parts.
    pub fn push_details(&mut self, details: &[Value]) -> Vec<String> {
        let mut visible_chunks = Vec::new();
        for raw in details {
            let Some(obj) = raw.as_object() else {
                continue;
            };
            if let Some(text) = self.push_one(obj)
                && !text.is_empty()
            {
                visible_chunks.push(text);
            }
        }
        visible_chunks
    }

    fn push_one(&mut self, incoming: &Map<String, Value>) -> Option<String> {
        let kind = incoming
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let visible_text = match kind.as_str() {
            "reasoning.summary" => incoming
                .get("summary")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            "reasoning.text" => incoming
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            _ => None,
        };

        let incoming_idx = incoming.get("index").and_then(Value::as_u64);
        let incoming_id = incoming
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        if let Some(pos) = self.find_merge_target(incoming_idx, incoming_id, &kind) {
            merge_reasoning_detail(&mut self.items[pos], incoming, &kind);
        } else {
            self.items.push(incoming.clone());
        }

        visible_text
    }

    fn find_merge_target(
        &self,
        incoming_idx: Option<u64>,
        incoming_id: Option<&str>,
        kind: &str,
    ) -> Option<usize> {
        if kind.is_empty() {
            return None;
        }

        // Only merge incremental blocks when at least one correlation key (`index` or `id`)
        // matches, or when `index` and `id` are both absent and the immediately preceding item
        // has the same mergeable type (`reasoning.summary` / `reasoning.text`) without its own id/index.
        for (pos, item) in self.items.iter().enumerate() {
            let existing_kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            if existing_kind != kind {
                continue;
            }
            let existing_idx = item.get("index").and_then(Value::as_u64);
            let existing_id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            match (incoming_idx, incoming_id) {
                (Some(idx), Some(id)) => {
                    if existing_idx == Some(idx) && existing_id == Some(id) {
                        return Some(pos);
                    }
                    if existing_idx == Some(idx) && existing_id.is_none() {
                        return Some(pos);
                    }
                    if existing_id == Some(id) && existing_idx.is_none() {
                        return Some(pos);
                    }
                }
                (Some(idx), None) => {
                    if existing_idx == Some(idx) {
                        return Some(pos);
                    }
                }
                (None, Some(id)) => {
                    if existing_id == Some(id) {
                        return Some(pos);
                    }
                }
                (None, None) => {}
            }
        }

        if incoming_idx.is_none()
            && incoming_id.is_none()
            && matches!(kind, "reasoning.summary" | "reasoning.text")
            && let Some(last_pos) = self.items.len().checked_sub(1)
        {
            let last = &self.items[last_pos];
            let last_kind = last.get("type").and_then(Value::as_str).unwrap_or("");
            let last_has_key = last.get("index").and_then(Value::as_u64).is_some()
                || last
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
            if last_kind == kind && !last_has_key {
                return Some(last_pos);
            }
        }

        None
    }

    /// Consumes or snapshots the merged `reasoning_details[]` items as `Vec<Value>`.
    pub fn to_values(&self) -> Vec<Value> {
        self.items
            .iter()
            .map(|m| Value::Object(m.clone()))
            .collect()
    }

    /// Encodes accumulated `reasoning_details[]` into a base64 `thoughtSignature` string.
    /// Returns `None` if empty.
    pub fn encode_signature(&self, prefix: &str) -> Option<String> {
        if self.items.is_empty() {
            return None;
        }
        let values = self.to_values();
        encode_reasoning_details_signature(prefix, &values)
    }
}

fn merge_reasoning_detail(
    existing: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
    kind: &str,
) {
    for (k, v) in incoming {
        match (kind, k.as_str()) {
            ("reasoning.summary", "summary")
            | ("reasoning.text", "text")
            | ("reasoning.encrypted", "data") => {
                if let Some(delta) = v.as_str() {
                    if let Some(Value::String(prev)) = existing.get_mut(k) {
                        prev.push_str(delta);
                    } else {
                        existing.insert(k.clone(), Value::String(delta.to_string()));
                    }
                }
            }
            (_, "signature") => {
                if let Some(sig) = v.as_str()
                    && !sig.is_empty()
                {
                    if let Some(Value::String(prev)) = existing.get_mut(k) {
                        if prev.is_empty() {
                            *prev = sig.to_string();
                        } else if prev != sig {
                            prev.push_str(sig);
                        }
                    } else {
                        existing.insert(k.clone(), Value::String(sig.to_string()));
                    }
                }
            }
            _ => {
                if !v.is_null() && existing.get(k).is_none_or(Value::is_null) {
                    existing.insert(k.clone(), v.clone());
                } else if k == "id"
                    && let Some(id) = v.as_str()
                    && !id.is_empty()
                    && existing.get(k).and_then(Value::as_str) != Some(id)
                {
                    existing.insert(k.clone(), Value::String(id.to_string()));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedReasoningIntent {
    Disabled,
    Effort(RoutingEffort),
    MaxTokens(u64),
}

pub(super) fn apply_reasoning_config<D: ChatCompletionDialect>(
    dialect: &D,
    resolved: &ResolvedChatModel,
    gen_cfg: Option<&Map<String, Value>>,
    out: &mut Map<String, Value>,
) {
    let format = dialect.reasoning_request_format(&resolved.upstream_model);
    if format == ReasoningRequestFormat::None {
        return;
    }

    let thinking_cfg = gen_cfg.and_then(|cfg| {
        cfg.get("thinkingConfig")
            .or_else(|| cfg.get("thinking_config"))
            .and_then(Value::as_object)
    });

    let include_thoughts = thinking_cfg
        .and_then(|tc| {
            tc.get("includeThoughts")
                .or_else(|| tc.get("include_thoughts"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(true);

    // Slug effort override (e.g., `~ehigh`, `~eoff`, `~eon`) takes precedence over generic thinkingConfig defaults.
    let intent = match resolved.effort_override {
        Some(RoutingEffort::Off) => Some(ParsedReasoningIntent::Disabled),
        Some(RoutingEffort::On) | None => thinking_cfg.and_then(parse_thinking_config_intent),
        Some(eff) => Some(ParsedReasoningIntent::Effort(eff)),
    };

    let Some(intent) = intent else {
        return;
    };

    match format {
        ReasoningRequestFormat::None => {}
        ReasoningRequestFormat::OpenAiEffort => {
            let effort_str = match intent {
                ParsedReasoningIntent::Disabled
                | ParsedReasoningIntent::Effort(RoutingEffort::Off | RoutingEffort::On) => return,
                ParsedReasoningIntent::Effort(RoutingEffort::Minimal) => "minimal",
                ParsedReasoningIntent::Effort(RoutingEffort::Low) => "low",
                ParsedReasoningIntent::Effort(RoutingEffort::Medium) => "medium",
                ParsedReasoningIntent::Effort(RoutingEffort::High) => "high",
                ParsedReasoningIntent::Effort(RoutingEffort::XHigh) => "xhigh",
                ParsedReasoningIntent::Effort(RoutingEffort::Max) => "max",
                ParsedReasoningIntent::MaxTokens(budget) => {
                    if budget <= 2048 {
                        "low"
                    } else if budget <= 8192 {
                        "medium"
                    } else {
                        "high"
                    }
                }
            };
            out.insert(
                "reasoning_effort".to_string(),
                Value::String(effort_str.to_string()),
            );
        }
        ReasoningRequestFormat::OpenRouterObject => {
            let mut reasoning = Map::new();
            match intent {
                // Omit `reasoning` when disabled: mandatory-reasoning OpenRouter endpoints
                // (e.g. `meta/muse-ember-1.1:free`, o-series) reject `effort: "none"` with 400.
                ParsedReasoningIntent::Disabled => return,
                ParsedReasoningIntent::Effort(eff) => {
                    let wire_effort = match eff {
                        RoutingEffort::Minimal => "minimal",
                        RoutingEffort::Low => "low",
                        RoutingEffort::Medium => "medium",
                        RoutingEffort::High => "high",
                        RoutingEffort::XHigh | RoutingEffort::Max => "xhigh",
                        RoutingEffort::Off | RoutingEffort::On => return,
                    };
                    reasoning.insert("effort".to_string(), Value::String(wire_effort.to_string()));
                    reasoning.insert("exclude".to_string(), Value::Bool(!include_thoughts));
                }
                ParsedReasoningIntent::MaxTokens(budget) => {
                    reasoning.insert("max_tokens".to_string(), Value::from(budget));
                    reasoning.insert("exclude".to_string(), Value::Bool(!include_thoughts));
                }
            }
            out.insert("reasoning".to_string(), Value::Object(reasoning));
        }
    }
}

fn parse_thinking_config_intent(
    thinking_cfg: &Map<String, Value>,
) -> Option<ParsedReasoningIntent> {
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
                    "NONE" | "OFF" => return Some(ParsedReasoningIntent::Disabled),
                    "MINIMAL" => {
                        return Some(ParsedReasoningIntent::Effort(RoutingEffort::Minimal));
                    }
                    "LOW" => return Some(ParsedReasoningIntent::Effort(RoutingEffort::Low)),
                    "MEDIUM" => return Some(ParsedReasoningIntent::Effort(RoutingEffort::Medium)),
                    "HIGH" => return Some(ParsedReasoningIntent::Effort(RoutingEffort::High)),
                    "MAX" => return Some(ParsedReasoningIntent::Effort(RoutingEffort::Max)),
                    "XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA" => {
                        return Some(ParsedReasoningIntent::Effort(RoutingEffort::XHigh));
                    }
                    _ => {}
                }
            }
            Value::Number(n) => match n.as_i64() {
                Some(1) => return Some(ParsedReasoningIntent::Effort(RoutingEffort::Low)),
                Some(2) => return Some(ParsedReasoningIntent::Effort(RoutingEffort::Medium)),
                Some(3) => return Some(ParsedReasoningIntent::Effort(RoutingEffort::High)),
                Some(6) => return Some(ParsedReasoningIntent::Effort(RoutingEffort::Max)),
                Some(7) => return Some(ParsedReasoningIntent::Effort(RoutingEffort::XHigh)),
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
        if budget == 0 {
            return Some(ParsedReasoningIntent::Disabled);
        }
        if budget > 0 {
            return Some(ParsedReasoningIntent::MaxTokens(
                u64::try_from(budget).unwrap_or(0),
            ));
        }
        // Negative values (e.g. Gemini `-1` dynamic thinking) leave reasoning unset rather than disabling it.
        return None;
    }

    None
}
