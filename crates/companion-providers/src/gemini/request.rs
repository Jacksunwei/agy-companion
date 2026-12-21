use bytes::Bytes;
use serde_json::{Map, Value, json};

use super::dialect::ResolvedGeminiModel;
use super::reasoning::{
    SKIP_THOUGHT_SIGNATURE_VALIDATOR, decode_aistudio_thought_signature, dedup_camel_snake_key,
    normalize_thinking_config,
};
use crate::ProviderError;

/// Maximum inbound Gemini JSON request size (`64 MiB`).
pub const MAX_GEMINI_REQUEST_BYTES: usize = 64 * 1024 * 1024;

const STRIPPED_WRAPPER_FIELDS: &[&str] = &[
    "sessionId",
    "session_id",
    "metadata",
    "requestType",
    "request_type",
    "project",
    "model",
];

const NON_TEXT_PART_KEYS: &[&str] = &[
    "functionCall",
    "function_call",
    "functionResponse",
    "function_response",
    "inlineData",
    "inline_data",
    "fileData",
    "file_data",
    "executableCode",
    "executable_code",
    "codeExecutionResult",
    "code_execution_result",
];

/// Validates, normalizes, and deterministically serializes an inbound Gemini request body for
/// Google AI Studio (`generativelanguage.googleapis.com`).
pub(crate) fn normalize_gemini_request_body(
    body: &[u8],
    resolved: &ResolvedGeminiModel,
    thought_signature_prefix: &str,
    supports_xhigh: bool,
    is_generation_action: bool,
) -> Result<Bytes, ProviderError> {
    if body.len() > MAX_GEMINI_REQUEST_BYTES {
        return Err(ProviderError::InvalidRequest(
            "request body exceeds maximum allowed size".to_string(),
        ));
    }

    let mut value: Value = serde_json::from_slice(body).map_err(|_| {
        ProviderError::InvalidRequest("invalid Gemini JSON request body".to_string())
    })?;
    if !value.is_object() {
        return Err(ProviderError::InvalidRequest(
            "invalid Gemini JSON request body".to_string(),
        ));
    }

    if !is_generation_action {
        let serialized = serde_json::to_vec(&value).map_err(|_| {
            ProviderError::InvalidRequest(
                "failed to serialize Gemini JSON request body".to_string(),
            )
        })?;
        return Ok(Bytes::from(serialized));
    }

    // Step 2: Unwrap CloudCode `"request"` envelope if object and strip non-v1beta fields.
    if let Some(root_obj) = value.as_object_mut()
        && root_obj.get("request").is_some_and(Value::is_object)
        && let Some(inner) = root_obj.remove("request")
    {
        value = inner;
    }

    let root = value
        .as_object_mut()
        .expect("root verified as JSON object above");

    for field in STRIPPED_WRAPPER_FIELDS {
        root.remove(*field);
    }

    // Step 3: Deduplicate top-level keys (preserving tools[].parameters & cachedContent untouched).
    dedup_camel_snake_key(root, "systemInstruction", "system_instruction");
    dedup_camel_snake_key(root, "generationConfig", "generation_config");
    dedup_camel_snake_key(root, "safetySettings", "safety_settings");
    dedup_camel_snake_key(root, "toolConfig", "tool_config");
    dedup_camel_snake_key(root, "cachedContent", "cached_content");

    if let Some(Value::Array(tools)) = root.get_mut("tools") {
        for tool in tools.iter_mut() {
            if let Some(tool_obj) = tool.as_object_mut() {
                dedup_camel_snake_key(tool_obj, "functionDeclarations", "function_declarations");
            }
        }
    }

    if let Some(Value::Object(tool_cfg)) = root.get_mut("toolConfig") {
        dedup_camel_snake_key(tool_cfg, "functionCallingConfig", "function_calling_config");
        if let Some(Value::Object(fn_cfg)) = tool_cfg.get_mut("functionCallingConfig") {
            dedup_camel_snake_key(fn_cfg, "allowedFunctionNames", "allowed_function_names");
        }
    }

    // Step 4: Normalize contents[].role and merge pure-text system/developer turns into systemInstruction.
    let mut extracted_system_texts: Vec<String> = Vec::new();
    if let Some(Value::Array(contents)) = root.get_mut("contents") {
        let mut retained = Vec::with_capacity(contents.len());
        for mut turn in std::mem::take(contents) {
            let mut drop_turn = false;
            if let Some(turn_obj) = turn.as_object_mut() {
                normalize_turn_role_and_extract_system(
                    turn_obj,
                    &mut extracted_system_texts,
                    &mut drop_turn,
                );
            }
            if !drop_turn {
                retained.push(turn);
            }
        }
        *contents = retained;
    }

    if !extracted_system_texts.is_empty() {
        merge_system_texts(root, extracted_system_texts);
    }

    // Step 5: Normalize thinkingConfig and sibling generationConfig keys.
    normalize_thinking_config(root, resolved.effort_override, supports_xhigh);

    // Step 6: Deduplicate part keys, isolate/unwrap thoughtSignature, prune empty carrier parts,
    // and inject skip_thought_signature_validator sentinel on first unsigned model functionCall.
    if let Some(Value::Array(contents)) = root.get_mut("contents") {
        let mut retained_turns = Vec::with_capacity(contents.len());
        for mut turn in std::mem::take(contents) {
            let mut drop_turn = false;
            if let Some(turn_map) = turn.as_object_mut() {
                normalize_turn_parts(turn_map, thought_signature_prefix, &mut drop_turn);
            }
            if !drop_turn {
                retained_turns.push(turn);
            }
        }
        *contents = retained_turns;
    }

    for (key, val) in root.iter_mut() {
        if key != "contents" && key != "tools" && key != "cachedContent" {
            strip_stray_thought_signatures(val);
        }
    }

    // Step 7: Deterministic BTreeMap serialization.
    let serialized = serde_json::to_vec(&value).map_err(|_| {
        ProviderError::InvalidRequest("failed to serialize Gemini JSON request body".to_string())
    })?;
    Ok(Bytes::from(serialized))
}

