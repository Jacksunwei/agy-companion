use std::collections::HashSet;

use ring::digest::{Context as DigestContext, SHA256};
use serde_json::{Map, Value, json};

use super::dialect::{
    ResolvedResponsesModel, ResponsesDialect, ResponsesTranslatorConfig, SystemPromptMode,
};
use super::reasoning::{decode_responses_reasoning_signature, extract_reasoning_config};
use crate::ProviderError;
use crate::translate_common::{
    CallIdCorrelator, extract_developer_instructions, extract_tool_config, fnv1a_64,
    normalize_gemini_schema,
};

/// Maximum byte length of a validated `prompt_cache_key`.
pub const MAX_RESPONSES_CACHE_KEY_LEN: usize = 64;

/// Translates an inbound Gemini GenerateContent JSON payload into an OpenAI Responses API JSON
/// payload parameterized by `dialect`.
pub fn translate_gemini_to_responses_request<D: ResponsesDialect>(
    dialect: &D,
    resolved: &ResolvedResponsesModel,
    gemini_body: &[u8],
    is_streaming: bool,
    explicit_cache_key: Option<&str>,
) -> Result<Value, ProviderError> {
    let parsed: Value = serde_json::from_slice(gemini_body).map_err(|_| {
        ProviderError::InvalidRequest("request body must be valid JSON".to_string())
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("request body must be a JSON object".to_string())
    })?;
    let config = dialect.translator_config();
    let mut out = translate_gemini_root_to_responses_map(
        &config,
        resolved,
        root,
        is_streaming,
        explicit_cache_key,
    )?;
    dialect.customize_request_body(&mut out, resolved);
    dialect.customize_request_from_gemini(&mut out, resolved, root);
    Ok(Value::Object(out))
}

/// Pure config-driven Gemini -> OpenAI Responses request translator (used by both
/// [`translate_gemini_to_responses_request`] and standalone dialect shims).
pub fn translate_gemini_to_responses_request_with_config(
    config: &ResponsesTranslatorConfig,
    resolved: &ResolvedResponsesModel,
    gemini_body: &[u8],
    is_streaming: bool,
    explicit_cache_key: Option<&str>,
) -> Result<Map<String, Value>, ProviderError> {
    let parsed: Value = serde_json::from_slice(gemini_body).map_err(|_| {
        ProviderError::InvalidRequest("request body must be valid JSON".to_string())
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("request body must be a JSON object".to_string())
    })?;
    translate_gemini_root_to_responses_map(config, resolved, root, is_streaming, explicit_cache_key)
}

fn translate_gemini_root_to_responses_map(
    config: &ResponsesTranslatorConfig,
    resolved: &ResolvedResponsesModel,
    root: &Map<String, Value>,
    is_streaming: bool,
    explicit_cache_key: Option<&str>,
) -> Result<Map<String, Value>, ProviderError> {
    let developer_instructions = extract_developer_instructions(root);
    let content_items = translate_contents(root, config)?;

    let prompt_cache_key = config.send_prompt_cache_key.then(|| {
        explicit_cache_key
            .and_then(sanitize_responses_cache_key)
            .unwrap_or_else(|| {
                derive_fallback_cache_key(
                    &resolved.upstream_model,
                    developer_instructions.as_deref(),
                    content_items.first(),
                )
            })
    });

    let mut out = Map::new();
    out.insert(
        "model".to_string(),
        Value::String(resolved.upstream_model.clone()),
    );

    let input = match config.system_prompt_mode {
        SystemPromptMode::TopLevelInstructions => {
            if let Some(dev_text) = developer_instructions {
                out.insert("instructions".to_string(), Value::String(dev_text));
            }
            content_items
        }
        SystemPromptMode::DeveloperInputWithConstantInstructions(default_instructions) => {
            out.insert(
                "instructions".to_string(),
                Value::String(default_instructions.to_string()),
            );
            let mut combined = Vec::with_capacity(
                content_items.len() + usize::from(developer_instructions.is_some()),
            );
            if let Some(dev_text) = developer_instructions {
                combined.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": [{ "type": "input_text", "text": dev_text }]
                }));
            }
            combined.extend(content_items);
            combined
        }
    };

    if let Some(cache_key) = prompt_cache_key {
        out.insert("prompt_cache_key".to_string(), Value::String(cache_key));
    }

    out.insert("input".to_string(), Value::Array(input));

    if let Some(store) = config.store {
        out.insert("store".to_string(), Value::Bool(store));
    }

    out.insert(
        "stream".to_string(),
        Value::Bool(is_streaming || config.force_stream),
    );

    if config.send_max_output_tokens
        && let Some(max_tokens) = extract_max_output_tokens(root)
    {
        out.insert(
            "max_output_tokens".to_string(),
            Value::Number(max_tokens.into()),
        );
    }

    if config.send_sampling_params
        && let Some(gen_cfg) = root
            .get("generationConfig")
            .or_else(|| root.get("generation_config"))
            .and_then(Value::as_object)
    {
        if let Some(temp) = gen_cfg.get("temperature").filter(|v| v.is_number()) {
            out.insert("temperature".to_string(), temp.clone());
        }
        if let Some(top_p) = gen_cfg
            .get("topP")
            .or_else(|| gen_cfg.get("top_p"))
            .filter(|v| v.is_number())
        {
            out.insert("top_p".to_string(), top_p.clone());
        }
    }

    let (tool_choice, allowed_function_names) = extract_tool_config(root);
    let tools = translate_tools(root, allowed_function_names.as_ref())?;
    if !tools.is_empty() {
        out.insert("tools".to_string(), Value::Array(tools));
        if let Some(choice) = tool_choice {
            out.insert("tool_choice".to_string(), Value::String(choice.to_string()));
        }
    }

    let extracted_reasoning = extract_reasoning_config(root, config.default_reasoning_when_omitted);
    if !resolved.disable_reasoning
        && (resolved.effort_override.is_some() || extracted_reasoning.is_some())
    {
        let effort = resolved
            .effort_override
            .as_deref()
            .or_else(|| extracted_reasoning.and_then(|r| r.effort));
        let include_summary = config.include_reasoning_summary
            && extracted_reasoning.is_none_or(|r| r.include_summary);

        let mut reasoning_obj = Map::new();
        if let Some(effort_str) = effort {
            reasoning_obj.insert("effort".to_string(), Value::String(effort_str.to_string()));
        }
        if include_summary {
            reasoning_obj.insert("summary".to_string(), Value::String("auto".to_string()));
        }
        if !reasoning_obj.is_empty() {
            out.insert("reasoning".to_string(), Value::Object(reasoning_obj));
        }
        if config.include_encrypted_reasoning {
            out.insert(
                "include".to_string(),
                json!(["reasoning.encrypted_content"]),
            );
        }
    }

    Ok(out)
}

