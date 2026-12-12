use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::dialect::{ChatCompletionDialect, MaxTokensField, ResolvedChatModel};
use super::reasoning::{
    MAX_CHAT_REASONING_SIGNATURE_BYTES, MAX_REASONING_DETAILS_ITEMS, apply_reasoning_config,
    decode_reasoning_details_signature, reasoning_detail_dedup_key,
};
use crate::ProviderError;
use crate::translate_common::{
    CallIdCorrelator, extract_developer_instructions, extract_tool_config, normalize_gemini_schema,
};

const MAX_STOP_SEQUENCES: usize = 16;

/// Translates an inbound Gemini GenerateContent JSON payload into an OpenAI-compatible
/// `/v1/chat/completions` JSON request body parameterized by `dialect`.
pub fn translate_gemini_to_chat_completions_request<D: ChatCompletionDialect>(
    dialect: &D,
    resolved: &ResolvedChatModel,
    gemini_body: &[u8],
    stream: bool,
) -> Result<Value, ProviderError> {
    let parsed: Value = serde_json::from_slice(gemini_body).map_err(|_| {
        ProviderError::InvalidRequest("request body must be valid JSON".to_string())
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("request body must be a JSON object".to_string())
    })?;

    let mut messages = Vec::new();
    if let Some(sys_text) = extract_developer_instructions(root) {
        messages.push(json!({
            "role": "system",
            "content": sys_text,
        }));
    }

    let echo_field = dialect.reasoning_text_echo_field(&resolved.upstream_model);
    let roundtrip_reasoning =
        dialect.supports_reasoning_details_roundtrip(&resolved.upstream_model);
    translate_contents(
        dialect,
        root,
        echo_field,
        roundtrip_reasoning,
        &mut messages,
    )?;

    let mut out = Map::new();
    out.insert(
        "model".to_string(),
        Value::String(resolved.upstream_model.clone()),
    );
    out.insert("messages".to_string(), Value::Array(messages));
    out.insert("stream".to_string(), Value::Bool(stream));

    if stream && dialect.send_stream_options_include_usage() {
        out.insert(
            "stream_options".to_string(),
            json!({ "include_usage": true }),
        );
    }

    let (tool_choice_mode, allowed_function_names) = extract_tool_config(root);
    let tools = translate_tools(root, allowed_function_names.as_ref())?;
    if !tools.is_empty() {
        let emitted_names: Vec<String> = tools
            .iter()
            .filter_map(|t| {
                t.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        out.insert("tools".to_string(), Value::Array(tools));

        if let Some(choice) = resolve_tool_choice(
            tool_choice_mode,
            allowed_function_names.as_ref(),
            &emitted_names,
        ) {
            out.insert("tool_choice".to_string(), choice);
        }
    }

    apply_generation_config(dialect, resolved, root, &mut out);
    dialect.customize_request_body(&mut out, resolved);
    dialect.customize_request_from_gemini(&mut out, resolved, root);

    Ok(Value::Object(out))
}

fn resolve_tool_choice(
    mode: Option<&'static str>,
    allowed_names: Option<&HashSet<String>>,
    emitted_names: &[String],
) -> Option<Value> {
    match mode? {
        "auto" => Some(Value::String("auto".to_string())),
        "none" => Some(Value::String("none".to_string())),
        "required" => {
            if let Some(allowed) = allowed_names
                && allowed.len() == 1
                && let Some(only) = allowed.iter().next()
                && emitted_names.iter().any(|n| n == only)
            {
                return Some(json!({
                    "type": "function",
                    "function": { "name": only }
                }));
            }
            Some(Value::String("required".to_string()))
        }
        _ => None,
    }
}

fn translate_contents<D: ChatCompletionDialect>(
    dialect: &D,
    root: &Map<String, Value>,
    echo_field: Option<&'static str>,
    roundtrip_reasoning: bool,
    messages: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    let Some(contents_val) = root.get("contents") else {
        return Ok(());
    };
    let contents = contents_val.as_array().ok_or_else(|| {
        ProviderError::InvalidRequest("'contents' must be a JSON array".to_string())
    })?;

    let mut correlator = CallIdCorrelator::new();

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
                translate_model_turn(
                    dialect,
                    parts,
                    turn_idx,
                    echo_field,
                    roundtrip_reasoning,
                    &mut correlator,
                    messages,
                )?;
            }
            "system" | "developer" => {
                translate_system_turn(dialect, parts, messages)?;
            }
            _ => {
                translate_user_turn(dialect, parts, turn_idx, &mut correlator, messages)?;
            }
        }
    }

    Ok(())
}

