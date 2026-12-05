use std::collections::{HashMap, HashSet, VecDeque};

use ring::digest::{Context as DigestContext, SHA256};
use serde_json::{Map, Value, json};

use super::reasoning::{decode_codex_reasoning_signature, extract_reasoning_config};
use crate::ProviderError;

pub const DEFAULT_CODEX_INSTRUCTIONS: &str = "You are a helpful coding assistant.";
pub const MAX_CODEX_CALL_ID_LEN: usize = 64;
pub const MAX_CODEX_CACHE_KEY_LEN: usize = 64;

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

/// Translates an inbound Gemini GenerateContent JSON payload directly into an OpenAI Codex
/// Responses API JSON payload (`store: false`, `stream: true`) with a deterministic fallback
/// `prompt_cache_key`.
pub fn translate_gemini_to_codex_request(
    model: &str,
    gemini_body: &[u8],
) -> Result<Value, ProviderError> {
    translate_gemini_to_codex_request_with_cache_key(model, gemini_body, None)
}

/// Translates an inbound Gemini GenerateContent JSON payload directly into an OpenAI Codex
/// Responses API JSON payload (`store: false`, `stream: true`) with prompt-cache optimization:
/// - Keeps top-level `instructions` as the short constant [`DEFAULT_CODEX_INSTRUCTIONS`] and
///   prepends non-empty Gemini `systemInstruction` as `input[0]` (`role: "developer"`), because
///   `chatgpt.com/backend-api/codex/responses` places implicit prompt-cache breakpoints after
///   initial `developer` messages in `input[]` and does not cache top-level `instructions`.
/// - Sets `prompt_cache_key` from the validated `explicit_cache_key` (Antigravity conversation ID),
///   falling back to a deterministic SHA-256 prefix hash (`agyc-<32 hex>`) over
///   `(model, developer_instructions, first_content_item)` so multi-turn callers without a
///   conversation ID still route to the same KV-cache shard.
pub fn translate_gemini_to_codex_request_with_cache_key(
    model: &str,
    gemini_body: &[u8],
    explicit_cache_key: Option<&str>,
) -> Result<Value, ProviderError> {
    let parsed: Value = serde_json::from_slice(gemini_body).map_err(|_| {
        ProviderError::InvalidRequest("request body must be valid JSON".to_string())
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("request body must be a JSON object".to_string())
    })?;

    let developer_instructions = extract_developer_instructions(root);
    let content_items = translate_contents(root)?;
    let prompt_cache_key = explicit_cache_key
        .and_then(sanitize_codex_cache_key)
        .unwrap_or_else(|| {
            derive_fallback_cache_key(
                model,
                developer_instructions.as_deref(),
                content_items.first(),
            )
        });

    let mut input =
        Vec::with_capacity(content_items.len() + usize::from(developer_instructions.is_some()));
    if let Some(dev_text) = developer_instructions {
        input.push(json!({
            "type": "message",
            "role": "developer",
            "content": [{ "type": "input_text", "text": dev_text }]
        }));
    }
    input.extend(content_items);

    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(model.to_string()));
    out.insert(
        "instructions".to_string(),
        Value::String(DEFAULT_CODEX_INSTRUCTIONS.to_string()),
    );
    out.insert(
        "prompt_cache_key".to_string(),
        Value::String(prompt_cache_key),
    );
    out.insert("input".to_string(), Value::Array(input));
    out.insert("store".to_string(), Value::Bool(false));
    out.insert("stream".to_string(), Value::Bool(true));

    let (tool_choice, allowed_function_names) = extract_tool_config(root);
    let tools = translate_tools(root, allowed_function_names.as_ref())?;
    if !tools.is_empty() {
        out.insert("tools".to_string(), Value::Array(tools));
    }
    if let Some(choice) = tool_choice {
        out.insert("tool_choice".to_string(), Value::String(choice.to_string()));
    }

    if let Some(reasoning_cfg) = extract_reasoning_config(root) {
        let mut reasoning_obj = Map::new();
        if let Some(effort) = reasoning_cfg.effort {
            reasoning_obj.insert("effort".to_string(), Value::String(effort.to_string()));
        }
        if reasoning_cfg.include_summary {
            reasoning_obj.insert("summary".to_string(), Value::String("auto".to_string()));
        }
        if !reasoning_obj.is_empty() {
            out.insert("reasoning".to_string(), Value::Object(reasoning_obj));
        }
        out.insert(
            "include".to_string(),
            json!(["reasoning.encrypted_content"]),
        );
    }

    Ok(Value::Object(out))
}