fn extract_max_output_tokens(root: &Map<String, Value>) -> Option<u64> {
    root.get("generationConfig")
        .or_else(|| root.get("generation_config"))
        .and_then(Value::as_object)
        .and_then(|gen_cfg| {
            gen_cfg
                .get("maxOutputTokens")
                .or_else(|| gen_cfg.get("max_output_tokens"))
        })
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
}

fn sanitize_responses_cache_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_RESPONSES_CACHE_KEY_LEN {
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

fn translate_contents(
    root: &Map<String, Value>,
    config: &ResponsesTranslatorConfig,
) -> Result<Vec<Value>, ProviderError> {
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
                    config,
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
                    config.provider_display_name,
                    &mut correlator,
                    &mut input,
                )?;
            }
            _ => {
                // "user", "function", "tool", or omitted role
                translate_user_like_parts(
                    "user",
                    parts,
                    turn_idx,
                    config.provider_display_name,
                    &mut correlator,
                    &mut input,
                )?;
            }
        }
    }

    Ok(input)
}

fn translate_user_like_parts(
    out_role: &str,
    parts: &[Value],
    turn_idx: usize,
    provider_display_name: &str,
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
            return Err(ProviderError::InvalidRequest(format!(
                "fileData parts are not supported by {provider_display_name}"
            )));
        }

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            let image_item = translate_inline_data_part(inline_data, provider_display_name)?;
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
    config: &ResponsesTranslatorConfig,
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

        // Replay stateless encrypted reasoning items carried in our namespaced `thoughtSignature`
        // (whether on a `thought: true` part or a sibling part). Foreign signatures and malformed
        // payloads are safely ignored.
        if config.include_encrypted_reasoning
            && let Some(sig) = part_obj
                .get("thoughtSignature")
                .or_else(|| part_obj.get("thought_signature"))
                .and_then(Value::as_str)
            && let Some(payload) =
                decode_responses_reasoning_signature(config.thought_signature_prefix, sig)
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

        // Skip visible thought text blocks (Responses API consumes encrypted reasoning items above,
        // never plain assistant text for chain-of-thought summaries).
        if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }

        if part_obj.contains_key("fileData") || part_obj.contains_key("file_data") {
            return Err(ProviderError::InvalidRequest(format!(
                "fileData parts are not supported by {}",
                config.provider_display_name
            )));
        }

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            // Validate MIME fail-closed rather than silently dropping unsupported binary payloads.
            let _ = translate_inline_data_part(inline_data, config.provider_display_name)?;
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

fn translate_inline_data_part(
    inline_data: &Value,
    provider_display_name: &str,
) -> Result<Value, ProviderError> {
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
                "unsupported inlineData MIME type for {provider_display_name}: {detail}"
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
