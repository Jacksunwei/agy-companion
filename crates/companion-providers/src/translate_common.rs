use std::collections::{HashMap, HashSet, VecDeque};

use bytes::Bytes;
use serde_json::{Map, Value, json};

use crate::ProviderError;

/// Maximum normalized call ID length shared across translated provider requests.
pub const MAX_TRANSLATED_CALL_ID_LEN: usize = 64;
/// Maximum per-line / per-event byte buffer for upstream SSE translators (S4/S7 OOM guard).
pub const DEFAULT_MAX_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum buffered JSON arguments size for a single streamed function/tool call.
pub const DEFAULT_MAX_TOOL_CALL_ARGS_BYTES: usize = 2 * 1024 * 1024;
/// Maximum aggregate buffered JSON arguments across all concurrently open tool calls.
pub const DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES: usize = 4 * 1024 * 1024;
/// Maximum simultaneously open tool calls in a single upstream response stream.
pub const MAX_CONCURRENT_TOOL_CALLS: usize = 128;
/// Maximum aggregated payload budget for unary `:generateContent` translation.
pub const DEFAULT_MAX_UNARY_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

const MAX_SCHEMA_NORMALIZE_DEPTH: usize = 64;

const ALLOWED_STRING_FORMATS: &[&str] = &[
    "date-time",
    "date",
    "time",
    "email",
    "uri",
    "uuid",
    "ipv4",
    "ipv6",
    "hostname",
];

/// Extracts and joins non-thought text parts from Gemini `systemInstruction` / `system_instruction`.
pub(crate) fn extract_developer_instructions(root: &Map<String, Value>) -> Option<String> {
    let sys = root
        .get("systemInstruction")
        .or_else(|| root.get("system_instruction"))?;

    let joined = match sys {
        Value::String(text) => text.clone(),
        Value::Object(obj) => {
            let mut segments = Vec::new();
            if let Some(parts) = obj.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(text) = part.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        segments.push(text);
                    }
                }
            }
            segments.join("\n\n")
        }
        _ => String::new(),
    };

    if joined.trim().is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// Correlates Gemini `functionCall` and `functionResponse` parts into unique, bounded call IDs.
pub(crate) struct CallIdCorrelator {
    pending_by_name: HashMap<String, VecDeque<String>>,
    explicit_id_map: HashMap<String, String>,
    used_ids: HashSet<String>,
    fallback_seq: u64,
}

impl CallIdCorrelator {
    pub(crate) fn new() -> Self {
        Self {
            pending_by_name: HashMap::new(),
            explicit_id_map: HashMap::new(),
            used_ids: HashSet::new(),
            fallback_seq: 0,
        }
    }

    fn normalize_explicit_id(&mut self, raw: &str) -> String {
        if let Some(mapped) = self.explicit_id_map.get(raw) {
            return mapped.clone();
        }
        let candidate = if !raw.is_empty()
            && raw.len() <= MAX_TRANSLATED_CALL_ID_LEN
            && raw.bytes().all(|b| (0x21..=0x7E).contains(&b))
        {
            raw.to_string()
        } else {
            format!("call_h{:016x}", fnv1a_64(raw.as_bytes()))
        };
        self.explicit_id_map
            .insert(raw.to_string(), candidate.clone());
        candidate
    }

    fn allocate_synthetic_id(&mut self, prefix: &str, turn_idx: usize, part_idx: usize) -> String {
        let base = format!("{prefix}_{turn_idx}_{part_idx}");
        if base.len() <= MAX_TRANSLATED_CALL_ID_LEN && self.used_ids.insert(base.clone()) {
            return base;
        }
        loop {
            self.fallback_seq = self.fallback_seq.wrapping_add(1);
            let candidate = format!("{prefix}_{}_{}", self.fallback_seq, part_idx);
            let bounded = if candidate.len() <= MAX_TRANSLATED_CALL_ID_LEN {
                candidate
            } else {
                format!("call_s{:016x}", fnv1a_64(candidate.as_bytes()))
            };
            if self.used_ids.insert(bounded.clone()) {
                return bounded;
            }
        }
    }