fn sanitize_codex_cache_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CODEX_CACHE_KEY_LEN {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn derive_fallback_cache_key(
    model: &str,
    developer_instructions: Option<&str>,
    first_content: Option<&Value>,
) -> String {
    let mut ctx = DigestContext::new(&SHA256);
    ctx.update(model.as_bytes());
    ctx.update(&[0]);
    if let Some(dev) = developer_instructions {
        ctx.update(dev.as_bytes());
    }
    ctx.update(&[0]);
    if let Some(first) = first_content
        && let Ok(bytes) = serde_json::to_vec(first)
    {
        ctx.update(&bytes);
    }
    let digest = ctx.finish();
    let mut out = String::with_capacity(5 + 32);
    out.push_str("agyc-");
    for byte in &digest.as_ref()[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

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
            && raw.len() <= MAX_CODEX_CALL_ID_LEN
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
        if base.len() <= MAX_CODEX_CALL_ID_LEN && self.used_ids.insert(base.clone()) {
            return base;
        }
        loop {
            self.fallback_seq = self.fallback_seq.wrapping_add(1);
            let candidate = format!("{prefix}_{}_{}", self.fallback_seq, part_idx);
            let bounded = if candidate.len() <= MAX_CODEX_CALL_ID_LEN {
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

fn translate_contents(root: &Map<String, Value>) -> Result<Vec<Value>, ProviderError> {
    let Some(contents_val) = root.get("contents") else {
        return Ok(Vec::new());
    };
    let contents = contents_val.as_array().ok_or_else(|| {
        ProviderError::InvalidRequest("'contents' must be a JSON array".to_string())
    })?;

    let mut input = Vec::new();
    let mut correlator = CallIdCorrelator::new();
    let mut seen_reasoning_ids = HashSet::new();

    for (turn_idx, content) in contents.iter().enumerate() {
        let Some(content_obj) = content.as_object() else {
            return Err(ProviderError::InvalidRequest(
                "each entry in 'contents' must be a JSON object".to_string(),
            ));
        };

        let role = content_obj
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        let parts = match content_obj.get("parts") {
            Some(Value::Array(arr)) => arr.as_slice(),
            Some(_) => {
                return Err(ProviderError::InvalidRequest(
                    "'parts' in a content turn must be a JSON array".to_string(),
                ));
            }
            None => &[],
        };

        match role {
            "model" | "assistant" => {
                translate_model_parts(
                    parts,
                    turn_idx,
                    &mut correlator,
                    &mut seen_reasoning_ids,
                    &mut input,
                )?;
            }
            "system" | "developer" => {
                translate_user_like_parts(
                    "developer",
                    parts,
                    turn_idx,
                    &mut correlator,
                    &mut input,
                )?;
            }
            _ => {
                // "user", "function", "tool", or omitted role
                translate_user_like_parts("user", parts, turn_idx, &mut correlator, &mut input)?;
            }
        }
    }

    Ok(input)
}

fn translate_user_like_parts(
    out_role: &str,
    parts: &[Value],
    turn_idx: usize,
    correlator: &mut CallIdCorrelator,
    input: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    let mut message_parts: Vec<Value> = Vec::new();

    for (part_idx, part) in parts.iter().enumerate() {
        let Some(part_obj) = part.as_object() else {
            return Err(ProviderError::InvalidRequest(
                "each part in 'contents' must be a JSON object".to_string(),
            ));
        };

        if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }

        if part_obj.contains_key("fileData") || part_obj.contains_key("file_data") {
            return Err(ProviderError::InvalidRequest(
                "fileData parts are not supported by OpenAI Codex".to_string(),
            ));
        }

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            let image_item = translate_inline_data_part(inline_data)?;
            message_parts.push(image_item);
        }

        if let Some(text) = part_obj.get("text").and_then(Value::as_str) {
            message_parts.push(json!({
                "type": "input_text",
                "text": text
            }));
        }

        if let Some(func_resp) = part_obj
            .get("functionResponse")
            .or_else(|| part_obj.get("function_response"))
        {
            flush_message(out_role, &mut message_parts, input);
            let output_item =
                translate_function_response_part(func_resp, turn_idx, part_idx, correlator)?;
            input.push(output_item);
        }
    }

    flush_message(out_role, &mut message_parts, input);
    Ok(())
}

fn translate_model_parts(
    parts: &[Value],
    turn_idx: usize,
    correlator: &mut CallIdCorrelator,
    seen_reasoning_ids: &mut HashSet<String>,
    input: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    let mut assistant_parts: Vec<Value> = Vec::new();

    for (part_idx, part) in parts.iter().enumerate() {
        let Some(part_obj) = part.as_object() else {
            return Err(ProviderError::InvalidRequest(
                "each part in 'contents' must be a JSON object".to_string(),
            ));
        };

        // Replay stateless encrypted Codex reasoning items carried in our namespaced
        // `agyc:codex:v1:` `thoughtSignature` (whether on a `thought: true` part or a sibling
        // part). Foreign Gemini signatures and malformed payloads are safely ignored.
        if let Some(sig) = part_obj
            .get("thoughtSignature")
            .or_else(|| part_obj.get("thought_signature"))
            .and_then(Value::as_str)
            && let Some(payload) = decode_codex_reasoning_signature(sig)
        {
            let dedup_key = payload.id.clone().unwrap_or_else(|| {
                format!("ec:{:016x}", fnv1a_64(payload.encrypted_content.as_bytes()))
            });
            if seen_reasoning_ids.insert(dedup_key) {
                flush_message("assistant", &mut assistant_parts, input);
                let mut item = Map::new();
                item.insert("type".to_string(), Value::String("reasoning".to_string()));
                if let Some(id) = payload.id {
                    item.insert("id".to_string(), Value::String(id));
                }
                item.insert("summary".to_string(), Value::Array(payload.summary));
                item.insert(
                    "encrypted_content".to_string(),
                    Value::String(payload.encrypted_content),
                );
                input.push(Value::Object(item));
            }
        }

        // Skip visible thought text blocks (Codex consumes encrypted reasoning items above,
        // never plain assistant text for chain-of-thought summaries).
        if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }

        if part_obj.contains_key("fileData") || part_obj.contains_key("file_data") {
            return Err(ProviderError::InvalidRequest(
                "fileData parts are not supported by OpenAI Codex".to_string(),
            ));
        }

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            // Validate MIME fail-closed rather than silently dropping unsupported binary payloads.
            let _ = translate_inline_data_part(inline_data)?;
        }

        if let Some(text) = part_obj.get("text").and_then(Value::as_str) {
            assistant_parts.push(json!({
                "type": "output_text",
                "text": text
            }));
        }

        if let Some(func_call) = part_obj
            .get("functionCall")
            .or_else(|| part_obj.get("function_call"))
        {
            flush_message("assistant", &mut assistant_parts, input);
            let call_item =
                translate_function_call_part(func_call, turn_idx, part_idx, correlator)?;
            input.push(call_item);
        }

        if let Some(func_resp) = part_obj
            .get("functionResponse")
            .or_else(|| part_obj.get("function_response"))
        {
            flush_message("assistant", &mut assistant_parts, input);
            let output_item =
                translate_function_response_part(func_resp, turn_idx, part_idx, correlator)?;
            input.push(output_item);
        }
    }

    flush_message("assistant", &mut assistant_parts, input);
    Ok(())
}

fn flush_message(role: &str, parts: &mut Vec<Value>, input: &mut Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    input.push(json!({
        "type": "message",
        "role": role,
        "content": std::mem::take(parts)
    }));
}

fn translate_inline_data_part(inline_data: &Value) -> Result<Value, ProviderError> {
    let obj = inline_data.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("inlineData part must be a JSON object".to_string())
    })?;
    let raw_mime = obj
        .get("mimeType")
        .or_else(|| obj.get("mime_type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let lower_mime = raw_mime.to_ascii_lowercase();

    match lower_mime.as_str() {
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" => {}
        _ => {
            let safe_mime: String = raw_mime
                .chars()
                .filter(|c| c.is_ascii_graphic())
                .take(64)
                .collect();
            let detail = if safe_mime.is_empty() {
                "<missing>".to_string()
            } else {
                safe_mime
            };
            return Err(ProviderError::InvalidRequest(format!(
                "unsupported inlineData MIME type for OpenAI Codex: {detail}"
            )));
        }
    }

    let data = obj
        .get("data")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ProviderError::InvalidRequest("inlineData image is missing base64 data".to_string())
        })?;

    Ok(json!({
        "type": "input_image",
        "image_url": format!("data:{lower_mime};base64,{data}")
    }))
}

