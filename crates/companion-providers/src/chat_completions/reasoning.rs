use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use companion_core::OpenRouterReasoningEffort;
use serde_json::{Map, Value};

use super::dialect::{ChatCompletionDialect, ReasoningRequestFormat, ResolvedChatModel};
use crate::translate_common::fnv1a_64;

/// Namespaced prefix inside base64-encoded Gemini `thoughtSignature` payloads for
/// Chat Completions `reasoning_details[]` round-tripping.
pub const CHAT_THOUGHT_SIGNATURE_PREFIX: &str = "agyc:chat:v1:";

/// Maximum encoded byte length of a Chat Completions `thoughtSignature` (OOM guard).
pub const MAX_CHAT_REASONING_SIGNATURE_BYTES: usize = 512 * 1024;

/// Maximum number of `reasoning_details[]` items retained in a single signature/turn.
pub const MAX_REASONING_DETAILS_ITEMS: usize = 128;

/// Maximum raw JSON payload size accumulated inside [`ReasoningDetailsAccumulator`] before
/// capping further appends (bounded slightly under `512 KiB` so base64 fits cleanly).
const MAX_ACCUMULATED_REASONING_BYTES: usize = 380 * 1024;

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
/// Returns `None` if `details` is empty or the resulting signature exceeds
/// [`MAX_CHAT_REASONING_SIGNATURE_BYTES`].
pub fn encode_reasoning_details_signature(prefix: &str, details: &[Value]) -> Option<String> {
    let clean: Vec<&Value> = details
        .iter()
        .filter(|v| v.is_object())
        .take(MAX_REASONING_DETAILS_ITEMS)
        .collect();
    if clean.is_empty() {
        return None;
    }

    let json_bytes = serde_json::to_vec(&clean).ok()?;
    let raw_len = prefix.len().saturating_add(json_bytes.len());
    let encoded_len = raw_len.div_ceil(3).saturating_mul(4);
    if encoded_len > MAX_CHAT_REASONING_SIGNATURE_BYTES {
        tracing::warn!(
            encoded_len,
            max_bytes = MAX_CHAT_REASONING_SIGNATURE_BYTES,
            "dropping oversized Chat Completions reasoning_details signature"
        );
        return None;
    }

    let mut envelope = Vec::with_capacity(raw_len);
    envelope.extend_from_slice(prefix.as_bytes());
    envelope.extend_from_slice(&json_bytes);

    let encoded = STANDARD.encode(&envelope);
    if encoded.len() > MAX_CHAT_REASONING_SIGNATURE_BYTES {
        return None;
    }
    Some(encoded)
}