fn translate_system_turn<D: ChatCompletionDialect>(
    dialect: &D,
    parts: &[Value],
    messages: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    let mut texts = Vec::new();
    for part in parts {
        let Some(part_obj) = part.as_object() else {
            return Err(ProviderError::InvalidRequest(
                "each part in 'contents' must be a JSON object".to_string(),
            ));
        };
        if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        reject_file_data(dialect, part_obj)?;
        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            let _ = translate_inline_image(dialect, inline_data)?;
        }
        if let Some(text) = part_obj.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            texts.push(text);
        }
    }
    if !texts.is_empty() {
        messages.push(json!({
            "role": "system",
            "content": texts.join("\n\n"),
        }));
    }
    Ok(())
}

fn translate_user_turn<D: ChatCompletionDialect>(
    dialect: &D,
    parts: &[Value],
    turn_idx: usize,
    correlator: &mut CallIdCorrelator,
    messages: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    let mut tool_messages: Vec<Value> = Vec::new();
    let mut text_segments: Vec<String> = Vec::new();
    let mut multipart: Vec<Value> = Vec::new();
    let mut has_images = false;

    for (part_idx, part) in parts.iter().enumerate() {
        let Some(part_obj) = part.as_object() else {
            return Err(ProviderError::InvalidRequest(
                "each part in 'contents' must be a JSON object".to_string(),
            ));
        };

        if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
            continue;
        }

        reject_file_data(dialect, part_obj)?;

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            let image_part = translate_inline_image(dialect, inline_data)?;
            has_images = true;
            multipart.push(image_part);
        }

        if let Some(text) = part_obj.get("text").and_then(Value::as_str) {
            text_segments.push(text.to_string());
            multipart.push(json!({
                "type": "text",
                "text": text,
            }));
        }

        if let Some(func_resp) = part_obj
            .get("functionResponse")
            .or_else(|| part_obj.get("function_response"))
        {
            let tool_msg =
                translate_function_response_part(func_resp, turn_idx, part_idx, correlator)?;
            tool_messages.push(tool_msg);
        }
    }

    // Ordering invariant: flush ALL `role: "tool"` messages BEFORE any trailing `role: "user"`
    // text/image parts in the same Gemini turn (OpenAI Chat Completions requires `role: "tool"`
    // immediately after the `assistant` `tool_calls` message).
    messages.extend(tool_messages);

    if has_images {
        messages.push(json!({
            "role": "user",
            "content": multipart,
        }));
    } else if !text_segments.is_empty() {
        messages.push(json!({
            "role": "user",
            "content": text_segments.join(""),
        }));
    }

    Ok(())
}