    pub(crate) fn register_call(
        &mut self,
        explicit_id: Option<&str>,
        name: &str,
        turn_idx: usize,
        part_idx: usize,
    ) -> String {
        let call_id = match explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let id = self.normalize_explicit_id(raw);
                self.used_ids.insert(id.clone());
                id
            }
            None => self.allocate_synthetic_id("call", turn_idx, part_idx),
        };
        self.pending_by_name
            .entry(name.to_string())
            .or_default()
            .push_back(call_id.clone());
        call_id
    }

    pub(crate) fn resolve_response(
        &mut self,
        explicit_id: Option<&str>,
        name: &str,
        turn_idx: usize,
        part_idx: usize,
    ) -> String {
        if let Some(raw) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
            let id = self.normalize_explicit_id(raw);
            if let Some(queue) = self.pending_by_name.get_mut(name)
                && let Some(pos) = queue.iter().position(|queued| queued == &id)
            {
                queue.remove(pos);
            }
            return id;
        }
        if let Some(queue) = self.pending_by_name.get_mut(name)
            && let Some(call_id) = queue.pop_front()
        {
            return call_id;
        }
        self.allocate_synthetic_id("call_unmatched", turn_idx, part_idx)
    }
}

/// Recursively normalizes a Gemini Schema object into standard JSON Schema:
/// - Uppercase Gemini types (`OBJECT`, `STRING`, `ARRAY`, `INTEGER`, `NUMBER`, `BOOLEAN`) -> lowercase.
/// - `nullable: true` -> `type: [<type>, "null"]` (without duplicating `"null"`), removing `nullable`.
/// - Strips `propertyOrdering` / `property_ordering` and incompatible Gemini `format` values.
pub fn normalize_gemini_schema(schema: &mut Value) {
    normalize_gemini_schema_depth(schema, 0);
}

fn normalize_gemini_type_name(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_uppercase().as_str() {
        "OBJECT" => Some("object"),
        "STRING" => Some("string"),
        "ARRAY" => Some("array"),
        "INTEGER" => Some("integer"),
        "NUMBER" => Some("number"),
        "BOOLEAN" => Some("boolean"),
        "NULL" => Some("null"),
        _ => None,
    }
}

fn schema_type_includes_string(type_val: Option<&Value>) -> bool {
    match type_val {
        Some(Value::String(s)) => s == "string",
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some("string")),
        _ => false,
    }
}