/// Decodes a base64-encoded `thoughtSignature` starting with `prefix` into validated
/// `reasoning_details[]` JSON objects.
///
/// Foreign signatures (Gemini native signatures, Codex `agyc:codex:v1:`, malformed base64/JSON,
/// or oversized payloads `> 512 KiB`) return `None`.
pub fn decode_reasoning_details_signature(prefix: &str, sig: &str) -> Option<Vec<Value>> {
    if prefix.is_empty() || sig.is_empty() || sig.len() > MAX_CHAT_REASONING_SIGNATURE_BYTES {
        return None;
    }

    let envelope = decode_base64_tolerant(sig)?;
    let rest = envelope.strip_prefix(prefix.as_bytes())?;
    let parsed: Value = serde_json::from_slice(rest).ok()?;
    let arr = parsed.as_array()?;

    let mut out = Vec::with_capacity(arr.len().min(MAX_REASONING_DETAILS_ITEMS));
    for item in arr.iter().take(MAX_REASONING_DETAILS_ITEMS) {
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
    accumulated_bytes: usize,
    overflowed: bool,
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

        if self.overflowed {
            return visible_text;
        }

        let incoming_idx = incoming.get("index").and_then(Value::as_u64);
        let incoming_id = incoming
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        if let Some(pos) = self.find_merge_target(incoming_idx, incoming_id, &kind) {
            let added = merge_reasoning_detail(&mut self.items[pos], incoming, &kind);
            if self.accumulated_bytes.saturating_add(added) > MAX_ACCUMULATED_REASONING_BYTES {
                self.overflowed = true;
                self.items.clear();
                self.accumulated_bytes = 0;
            } else {
                self.accumulated_bytes = self.accumulated_bytes.saturating_add(added);
            }
        } else if self.items.len() < MAX_REASONING_DETAILS_ITEMS {
            let estimated = serde_json::to_vec(incoming).map(|b| b.len()).unwrap_or(0);
            if self.accumulated_bytes.saturating_add(estimated) > MAX_ACCUMULATED_REASONING_BYTES {
                self.overflowed = true;
                self.items.clear();
                self.accumulated_bytes = 0;
            } else {
                self.items.push(incoming.clone());
                self.accumulated_bytes = self.accumulated_bytes.saturating_add(estimated);
            }
        } else {
            self.overflowed = true;
            self.items.clear();
            self.accumulated_bytes = 0;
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
    /// Returns `None` if empty or if accumulation overflowed (never replay truncated signatures).
    pub fn encode_signature(&self, prefix: &str) -> Option<String> {
        if self.overflowed || self.items.is_empty() {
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
) -> usize {
    let mut added_bytes: usize = 0;
    for (k, v) in incoming {
        match (kind, k.as_str()) {
            ("reasoning.summary", "summary")
            | ("reasoning.text", "text")
            | ("reasoning.encrypted", "data") => {
                if let Some(delta) = v.as_str() {
                    if let Some(Value::String(prev)) = existing.get_mut(k) {
                        prev.push_str(delta);
                        added_bytes = added_bytes.saturating_add(delta.len());
                    } else {
                        let is_new_key = !existing.contains_key(k);
                        existing.insert(k.clone(), Value::String(delta.to_string()));
                        let framing = if is_new_key { k.len() + 6 } else { 0 };
                        added_bytes = added_bytes.saturating_add(delta.len() + framing);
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
                            added_bytes = added_bytes.saturating_add(sig.len());
                        } else if prev != sig {
                            prev.push_str(sig);
                            added_bytes = added_bytes.saturating_add(sig.len());
                        }
                    } else {
                        let is_new_key = !existing.contains_key(k);
                        existing.insert(k.clone(), Value::String(sig.to_string()));
                        let framing = if is_new_key { k.len() + 6 } else { 0 };
                        added_bytes = added_bytes.saturating_add(sig.len() + framing);
                    }
                }
            }
            _ => {
                if !v.is_null() && existing.get(k).is_none_or(Value::is_null) {
                    let is_new_key = !existing.contains_key(k);
                    let val_len = serde_json::to_vec(v).map(|b| b.len()).unwrap_or(0);
                    let framing = if is_new_key { k.len() + 4 } else { 0 };
                    existing.insert(k.clone(), v.clone());
                    added_bytes = added_bytes.saturating_add(val_len + framing);
                } else if k == "id"
                    && let Some(id) = v.as_str()
                    && !id.is_empty()
                {
                    let prev_len = existing.get(k).and_then(Value::as_str).map_or(0, str::len);
                    if existing.get(k).and_then(Value::as_str) != Some(id) {
                        existing.insert(k.clone(), Value::String(id.to_string()));
                        added_bytes = added_bytes.saturating_add(id.len().saturating_sub(prev_len));
                    }
                }
            }
        }
    }
    added_bytes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedReasoningIntent {
    Disabled,
    Effort(OpenRouterReasoningEffort),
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

    // Slug effort override (e.g., `~ehigh`) takes precedence over generic thinkingConfig defaults.
    let intent = if let Some(effort) = resolved.effort_override {
        Some(ParsedReasoningIntent::Effort(effort))
    } else {
        thinking_cfg.and_then(parse_thinking_config_intent)
    };

    let Some(intent) = intent else {
        return;
    };

    match format {
        ReasoningRequestFormat::None => {}
        ReasoningRequestFormat::OpenAiEffort => {
            let effort_str = match intent {
                ParsedReasoningIntent::Disabled => return,
                ParsedReasoningIntent::Effort(OpenRouterReasoningEffort::Minimal)
                | ParsedReasoningIntent::Effort(OpenRouterReasoningEffort::Low) => "low",
                ParsedReasoningIntent::Effort(OpenRouterReasoningEffort::Medium) => "medium",
                ParsedReasoningIntent::Effort(OpenRouterReasoningEffort::High)
                | ParsedReasoningIntent::Effort(OpenRouterReasoningEffort::XHigh) => "high",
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
                    reasoning.insert(
                        "effort".to_string(),
                        Value::String(eff.as_str().to_string()),
                    );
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
                        return Some(ParsedReasoningIntent::Effort(
                            OpenRouterReasoningEffort::Minimal,
                        ));
                    }
                    "LOW" => {
                        return Some(ParsedReasoningIntent::Effort(
                            OpenRouterReasoningEffort::Low,
                        ));
                    }
                    "MEDIUM" => {
                        return Some(ParsedReasoningIntent::Effort(
                            OpenRouterReasoningEffort::Medium,
                        ));
                    }
                    "HIGH" => {
                        return Some(ParsedReasoningIntent::Effort(
                            OpenRouterReasoningEffort::High,
                        ));
                    }
                    "XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA" | "MAX" => {
                        return Some(ParsedReasoningIntent::Effort(
                            OpenRouterReasoningEffort::XHigh,
                        ));
                    }
                    _ => {}
                }
            }
            Value::Number(n) => match n.as_i64() {
                Some(1) => {
                    return Some(ParsedReasoningIntent::Effort(
                        OpenRouterReasoningEffort::Low,
                    ));
                }
                Some(2) => {
                    return Some(ParsedReasoningIntent::Effort(
                        OpenRouterReasoningEffort::Medium,
                    ));
                }
                Some(3) => {
                    return Some(ParsedReasoningIntent::Effort(
                        OpenRouterReasoningEffort::High,
                    ));
                }
                Some(7) => {
                    return Some(ParsedReasoningIntent::Effort(
                        OpenRouterReasoningEffort::XHigh,
                    ));
                }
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