fn translate_function_call_part(
    func_call: &Value,
    turn_idx: usize,
    part_idx: usize,
    correlator: &mut CallIdCorrelator,
) -> Result<Value, ProviderError> {
    let obj = func_call.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("functionCall part must be a JSON object".to_string())
    })?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ProviderError::InvalidRequest("functionCall is missing a function name".to_string())
        })?;
    let explicit_id = obj.get("id").and_then(Value::as_str);
    let call_id = correlator.register_call(explicit_id, name, turn_idx, part_idx);

    let arguments = match obj.get("args") {
        None | Some(Value::Null) => "{}".to_string(),
        Some(val) => serde_json::to_string(val).map_err(|_| {
            ProviderError::InvalidRequest("functionCall args could not be serialized".to_string())
        })?,
    };

    Ok(json!({
        "type": "function_call",
        "call_id": call_id,
        "name": name,
        "arguments": arguments
    }))
}

fn translate_function_response_part(
    func_resp: &Value,
    turn_idx: usize,
    part_idx: usize,
    correlator: &mut CallIdCorrelator,
) -> Result<Value, ProviderError> {
    let obj = func_resp.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("functionResponse part must be a JSON object".to_string())
    })?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let explicit_id = obj.get("id").and_then(Value::as_str);
    let call_id = correlator.resolve_response(explicit_id, name, turn_idx, part_idx);

    let output = match obj.get("response") {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(val) => serde_json::to_string(val).map_err(|_| {
            ProviderError::InvalidRequest(
                "functionResponse payload could not be serialized".to_string(),
            )
        })?,
    };

    Ok(json!({
        "type": "function_call_output",
        "call_id": call_id,
        "output": output
    }))
}