fn translate_model_turn<D: ChatCompletionDialect>(
    dialect: &D,
    parts: &[Value],
    turn_idx: usize,
    echo_field: Option<&'static str>,
    roundtrip_reasoning: bool,
    correlator: &mut CallIdCorrelator,
    messages: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    let mut visible_texts: Vec<String> = Vec::new();
    let mut thought_texts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut reasoning_details: Vec<Value> = Vec::new();
    let mut seen_detail_keys: HashSet<u64> = HashSet::new();
    let mut replayed_detail_bytes: usize = 0;
    let mut replayed_detail_count = 0;

    let sig_prefix = dialect.thought_signature_prefix();

    for (part_idx, part) in parts.iter().enumerate() {
        let Some(part_obj) = part.as_object() else {
            return Err(ProviderError::InvalidRequest(
                "each part in 'contents' must be a JSON object".to_string(),
            ));
        };

        if roundtrip_reasoning
            && let Some(sig) = part_obj
                .get("thoughtSignature")
                .or_else(|| part_obj.get("thought_signature"))
                .and_then(Value::as_str)
            && let Some(decoded_items) = decode_reasoning_details_signature(sig_prefix, sig)
        {
            for item in decoded_items {
                if replayed_detail_count >= MAX_REASONING_DETAILS_ITEMS {
                    break;
                }
                let key = reasoning_detail_dedup_key(&item);
                if !seen_detail_keys.insert(key) {
                    continue;
                }
                let item_bytes = serde_json::to_vec(&item).map(|b| b.len()).unwrap_or(0);
                if replayed_detail_bytes.saturating_add(item_bytes)
                    > MAX_CHAT_REASONING_SIGNATURE_BYTES
                {
                    break;
                }
                replayed_detail_bytes = replayed_detail_bytes.saturating_add(item_bytes);
                replayed_detail_count += 1;
                reasoning_details.push(item);
            }
        }

        // Plain `thought: true` text without a decoded `thoughtSignature` is never echoed as
        // visible assistant text; dialects with an echo field resend it there instead.
        if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
            if echo_field.is_some()
                && let Some(text) = part_obj.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                thought_texts.push(text.to_string());
            }
            continue;
        }

        reject_file_data(dialect, part_obj)?;

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            let _ = translate_inline_image(dialect, inline_data)?;
        }

        if let Some(text) = part_obj.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            visible_texts.push(text.to_string());
        }

        if let Some(func_call) = part_obj
            .get("functionCall")
            .or_else(|| part_obj.get("function_call"))
        {
            let call = translate_function_call_part(func_call, turn_idx, part_idx, correlator)?;
            tool_calls.push(call);
        }

        if let Some(func_resp) = part_obj
            .get("functionResponse")
            .or_else(|| part_obj.get("function_response"))
        {
            flush_assistant_segment(
                &mut visible_texts,
                &mut tool_calls,
                &mut reasoning_details,
                &mut thought_texts,
                echo_field,
                messages,
            );
            messages.push(translate_function_response_part(
                func_resp, turn_idx, part_idx, correlator,
            )?);
        }
    }

    flush_assistant_segment(
        &mut visible_texts,
        &mut tool_calls,
        &mut reasoning_details,
        &mut thought_texts,
        echo_field,
        messages,
    );
    Ok(())
}

fn flush_assistant_segment(
    visible_texts: &mut Vec<String>,
    tool_calls: &mut Vec<Value>,
    reasoning_details: &mut Vec<Value>,
    thought_texts: &mut Vec<String>,
    echo_field: Option<&'static str>,
    messages: &mut Vec<Value>,
) {
    if visible_texts.is_empty() && tool_calls.is_empty() && reasoning_details.is_empty() {
        thought_texts.clear();
        return;
    }
    let echoed_thoughts = thought_texts.join("");
    thought_texts.clear();

    let mut msg = Map::new();
    msg.insert("role".to_string(), Value::String("assistant".to_string()));

    let joined_text = visible_texts.join("");
    visible_texts.clear();
    if !joined_text.is_empty() {
        msg.insert("content".to_string(), Value::String(joined_text));
    } else if !tool_calls.is_empty() {
        msg.insert("content".to_string(), Value::Null);
    } else {
        msg.insert("content".to_string(), Value::String(String::new()));
    }

    if !tool_calls.is_empty() {
        msg.insert(
            "tool_calls".to_string(),
            Value::Array(std::mem::take(tool_calls)),
        );
    }

    if !reasoning_details.is_empty() {
        msg.insert(
            "reasoning_details".to_string(),
            Value::Array(std::mem::take(reasoning_details)),
        );
    }

    if let Some(field) = echo_field
        && !echoed_thoughts.is_empty()
    {
        msg.insert(field.to_string(), Value::String(echoed_thoughts));
    }

    messages.push(Value::Object(msg));
}

fn reject_file_data<D: ChatCompletionDialect>(
    dialect: &D,
    part_obj: &Map<String, Value>,
) -> Result<(), ProviderError> {
    if part_obj.contains_key("fileData") || part_obj.contains_key("file_data") {
        return Err(ProviderError::InvalidRequest(format!(
            "fileData parts are not supported by {}",
            dialect.provider_display_name()
        )));
    }
    Ok(())
}