fn normalize_turn_role_and_extract_system(
    turn_obj: &mut Map<String, Value>,
    extracted_system_texts: &mut Vec<String>,
    drop_turn: &mut bool,
) {
    let Some(raw_role) = turn_obj.get("role").and_then(Value::as_str) else {
        return;
    };

    if raw_role.eq_ignore_ascii_case("assistant") || raw_role.eq_ignore_ascii_case("model") {
        turn_obj.insert("role".to_string(), Value::String("model".to_string()));
    } else if raw_role.eq_ignore_ascii_case("tool")
        || raw_role.eq_ignore_ascii_case("function")
        || raw_role.eq_ignore_ascii_case("user")
    {
        turn_obj.insert("role".to_string(), Value::String("user".to_string()));
    } else if raw_role.eq_ignore_ascii_case("system") || raw_role.eq_ignore_ascii_case("developer")
    {
        let text_only = turn_obj
            .get("parts")
            .and_then(Value::as_array)
            .is_none_or(|parts| {
                parts.iter().all(|part| {
                    part.as_object()
                        .is_none_or(|obj| !NON_TEXT_PART_KEYS.iter().any(|k| obj.contains_key(*k)))
                })
            });

        if text_only {
            if let Some(parts) = turn_obj.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if let Some(obj) = part.as_object()
                        && obj.get("thought").and_then(Value::as_bool) != Some(true)
                        && let Some(text) = obj.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        extracted_system_texts.push(text.to_string());
                    }
                }
            }
            *drop_turn = true;
        } else {
            turn_obj.insert("role".to_string(), Value::String("user".to_string()));
        }
    }
}

fn merge_system_texts(root: &mut Map<String, Value>, texts: Vec<String>) {
    match root.get_mut("systemInstruction") {
        Some(Value::String(existing)) => {
            let mut parts = Vec::new();
            if !existing.is_empty() {
                parts.push(json!({ "text": existing }));
            }
            root.insert(
                "systemInstruction".to_string(),
                Value::Object({
                    let mut map = Map::new();
                    map.insert("parts".to_string(), Value::Array(parts));
                    map
                }),
            );
        }
        Some(Value::Object(obj)) => {
            if !obj.get("parts").is_some_and(Value::is_array) {
                obj.insert("parts".to_string(), Value::Array(Vec::new()));
            }
        }
        _ => {
            let mut map = Map::new();
            map.insert("parts".to_string(), Value::Array(Vec::new()));
            root.insert("systemInstruction".to_string(), Value::Object(map));
        }
    }

    if let Some(Value::Array(parts)) = root
        .get_mut("systemInstruction")
        .and_then(Value::as_object_mut)
        .and_then(|obj| obj.get_mut("parts"))
    {
        for text in texts {
            parts.push(json!({ "text": text }));
        }
    }
}