fn translate_tools(
    root: &Map<String, Value>,
    allowed_names: Option<&HashSet<String>>,
) -> Result<Vec<Value>, ProviderError> {
    let Some(tools_val) = root.get("tools") else {
        return Ok(Vec::new());
    };
    let tools_arr = tools_val
        .as_array()
        .ok_or_else(|| ProviderError::InvalidRequest("'tools' must be a JSON array".to_string()))?;

    let mut out = Vec::new();
    for tool in tools_arr {
        let Some(tool_obj) = tool.as_object() else {
            continue;
        };
        let Some(decls) = tool_obj
            .get("functionDeclarations")
            .or_else(|| tool_obj.get("function_declarations"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        for decl in decls {
            let Some(decl_obj) = decl.as_object() else {
                continue;
            };
            let Some(name) = decl_obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(ProviderError::InvalidRequest(
                    "functionDeclaration is missing a non-empty name".to_string(),
                ));
            };
            if let Some(allowed) = allowed_names
                && !allowed.contains(name)
            {
                continue;
            }

            let mut params = decl_obj
                .get("parameters")
                .or_else(|| decl_obj.get("parametersJsonSchema"))
                .or_else(|| decl_obj.get("parameters_json_schema"))
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            normalize_gemini_schema(&mut params);

            let mut item = Map::new();
            item.insert("type".to_string(), Value::String("function".to_string()));
            item.insert("name".to_string(), Value::String(name.to_string()));
            if let Some(desc) = decl_obj.get("description").and_then(Value::as_str) {
                item.insert("description".to_string(), Value::String(desc.to_string()));
            }
            item.insert("parameters".to_string(), params);
            out.push(Value::Object(item));
        }
    }

    Ok(out)
}

/// Recursively normalizes a Gemini Schema object into standard JSON Schema accepted by
/// OpenAI Codex Responses API:
/// - Uppercase Gemini types (`OBJECT`, `STRING`, `ARRAY`, `INTEGER`, `NUMBER`, `BOOLEAN`) → lowercase.
/// - `nullable: true` → `type: [<type>, "null"]` (without duplicating `"null"`), removing `nullable`.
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