fn translate_inline_image<D: ChatCompletionDialect>(
    dialect: &D,
    inline_data: &Value,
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
                "unsupported inlineData MIME type for {}: {detail}",
                dialect.provider_display_name()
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
        "type": "image_url",
        "image_url": {
            "url": format!("data:{lower_mime};base64,{data}")
        }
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
        "id": call_id,
        "type": "function",
        "function": {
            "name": name,
            "arguments": arguments,
        }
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

    let content = match obj.get("response") {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(val) => serde_json::to_string(val).map_err(|_| {
            ProviderError::InvalidRequest(
                "functionResponse payload could not be serialized".to_string(),
            )
        })?,
    };

    Ok(json!({
        "role": "tool",
        "tool_call_id": call_id,
        "content": content,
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

            let mut fn_obj = Map::new();
            fn_obj.insert("name".to_string(), Value::String(name.to_string()));
            if let Some(desc) = decl_obj.get("description").and_then(Value::as_str) {
                fn_obj.insert("description".to_string(), Value::String(desc.to_string()));
            }
            fn_obj.insert("parameters".to_string(), params);

            out.push(json!({
                "type": "function",
                "function": Value::Object(fn_obj),
            }));
        }
    }

    Ok(out)
}

fn apply_generation_config<D: ChatCompletionDialect>(
    dialect: &D,
    resolved: &ResolvedChatModel,
    root: &Map<String, Value>,
    out: &mut Map<String, Value>,
) {
    let gen_cfg = root
        .get("generationConfig")
        .or_else(|| root.get("generation_config"))
        .and_then(Value::as_object);

    if let Some(cfg) = gen_cfg {
        if let Some(temp) = cfg.get("temperature").and_then(Value::as_f64)
            && temp.is_finite()
            && let Some(num) = serde_json::Number::from_f64(temp)
        {
            out.insert("temperature".to_string(), Value::Number(num));
        }

        if let Some(top_p) = cfg
            .get("topP")
            .or_else(|| cfg.get("top_p"))
            .and_then(Value::as_f64)
            && top_p.is_finite()
            && let Some(num) = serde_json::Number::from_f64(top_p)
        {
            out.insert("top_p".to_string(), Value::Number(num));
        }

        if let Some(max_tokens) = cfg
            .get("maxOutputTokens")
            .or_else(|| cfg.get("max_output_tokens"))
            .and_then(Value::as_u64)
            && max_tokens > 0
        {
            let key = match dialect.max_tokens_field() {
                MaxTokensField::MaxTokens => "max_tokens",
                MaxTokensField::MaxCompletionTokens => "max_completion_tokens",
            };
            out.insert(key.to_string(), Value::from(max_tokens));
        }

        if let Some(stops) = cfg
            .get("stopSequences")
            .or_else(|| cfg.get("stop_sequences"))
            .and_then(Value::as_array)
        {
            let valid_stops: Vec<Value> = stops
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .take(MAX_STOP_SEQUENCES)
                .map(|s| Value::String(s.to_string()))
                .collect();
            if !valid_stops.is_empty() {
                out.insert("stop".to_string(), Value::Array(valid_stops));
            }
        }

        apply_response_format(cfg, out);
    }

    apply_reasoning_config(dialect, resolved, gen_cfg, out);
}

fn apply_response_format(gen_cfg: &Map<String, Value>, out: &mut Map<String, Value>) {
    let raw_schema = gen_cfg
        .get("responseSchema")
        .or_else(|| gen_cfg.get("response_schema"))
        .or_else(|| gen_cfg.get("responseJsonSchema"))
        .or_else(|| gen_cfg.get("response_json_schema"))
        .filter(|v| v.is_object());

    if let Some(schema_val) = raw_schema {
        let mut schema = schema_val.clone();
        normalize_gemini_schema(&mut schema);
        out.insert(
            "response_format".to_string(),
            json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "response",
                    "strict": false,
                    "schema": schema,
                }
            }),
        );
        return;
    }

    if let Some(mime) = gen_cfg
        .get("responseMimeType")
        .or_else(|| gen_cfg.get("response_mime_type"))
        .and_then(Value::as_str)
    {
        let media_type = mime.split(';').next().unwrap_or("").trim();
        if media_type.eq_ignore_ascii_case("application/json") {
            out.insert(
                "response_format".to_string(),
                json!({ "type": "json_object" }),
            );
        }
    }
}