fn normalize_turn_parts(
    turn_map: &mut Map<String, Value>,
    thought_signature_prefix: &str,
    drop_turn: &mut bool,
) {
    let role = turn_map.get("role").and_then(Value::as_str);
    let is_user_turn = role == Some("user");
    let turn_has_fc_or_sig = turn_map
        .get("parts")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts.iter().any(|part| {
                part.as_object().is_some_and(|obj| {
                    obj.contains_key("functionCall")
                        || obj.contains_key("function_call")
                        || obj.contains_key("thoughtSignature")
                        || obj.contains_key("thought_signature")
                })
            })
        });
    let is_model_turn = role == Some("model") || (role.is_none() && turn_has_fc_or_sig);

    let Some(Value::Array(parts)) = turn_map.get_mut("parts") else {
        return;
    };

    let mut dropped_any_part = false;
    let mut turn_has_valid_aistudio_sig = false;
    let mut retained_parts = Vec::with_capacity(parts.len());

    for mut part in std::mem::take(parts) {
        let mut drop_part = false;
        if let Some(part_map) = part.as_object_mut() {
            dedup_part_keys(part_map);
            dedup_thought_signature_key(part_map, thought_signature_prefix);

            let is_fc = part_map.contains_key("functionCall");
            if is_user_turn {
                let had_sig = part_map.remove("thoughtSignature").is_some();
                if had_sig && is_empty_or_thought_only_part(part_map) {
                    drop_part = true;
                }
            } else {
                if part_map.contains_key("thoughtSignature") {
                    let sig_str = part_map
                        .get("thoughtSignature")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if sig_str.as_deref() == Some(SKIP_THOUGHT_SIGNATURE_VALIDATOR) {
                        if !is_fc {
                            part_map.remove("thoughtSignature");
                            if is_empty_or_thought_only_part(part_map) {
                                drop_part = true;
                            }
                        }
                    } else if let Some(raw_b64) = sig_str.as_deref().and_then(|s| {
                        decode_aistudio_thought_signature(thought_signature_prefix, s)
                    }) {
                        part_map.insert("thoughtSignature".to_string(), Value::String(raw_b64));
                        turn_has_valid_aistudio_sig = true;
                    } else {
                        part_map.remove("thoughtSignature");
                        if part_map.get("thought").and_then(Value::as_bool) == Some(true)
                            || is_empty_or_thought_only_part(part_map)
                        {
                            drop_part = true;
                        }
                    }
                }
                if !drop_part
                    && !part_map.contains_key("thoughtSignature")
                    && part_map.get("thought").and_then(Value::as_bool) == Some(true)
                    && is_empty_or_thought_only_part(part_map)
                {
                    drop_part = true;
                }
            }
        }

        if drop_part {
            dropped_any_part = true;
        } else {
            retained_parts.push(part);
        }
    }

    if dropped_any_part && retained_parts.is_empty() {
        *drop_turn = true;
        return;
    }

    if is_model_turn
        && !turn_has_valid_aistudio_sig
        && let Some(first_fc) = retained_parts
            .iter_mut()
            .filter_map(Value::as_object_mut)
            .find(|part_map| part_map.contains_key("functionCall"))
        && !first_fc.contains_key("thoughtSignature")
    {
        first_fc.insert(
            "thoughtSignature".to_string(),
            Value::String(SKIP_THOUGHT_SIGNATURE_VALIDATOR.to_string()),
        );
    }

    *parts = retained_parts;
}

fn dedup_part_keys(part_map: &mut Map<String, Value>) {
    dedup_camel_snake_key(part_map, "functionCall", "function_call");
    dedup_camel_snake_key(part_map, "functionResponse", "function_response");
    dedup_camel_snake_key(part_map, "inlineData", "inline_data");
    if let Some(Value::Object(inline)) = part_map.get_mut("inlineData") {
        dedup_camel_snake_key(inline, "mimeType", "mime_type");
    }
    dedup_camel_snake_key(part_map, "fileData", "file_data");
    if let Some(Value::Object(file)) = part_map.get_mut("fileData") {
        dedup_camel_snake_key(file, "mimeType", "mime_type");
        dedup_camel_snake_key(file, "fileUri", "file_uri");
    }
    dedup_camel_snake_key(part_map, "executableCode", "executable_code");
    dedup_camel_snake_key(part_map, "codeExecutionResult", "code_execution_result");
}

fn is_recognized_aistudio_sig(prefix: &str, val: Option<&Value>) -> bool {
    val.and_then(Value::as_str).is_some_and(|s| {
        s == SKIP_THOUGHT_SIGNATURE_VALIDATOR
            || decode_aistudio_thought_signature(prefix, s).is_some()
    })
}

fn dedup_thought_signature_key(part_map: &mut Map<String, Value>, prefix: &str) {
    let Some(snake_val) = part_map.remove("thought_signature") else {
        return;
    };
    let camel_valid = is_recognized_aistudio_sig(prefix, part_map.get("thoughtSignature"));
    let snake_valid = is_recognized_aistudio_sig(prefix, Some(&snake_val));

    if !camel_valid && (snake_valid || !part_map.contains_key("thoughtSignature")) {
        part_map.insert("thoughtSignature".to_string(), snake_val);
    }
}

fn is_empty_or_thought_only_part(map: &Map<String, Value>) -> bool {
    map.iter()
        .all(|(k, v)| k == "thought" || (k == "text" && v.as_str().is_some_and(str::is_empty)))
}

fn strip_stray_thought_signatures(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("thoughtSignature");
            map.remove("thought_signature");
            for child in map.values_mut() {
                strip_stray_thought_signatures(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_stray_thought_signatures(item);
            }
        }
        _ => {}
    }
}