fn normalize_gemini_schema_depth(schema: &mut Value, depth: usize) {
    if depth >= MAX_SCHEMA_NORMALIZE_DEPTH {
        return;
    }

    match schema {
        Value::Object(obj) => {
            obj.remove("propertyOrdering");
            obj.remove("property_ordering");

            if let Some(type_val) = obj.get_mut("type") {
                match type_val {
                    Value::String(s) => {
                        if let Some(lower) = normalize_gemini_type_name(s) {
                            *s = lower.to_string();
                        }
                    }
                    Value::Array(arr) => {
                        for item in arr.iter_mut() {
                            if let Value::String(s) = item
                                && let Some(lower) = normalize_gemini_type_name(s)
                            {
                                *s = lower.to_string();
                            }
                        }
                    }
                    _ => {}
                }
            }

            let is_nullable = obj
                .remove("nullable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_nullable {
                match obj.get_mut("type") {
                    Some(Value::String(t)) if t != "null" => {
                        let existing = t.clone();
                        obj.insert("type".to_string(), json!([existing, "null"]));
                    }
                    Some(Value::Array(arr)) if !arr.iter().any(|v| v.as_str() == Some("null")) => {
                        arr.push(Value::String("null".to_string()));
                    }
                    None => {
                        let variant_key = if obj.contains_key("anyOf") {
                            Some("anyOf")
                        } else if obj.contains_key("oneOf") {
                            Some("oneOf")
                        } else {
                            None
                        };
                        if let Some(key) = variant_key
                            && let Some(Value::Array(variants)) = obj.get_mut(key)
                            && !variants
                                .iter()
                                .any(|v| v.get("type").and_then(Value::as_str) == Some("null"))
                        {
                            variants.push(json!({ "type": "null" }));
                        }
                    }
                    _ => {}
                }
            }

            if let Some(fmt_val) = obj.get("format").and_then(Value::as_str) {
                let keep = schema_type_includes_string(obj.get("type"))
                    && ALLOWED_STRING_FORMATS.contains(&fmt_val);
                if !keep {
                    obj.remove("format");
                }
            }

            for map_key in ["properties", "patternProperties", "$defs", "definitions"] {
                if let Some(Value::Object(map)) = obj.get_mut(map_key) {
                    for val in map.values_mut() {
                        normalize_gemini_schema_depth(val, depth + 1);
                    }
                }
            }

            for sub_key in ["items", "additionalProperties", "not"] {
                if let Some(sub) = obj.get_mut(sub_key)
                    && (sub.is_object() || sub.is_array())
                {
                    normalize_gemini_schema_depth(sub, depth + 1);
                }
            }

            for arr_key in ["anyOf", "oneOf", "allOf", "prefixItems"] {
                if let Some(Value::Array(items)) = obj.get_mut(arr_key) {
                    for item in items.iter_mut() {
                        normalize_gemini_schema_depth(item, depth + 1);
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                normalize_gemini_schema_depth(item, depth + 1);
            }
        }
        _ => {}
    }
}

/// Extracts `(tool_choice, allowed_function_names)` from Gemini `toolConfig.functionCallingConfig`.
pub(crate) fn extract_tool_config(
    root: &Map<String, Value>,
) -> (Option<&'static str>, Option<HashSet<String>>) {
    let Some(tool_cfg) = root
        .get("toolConfig")
        .or_else(|| root.get("tool_config"))
        .and_then(Value::as_object)
    else {
        return (None, None);
    };
    let Some(fn_cfg) = tool_cfg
        .get("functionCallingConfig")
        .or_else(|| tool_cfg.get("function_calling_config"))
        .and_then(Value::as_object)
    else {
        return (None, None);
    };

    let mode = fn_cfg.get("mode").and_then(Value::as_str).and_then(|m| {
        match m.trim().to_ascii_uppercase().as_str() {
            "AUTO" => Some("auto"),
            "NONE" => Some("none"),
            "ANY" => Some("required"),
            _ => None,
        }
    });

    let allowed = fn_cfg
        .get("allowedFunctionNames")
        .or_else(|| fn_cfg.get("allowed_function_names"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<HashSet<_>>()
        })
        .filter(|set| !set.is_empty());

    (mode, allowed)
}

/// Formats a translated Gemini chunk JSON value into a wire SSE frame (`data: <json>\n\n`).
pub(crate) fn format_gemini_sse_frame(chunk: &Value) -> Result<Bytes, ProviderError> {
    let json_str = serde_json::to_string(chunk).map_err(|_| {
        ProviderError::Upstream("failed to serialize translated Gemini SSE chunk".to_string())
    })?;
    let mut frame = String::with_capacity(json_str.len() + 8);
    frame.push_str("data: ");
    frame.push_str(&json_str);
    frame.push_str("\n\n");
    Ok(Bytes::from(frame))
}

/// Deterministic 64-bit FNV-1a hash used for call-ID fallback and deduplication keys.
pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Sanitizes an upstream error slug (`code` / `type`) for safe structured logging (S2):
/// rejects secrets (`AIza`, `sk-`, `eyJ`, `ghp_`), whitespace, non-slug chars, and strings > 64 bytes.
pub(crate) fn sanitize_upstream_error_slug(raw: Option<&str>) -> Option<String> {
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

/// Trims leading and trailing ASCII whitespace from a byte slice.
pub(crate) fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &bytes[start..end]
}
