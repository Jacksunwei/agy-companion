use std::collections::{HashMap, HashSet};

use bytes::Bytes;
use companion_core::{OllamaThinkingSupport, RoutingEffort, find_curated_ollama_model};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::ProviderError;
use crate::translate_common::{
    CallIdCorrelator, extract_developer_instructions, extract_tool_config, fnv1a_64,
    format_gemini_sse_frame, normalize_gemini_schema,
};

pub const MAX_OLLAMA_CALL_ID_LEN: usize = 64;
const OLLAMA_RESPONSE_ID_PREFIX: &str = "agyc-ollama-";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OllamaThinkValue {
    Bool(bool),
    Level(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OllamaOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_predict: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
}

impl OllamaOptions {
    pub fn is_empty(&self) -> bool {
        self.temperature.is_none()
            && self.top_p.is_none()
            && self.top_k.is_none()
            && self.num_predict.is_none()
            && self.num_ctx.is_none()
            && self.stop.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaToolCallFunction {
    pub name: String,
    pub arguments: Value,
}

fn default_function_type() -> String {
    "function".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaToolCall {
    #[serde(rename = "type", default = "default_function_type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub function: OllamaToolCallFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<OllamaToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl OllamaChatMessage {
    fn simple(role: &str, content: String) -> Self {
        Self {
            role: role.to_string(),
            content,
            thinking: None,
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_name: None,
            tool_call_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaToolFunction {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaTool {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: OllamaToolFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaChatRequest {
    pub model: String,
    pub messages: Vec<OllamaChatMessage>,
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think: Option<OllamaThinkValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<OllamaOptions>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<OllamaTool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OllamaResponseToolFunction {
    #[serde(default)]
    pub index: Option<u64>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub arguments: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OllamaResponseToolCall {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub function: OllamaResponseToolFunction,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OllamaResponseMessage {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub thinking: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<OllamaResponseToolCall>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OllamaChatResponse {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub message: Option<OllamaResponseMessage>,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub done_reason: Option<String>,
    #[serde(default)]
    pub prompt_eval_count: Option<u64>,
    #[serde(default)]
    pub prompt_eval_cached_count: Option<u64>,
    #[serde(default)]
    pub eval_count: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn synthesize_ollama_response_id() -> String {
    format!("{OLLAMA_RESPONSE_ID_PREFIX}{}", uuid::Uuid::new_v4())
}

pub(crate) fn sanitized_502_sse_error_frame() -> Result<Bytes, ProviderError> {
    let (_, err_json) = sanitize_ollama_error_json(502, b"");
    format_gemini_sse_frame(&err_json)
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct OllamaRequestTranslateOptions {
    pub(crate) effort: Option<RoutingEffort>,
    pub(crate) thinking_override: Option<OllamaThinkingSupport>,
    pub(crate) num_ctx: Option<u64>,
    pub(crate) allow_structured_outputs: bool,
}

pub fn translate_gemini_to_ollama_request(
    model: &str,
    gemini_body: &[u8],
    stream: bool,
) -> Result<Value, ProviderError> {
    translate_gemini_to_ollama_request_with_effort(model, gemini_body, stream, None)
}

pub(crate) fn translate_gemini_to_ollama_request_with_effort(
    model: &str,
    gemini_body: &[u8],
    stream: bool,
    effort: Option<RoutingEffort>,
) -> Result<Value, ProviderError> {
    translate_gemini_to_ollama_request_with_options(
        model,
        gemini_body,
        stream,
        OllamaRequestTranslateOptions {
            effort,
            ..Default::default()
        },
    )
}

pub(crate) fn translate_gemini_to_ollama_request_with_options(
    model: &str,
    gemini_body: &[u8],
    stream: bool,
    translate_opts: OllamaRequestTranslateOptions,
) -> Result<Value, ProviderError> {
    let parsed: Value = serde_json::from_slice(gemini_body).map_err(|_| {
        ProviderError::InvalidRequest("request body must be valid JSON".to_string())
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("request body must be a JSON object".to_string())
    })?;

    let format = if translate_opts.allow_structured_outputs {
        extract_local_structured_format(root)?
    } else {
        reject_cloud_structured_outputs(root)?;
        None
    };

    let mut messages = Vec::new();
    if let Some(sys_text) = extract_developer_instructions(root) {
        messages.push(OllamaChatMessage::simple("system", sys_text));
    }

    translate_contents(root, &mut messages)?;

    let (tool_choice, allowed_names) = extract_tool_config(root);
    let tools = if tool_choice == Some("none") {
        Vec::new()
    } else {
        translate_tools(root, allowed_names.as_ref())?
    };

    let think = extract_ollama_think_value(
        model,
        root,
        translate_opts.effort,
        translate_opts.thinking_override,
    );
    let mut options = extract_ollama_options(root);
    if let Some(num_ctx) = translate_opts.num_ctx {
        let opts = options.get_or_insert_with(OllamaOptions::default);
        opts.num_ctx = Some(num_ctx);
    }

    let req = OllamaChatRequest {
        model: model.to_string(),
        messages,
        stream,
        think,
        format,
        options,
        tools,
    };

    serde_json::to_value(req).map_err(|_| {
        ProviderError::InvalidRequest("failed to serialize translated Ollama request".to_string())
    })
}

fn extract_local_structured_format(
    root: &Map<String, Value>,
) -> Result<Option<Value>, ProviderError> {
    let Some(gen_cfg) = root
        .get("generationConfig")
        .or_else(|| root.get("generation_config"))
        .and_then(Value::as_object)
    else {
        return Ok(None);
    };

    for key in [
        "responseSchema",
        "response_schema",
        "responseJsonSchema",
        "response_json_schema",
    ] {
        if let Some(val) = gen_cfg.get(key)
            && !val.is_null()
        {
            if !val.is_object() {
                return Err(ProviderError::InvalidRequest(
                    "structured output schema (responseSchema) must be a JSON object".to_string(),
                ));
            }
            let mut normalized = val.clone();
            normalize_gemini_schema(&mut normalized);
            return Ok(Some(normalized));
        }
    }

    if let Some(mime_raw) = gen_cfg
        .get("responseMimeType")
        .or_else(|| gen_cfg.get("response_mime_type"))
        .and_then(Value::as_str)
    {
        let media_type = mime_raw.split(';').next().unwrap_or("").trim();
        if media_type.eq_ignore_ascii_case("application/json") {
            return Ok(Some(Value::String("json".to_string())));
        }
        if media_type.eq_ignore_ascii_case("text/x.enum") {
            return Err(ProviderError::InvalidRequest(
                "Ollama Local does not support text/x.enum responseMimeType".to_string(),
            ));
        }
    }

    Ok(None)
}

fn reject_cloud_structured_outputs(root: &Map<String, Value>) -> Result<(), ProviderError> {
    let Some(gen_cfg) = root
        .get("generationConfig")
        .or_else(|| root.get("generation_config"))
        .and_then(Value::as_object)
    else {
        return Ok(());
    };

    for key in [
        "responseSchema",
        "response_schema",
        "responseJsonSchema",
        "response_json_schema",
    ] {
        if let Some(val) = gen_cfg.get(key)
            && !val.is_null()
        {
            return Err(ProviderError::InvalidRequest(
                "Ollama Cloud does not support structured output schemas (responseSchema)"
                    .to_string(),
            ));
        }
    }

    if let Some(mime_raw) = gen_cfg
        .get("responseMimeType")
        .or_else(|| gen_cfg.get("response_mime_type"))
        .and_then(Value::as_str)
    {
        let media_type = mime_raw.split(';').next().unwrap_or("").trim();
        if media_type.eq_ignore_ascii_case("application/json")
            || media_type.eq_ignore_ascii_case("text/x.enum")
        {
            return Err(ProviderError::InvalidRequest(
                "Ollama Cloud does not support structured output responseMimeType".to_string(),
            ));
        }
    }

    Ok(())
}

fn translate_contents(
    root: &Map<String, Value>,
    messages: &mut Vec<OllamaChatMessage>,
) -> Result<(), ProviderError> {
    let Some(contents_val) = root.get("contents") else {
        return Ok(());
    };
    let contents = contents_val.as_array().ok_or_else(|| {
        ProviderError::InvalidRequest("'contents' must be a JSON array".to_string())
    })?;

    let mut correlator = CallIdCorrelator::new();
    let mut call_id_to_name: HashMap<String, String> = HashMap::new();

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
                    parts,
                    turn_idx,
                    &mut correlator,
                    &mut call_id_to_name,
                    messages,
                )?;
            }
            "system" | "developer" => {
                translate_system_turn(parts, messages)?;
            }
            _ => {
                translate_user_turn(parts, turn_idx, &mut correlator, &call_id_to_name, messages)?;
            }
        }
    }

    Ok(())
}

fn validate_inline_image_base64(inline_data: &Value) -> Result<String, ProviderError> {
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
                "unsupported inlineData MIME type for Ollama: {detail}"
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

    Ok(data.to_string())
}

fn normalize_lookup_call_id(raw: &str) -> String {
    if !raw.is_empty()
        && raw.len() <= MAX_OLLAMA_CALL_ID_LEN
        && raw.bytes().all(|b| (0x21..=0x7E).contains(&b))
    {
        raw.to_string()
    } else {
        format!("call_h{:016x}", fnv1a_64(raw.as_bytes()))
    }
}

fn build_tool_response_message(
    func_resp: &Value,
    turn_idx: usize,
    part_idx: usize,
    correlator: &mut CallIdCorrelator,
    call_id_to_name: &HashMap<String, String>,
) -> Result<OllamaChatMessage, ProviderError> {
    let obj = func_resp.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("functionResponse part must be a JSON object".to_string())
    })?;
    let raw_name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let explicit_id = obj.get("id").and_then(Value::as_str);

    let effective_name = if !raw_name.is_empty() {
        raw_name.to_string()
    } else if let Some(raw_id) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
        let lookup_id = normalize_lookup_call_id(raw_id);
        call_id_to_name.get(&lookup_id).cloned().unwrap_or_default()
    } else {
        String::new()
    };

    if effective_name.is_empty() {
        return Err(ProviderError::InvalidRequest(
            "functionResponse is missing a function name".to_string(),
        ));
    }

    let call_id = correlator.resolve_response(explicit_id, &effective_name, turn_idx, part_idx);

    let content = match obj.get("response") {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(val) => serde_json::to_string(val).map_err(|_| {
            ProviderError::InvalidRequest(
                "functionResponse payload could not be serialized".to_string(),
            )
        })?,
    };

    Ok(OllamaChatMessage {
        role: "tool".to_string(),
        content,
        thinking: None,
        images: Vec::new(),
        tool_calls: Vec::new(),
        tool_name: Some(effective_name),
        tool_call_id: Some(call_id),
    })
}

fn translate_system_turn(
    parts: &[Value],
    messages: &mut Vec<OllamaChatMessage>,
) -> Result<(), ProviderError> {
    let mut segments = Vec::new();
    for part in parts {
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
                "fileData parts are not supported by Ollama".to_string(),
            ));
        }
        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            let _ = validate_inline_image_base64(inline_data)?;
        }
        if let Some(text) = part_obj.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            segments.push(text);
        }
    }

    let joined = segments.join("\n\n");
    if !joined.trim().is_empty() {
        messages.push(OllamaChatMessage::simple("system", joined));
    }
    Ok(())
}

fn translate_model_turn(
    parts: &[Value],
    turn_idx: usize,
    correlator: &mut CallIdCorrelator,
    call_id_to_name: &mut HashMap<String, String>,
    messages: &mut Vec<OllamaChatMessage>,
) -> Result<(), ProviderError> {
    let mut assistant_thinking = String::new();
    let mut assistant_content = String::new();
    let mut assistant_tool_calls: Vec<OllamaToolCall> = Vec::new();
    let mut pending_tool_msgs: Vec<OllamaChatMessage> = Vec::new();

    let flush_assistant = |thinking: &mut String,
                           content: &mut String,
                           tool_calls: &mut Vec<OllamaToolCall>,
                           out: &mut Vec<OllamaChatMessage>| {
        if thinking.is_empty() && content.is_empty() && tool_calls.is_empty() {
            return;
        }
        let thinking_opt = if thinking.is_empty() {
            None
        } else {
            Some(std::mem::take(thinking))
        };
        out.push(OllamaChatMessage {
            role: "assistant".to_string(),
            content: std::mem::take(content),
            thinking: thinking_opt,
            images: Vec::new(),
            tool_calls: std::mem::take(tool_calls),
            tool_name: None,
            tool_call_id: None,
        });
    };

    let flush_tools = |tool_msgs: &mut Vec<OllamaChatMessage>, out: &mut Vec<OllamaChatMessage>| {
        if !tool_msgs.is_empty() {
            out.append(tool_msgs);
        }
    };

    for (part_idx, part) in parts.iter().enumerate() {
        let Some(part_obj) = part.as_object() else {
            return Err(ProviderError::InvalidRequest(
                "each part in 'contents' must be a JSON object".to_string(),
            ));
        };

        if part_obj.contains_key("fileData") || part_obj.contains_key("file_data") {
            return Err(ProviderError::InvalidRequest(
                "fileData parts are not supported by Ollama".to_string(),
            ));
        }

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            let _ = validate_inline_image_base64(inline_data)?;
        }

        if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
            if let Some(text) = part_obj.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                flush_tools(&mut pending_tool_msgs, messages);
                assistant_thinking.push_str(text);
            }
            continue;
        }

        if let Some(text) = part_obj.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            flush_tools(&mut pending_tool_msgs, messages);
            if !assistant_tool_calls.is_empty() {
                flush_assistant(
                    &mut assistant_thinking,
                    &mut assistant_content,
                    &mut assistant_tool_calls,
                    messages,
                );
            }
            assistant_content.push_str(text);
        }

        if let Some(func_call) = part_obj
            .get("functionCall")
            .or_else(|| part_obj.get("function_call"))
        {
            flush_tools(&mut pending_tool_msgs, messages);
            let obj = func_call.as_object().ok_or_else(|| {
                ProviderError::InvalidRequest("functionCall part must be a JSON object".to_string())
            })?;
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ProviderError::InvalidRequest(
                        "functionCall is missing a function name".to_string(),
                    )
                })?;
            let explicit_id = obj.get("id").and_then(Value::as_str);
            let call_id = correlator.register_call(explicit_id, name, turn_idx, part_idx);
            call_id_to_name.insert(call_id.clone(), name.to_string());

            let arguments = match obj.get("args") {
                None | Some(Value::Null) => json!({}),
                Some(val @ Value::Object(_)) => val.clone(),
                Some(_) => {
                    return Err(ProviderError::InvalidRequest(
                        "functionCall args must be a JSON object".to_string(),
                    ));
                }
            };

            assistant_tool_calls.push(OllamaToolCall {
                kind: "function".to_string(),
                id: Some(call_id),
                function: OllamaToolCallFunction {
                    name: name.to_string(),
                    arguments,
                },
            });
        }

        if let Some(func_resp) = part_obj
            .get("functionResponse")
            .or_else(|| part_obj.get("function_response"))
        {
            flush_assistant(
                &mut assistant_thinking,
                &mut assistant_content,
                &mut assistant_tool_calls,
                messages,
            );
            let tool_msg = build_tool_response_message(
                func_resp,
                turn_idx,
                part_idx,
                correlator,
                call_id_to_name,
            )?;
            pending_tool_msgs.push(tool_msg);
        }
    }

    flush_assistant(
        &mut assistant_thinking,
        &mut assistant_content,
        &mut assistant_tool_calls,
        messages,
    );
    flush_tools(&mut pending_tool_msgs, messages);
    Ok(())
}

fn translate_user_turn(
    parts: &[Value],
    turn_idx: usize,
    correlator: &mut CallIdCorrelator,
    call_id_to_name: &HashMap<String, String>,
    messages: &mut Vec<OllamaChatMessage>,
) -> Result<(), ProviderError> {
    let mut tool_msgs: Vec<OllamaChatMessage> = Vec::new();
    let mut user_text = String::new();
    let mut user_images: Vec<String> = Vec::new();
    let mut saw_text_part = false;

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
                "fileData parts are not supported by Ollama".to_string(),
            ));
        }

        if let Some(inline_data) = part_obj
            .get("inlineData")
            .or_else(|| part_obj.get("inline_data"))
        {
            user_images.push(validate_inline_image_base64(inline_data)?);
        }

        if let Some(text) = part_obj.get("text").and_then(Value::as_str) {
            saw_text_part = true;
            user_text.push_str(text);
        }

        if let Some(func_resp) = part_obj
            .get("functionResponse")
            .or_else(|| part_obj.get("function_response"))
        {
            tool_msgs.push(build_tool_response_message(
                func_resp,
                turn_idx,
                part_idx,
                correlator,
                call_id_to_name,
            )?);
        }
    }

    let had_tools = !tool_msgs.is_empty();
    messages.extend(tool_msgs);

    if !user_images.is_empty() || !user_text.is_empty() || (!had_tools && saw_text_part) {
        messages.push(OllamaChatMessage {
            role: "user".to_string(),
            content: user_text,
            thinking: None,
            images: user_images,
            tool_calls: Vec::new(),
            tool_name: None,
            tool_call_id: None,
        });
    }

    Ok(())
}

fn translate_tools(
    root: &Map<String, Value>,
    allowed_names: Option<&HashSet<String>>,
) -> Result<Vec<OllamaTool>, ProviderError> {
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

            let description = decl_obj
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);

            out.push(OllamaTool {
                kind: "function".to_string(),
                function: OllamaToolFunction {
                    name: name.to_string(),
                    description,
                    parameters: params,
                },
            });
        }
    }

    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OllamaDesiredTier {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThinkingIntent {
    Disabled,
    Level(OllamaDesiredTier),
    EnableDefault,
    Default,
}

fn extract_ollama_think_value(
    model: &str,
    root: &Map<String, Value>,
    effort_override: Option<RoutingEffort>,
    thinking_override: Option<OllamaThinkingSupport>,
) -> Option<OllamaThinkValue> {
    let support = thinking_override.unwrap_or_else(|| {
        find_curated_ollama_model(model)
            .map(|m| m.thinking)
            .unwrap_or(OllamaThinkingSupport::None)
    });
    if support == OllamaThinkingSupport::None {
        return None;
    }

    let final_intent = if let Some(eff) = effort_override {
        match eff {
            RoutingEffort::Off => ThinkingIntent::Disabled,
            RoutingEffort::On => ThinkingIntent::EnableDefault,
            RoutingEffort::Minimal | RoutingEffort::Low => {
                ThinkingIntent::Level(OllamaDesiredTier::Low)
            }
            RoutingEffort::Medium => ThinkingIntent::Level(OllamaDesiredTier::Medium),
            RoutingEffort::High => ThinkingIntent::Level(OllamaDesiredTier::High),
            RoutingEffort::XHigh => ThinkingIntent::Level(OllamaDesiredTier::XHigh),
            RoutingEffort::Max => ThinkingIntent::Level(OllamaDesiredTier::Max),
        }
    } else {
        let thinking_cfg = root
            .get("generationConfig")
            .or_else(|| root.get("generation_config"))
            .and_then(Value::as_object)
            .and_then(|gen_cfg| {
                gen_cfg
                    .get("thinkingConfig")
                    .or_else(|| gen_cfg.get("thinking_config"))
                    .and_then(Value::as_object)
            })?;

        let include_thoughts = thinking_cfg
            .get("includeThoughts")
            .or_else(|| thinking_cfg.get("include_thoughts"))
            .and_then(Value::as_bool);

        let mut intent = None;

        if let Some(level) = thinking_cfg
            .get("thinkingLevel")
            .or_else(|| thinking_cfg.get("thinking_level"))
        {
            intent = match level {
                Value::String(s) => {
                    let normalized = s.trim().to_ascii_uppercase();
                    let bare = normalized
                        .strip_prefix("THINKING_LEVEL_")
                        .unwrap_or(normalized.as_str());
                    match bare {
                        "NONE" | "OFF" => Some(ThinkingIntent::Disabled),
                        "MINIMAL" | "LOW" => Some(ThinkingIntent::Level(OllamaDesiredTier::Low)),
                        "MEDIUM" => Some(ThinkingIntent::Level(OllamaDesiredTier::Medium)),
                        "HIGH" => Some(ThinkingIntent::Level(OllamaDesiredTier::High)),
                        "XHIGH" | "EXTRA_HIGH" | "VERY_HIGH" | "EXTRA" => {
                            Some(ThinkingIntent::Level(OllamaDesiredTier::XHigh))
                        }
                        "MAX" => Some(ThinkingIntent::Level(OllamaDesiredTier::Max)),
                        "MODEL_DEFAULT" | "UNSPECIFIED" => None,
                        _ => None,
                    }
                }
                Value::Number(n) => match n.as_i64() {
                    Some(1 | 4) => Some(ThinkingIntent::Level(OllamaDesiredTier::Low)),
                    Some(2) => Some(ThinkingIntent::Level(OllamaDesiredTier::Medium)),
                    Some(3) => Some(ThinkingIntent::Level(OllamaDesiredTier::High)),
                    Some(5 | 7 | 100) => Some(ThinkingIntent::Level(OllamaDesiredTier::XHigh)),
                    Some(6 | 200) => Some(ThinkingIntent::Level(OllamaDesiredTier::Max)),
                    _ => None,
                },
                _ => None,
            };
        }

        if intent.is_none()
            && let Some(budget) = thinking_cfg
                .get("thinkingBudget")
                .or_else(|| thinking_cfg.get("thinking_budget"))
                .and_then(Value::as_i64)
            && !(budget == 0 && include_thoughts == Some(true))
        {
            intent = Some(if budget <= 0 {
                ThinkingIntent::Disabled
            } else if budget <= 2048 {
                ThinkingIntent::Level(OllamaDesiredTier::Low)
            } else if budget <= 8192 {
                ThinkingIntent::Level(OllamaDesiredTier::Medium)
            } else {
                ThinkingIntent::Level(OllamaDesiredTier::High)
            });
        }

        match intent {
            Some(i) => i,
            None => match include_thoughts {
                Some(false) => ThinkingIntent::Disabled,
                Some(true) => ThinkingIntent::EnableDefault,
                None => ThinkingIntent::Default,
            },
        }
    };

    match (support, final_intent) {
        (OllamaThinkingSupport::None, _) => None,
        (OllamaThinkingSupport::Bool { .. }, ThinkingIntent::Disabled) => {
            Some(OllamaThinkValue::Bool(false))
        }
        (
            OllamaThinkingSupport::Bool { .. },
            ThinkingIntent::EnableDefault | ThinkingIntent::Level(_),
        ) => Some(OllamaThinkValue::Bool(true)),
        (OllamaThinkingSupport::Bool { .. }, ThinkingIntent::Default) => None,
        (OllamaThinkingSupport::Levels { allow_disable, .. }, ThinkingIntent::Disabled) => {
            if allow_disable {
                Some(OllamaThinkValue::Bool(false))
            } else {
                None
            }
        }
        (OllamaThinkingSupport::Levels { default, .. }, ThinkingIntent::EnableDefault) => {
            Some(OllamaThinkValue::Level(default.to_string()))
        }
        (OllamaThinkingSupport::Levels { .. }, ThinkingIntent::Default) => None,
        (
            OllamaThinkingSupport::Levels {
                values, default, ..
            },
            ThinkingIntent::Level(tier),
        ) => {
            let preference: &[&str] = match tier {
                OllamaDesiredTier::Low => &["low", "medium", "high", "max", "xhigh"],
                OllamaDesiredTier::Medium => &["medium", "low", "high", "max", "xhigh"],
                OllamaDesiredTier::High => &["high", "max", "xhigh", "medium", "low"],
                OllamaDesiredTier::XHigh => &["xhigh", "max", "high", "medium", "low"],
                OllamaDesiredTier::Max => &["max", "xhigh", "high", "medium", "low"],
            };
            let chosen = preference
                .iter()
                .copied()
                .find(|candidate| values.contains(candidate))
                .unwrap_or(default);
            Some(OllamaThinkValue::Level(chosen.to_string()))
        }
    }
}

fn extract_ollama_options(root: &Map<String, Value>) -> Option<OllamaOptions> {
    let gen_cfg = root
        .get("generationConfig")
        .or_else(|| root.get("generation_config"))
        .and_then(Value::as_object)?;

    let temperature = gen_cfg
        .get("temperature")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let top_p = gen_cfg
        .get("topP")
        .or_else(|| gen_cfg.get("top_p"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    let top_k = gen_cfg
        .get("topK")
        .or_else(|| gen_cfg.get("top_k"))
        .and_then(Value::as_u64);
    let num_predict = gen_cfg
        .get("maxOutputTokens")
        .or_else(|| gen_cfg.get("max_output_tokens"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    let stop: Vec<String> = gen_cfg
        .get("stopSequences")
        .or_else(|| gen_cfg.get("stop_sequences"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let opts = OllamaOptions {
        temperature,
        top_p,
        top_k,
        num_predict,
        num_ctx: None,
        stop,
    };

    if opts.is_empty() { None } else { Some(opts) }
}

#[derive(Debug)]
pub struct OllamaStreamTranslation {
    pub chunks: Vec<Value>,
    pub terminal_error: Option<ProviderError>,
}

#[derive(Debug)]
pub struct OllamaNdjsonTranslator {
    model: String,
    response_id: String,
    next_call_seq: u64,
    used_call_ids: HashSet<String>,
    emitted_tool_calls: bool,
    done_seen: bool,
    errored: bool,
}

impl OllamaNdjsonTranslator {
    pub fn new(model: impl Into<String>) -> Self {
        Self::with_response_id(model, synthesize_ollama_response_id())
    }

    pub fn with_response_id(model: impl Into<String>, response_id: String) -> Self {
        Self {
            model: model.into(),
            response_id,
            next_call_seq: 0,
            used_call_ids: HashSet::new(),
            emitted_tool_calls: false,
            done_seen: false,
            errored: false,
        }
    }

    pub fn response_id(&self) -> &str {
        &self.response_id
    }

    pub fn emitted_tool_calls(&self) -> bool {
        self.emitted_tool_calls
    }

    fn allocate_outbound_call_id(&mut self, explicit: Option<&str>) -> String {
        if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            let candidate = normalize_lookup_call_id(raw);
            if self.used_call_ids.insert(candidate.clone()) {
                return candidate;
            }
        }
        loop {
            self.next_call_seq = self.next_call_seq.saturating_add(1);
            let candidate = format!("call_ollama_{}", self.next_call_seq);
            if self.used_call_ids.insert(candidate.clone()) {
                return candidate;
            }
        }
    }

    fn translate_response_parts(
        &mut self,
        msg: Option<&OllamaResponseMessage>,
    ) -> Result<Vec<Value>, ProviderError> {
        let Some(msg) = msg else {
            return Ok(Vec::new());
        };
        let mut parts = Vec::new();
        if let Some(thinking) = msg.thinking.as_deref()
            && !thinking.is_empty()
        {
            parts.push(json!({ "text": thinking, "thought": true }));
        }
        if let Some(content) = msg.content.as_deref()
            && !content.is_empty()
        {
            parts.push(json!({ "text": content }));
        }
        if let Some(calls) = msg.tool_calls.as_deref() {
            for tc in calls {
                let name = tc.function.name.trim();
                if name.is_empty() {
                    return Err(ProviderError::Upstream(
                        "upstream Ollama tool call missing function name".to_string(),
                    ));
                }
                let args = normalize_outbound_tool_args(tc.function.arguments.as_ref())?;
                let id = self.allocate_outbound_call_id(tc.id.as_deref());
                self.emitted_tool_calls = true;
                parts.push(json!({
                    "functionCall": {
                        "id": id,
                        "name": name,
                        "args": args
                    }
                }));
            }
        }
        Ok(parts)
    }

    pub fn push_line(&mut self, line: &[u8]) -> Result<OllamaStreamTranslation, ProviderError> {
        let trimmed = trim_ascii_bytes(line);
        if trimmed.is_empty() || self.errored {
            return Ok(OllamaStreamTranslation {
                chunks: Vec::new(),
                terminal_error: None,
            });
        }

        let resp: OllamaChatResponse = serde_json::from_slice(trimmed).map_err(|_| {
            self.errored = true;
            ProviderError::Upstream("upstream Ollama NDJSON stream contained invalid JSON".into())
        })?;

        if resp.error.is_some() {
            self.errored = true;
            let (_, err_json) = sanitize_ollama_error_json(502, trimmed);
            return Ok(OllamaStreamTranslation {
                chunks: vec![err_json],
                terminal_error: Some(ProviderError::Upstream(
                    "upstream Ollama stream reported an error".to_string(),
                )),
            });
        }

        let parts = match self.translate_response_parts(resp.message.as_ref()) {
            Ok(parts) => parts,
            Err(err) => {
                self.errored = true;
                return Err(err);
            }
        };

        let model_version = resolve_model_version(resp.model.as_deref(), &self.model);

        if resp.done {
            self.done_seen = true;
            let chunk = build_gemini_response_chunk(
                parts,
                Some(map_done_reason(resp.done_reason.as_deref())),
                Some(&self.response_id),
                model_version,
                build_usage_metadata(&resp),
            );
            return Ok(OllamaStreamTranslation {
                chunks: vec![chunk],
                terminal_error: None,
            });
        }

        if parts.is_empty() {
            return Ok(OllamaStreamTranslation {
                chunks: Vec::new(),
                terminal_error: None,
            });
        }

        let chunk = build_gemini_response_chunk(parts, None, None, model_version, None);
        Ok(OllamaStreamTranslation {
            chunks: vec![chunk],
            terminal_error: None,
        })
    }

    pub fn finish(&mut self) -> Result<Vec<Value>, ProviderError> {
        if !self.done_seen && !self.errored {
            self.errored = true;
            return Err(ProviderError::Upstream(
                "upstream Ollama stream ended before done: true".to_string(),
            ));
        }
        Ok(Vec::new())
    }
}

pub fn translate_ollama_unary_response(
    model: &str,
    ollama_body: &[u8],
) -> Result<(u16, Value), ProviderError> {
    let resp: OllamaChatResponse = serde_json::from_slice(ollama_body).map_err(|_| {
        ProviderError::Upstream("upstream Ollama unary response was invalid JSON".to_string())
    })?;

    if resp.error.is_some() {
        return Ok(sanitize_ollama_error_json(502, ollama_body));
    }

    let mut translator = OllamaNdjsonTranslator::new(model);
    let parts = translator.translate_response_parts(resp.message.as_ref())?;
    let model_version = resolve_model_version(resp.model.as_deref(), model);
    let response_id = translator.response_id().to_string();

    let payload = build_gemini_response_chunk(
        parts,
        Some(map_done_reason(resp.done_reason.as_deref())),
        Some(&response_id),
        model_version,
        build_usage_metadata(&resp),
    );
    Ok((200, payload))
}

fn is_ollama_context_length_error(upstream_body: &[u8]) -> bool {
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(upstream_body) else {
        return false;
    };
    obj.get("error")
        .and_then(Value::as_str)
        .is_some_and(|msg| msg.to_ascii_lowercase().contains("context length"))
}

pub fn sanitize_ollama_error_json(status: u16, upstream_body: &[u8]) -> (u16, Value) {
    let (mapped_status, grpc_status, message) = match status {
        401 => (
            401,
            "UNAUTHENTICATED",
            "Ollama API key was rejected — check your key in Antigravity Companion settings",
        ),
        403 => (
            403,
            "PERMISSION_DENIED",
            "Ollama Cloud access denied for this account or model",
        ),
        404 => (
            404,
            "NOT_FOUND",
            "Requested Ollama model or endpoint was not found",
        ),
        408 => (
            408,
            "DEADLINE_EXCEEDED",
            "Ollama upstream request timed out",
        ),
        429 => (
            429,
            "RESOURCE_EXHAUSTED",
            "Ollama Cloud rate limit or usage quota reached",
        ),
        400 if is_ollama_context_length_error(upstream_body) => (
            400,
            "INVALID_ARGUMENT",
            "Prompt exceeds Ollama's context length — increase Context override (num_ctx) in Antigravity Companion settings",
        ),
        400 => (
            400,
            "INVALID_ARGUMENT",
            "Ollama rejected the request as invalid",
        ),
        code if (400..500).contains(&code) => {
            (code, "INVALID_ARGUMENT", "Ollama rejected the request")
        }
        500 => (503, "UNAVAILABLE", "Ollama upstream service error"),
        501 => (
            501,
            "UNIMPLEMENTED",
            "Ollama upstream endpoint is not implemented",
        ),
        502 => (502, "UNAVAILABLE", "Ollama upstream service error"),
        503 => (503, "UNAVAILABLE", "Ollama upstream service error"),
        504 => (
            504,
            "DEADLINE_EXCEEDED",
            "Ollama upstream request timed out",
        ),
        code if (505..600).contains(&code) => (503, "UNAVAILABLE", "Ollama upstream service error"),
        _ => (502, "UNAVAILABLE", "Ollama upstream service error"),
    };

    (
        mapped_status,
        json!({
            "error": {
                "code": mapped_status,
                "message": message,
                "status": grpc_status
            }
        }),
    )
}

fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

fn normalize_outbound_tool_args(raw: Option<&Value>) -> Result<Value, ProviderError> {
    match raw {
        None | Some(Value::Null) => Ok(json!({})),
        Some(val @ Value::Object(_)) => Ok(val.clone()),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Ok(json!({}))
            } else {
                let parsed: Value = serde_json::from_str(s).map_err(|_| {
                    ProviderError::Upstream(
                        "upstream Ollama tool call arguments string was invalid JSON".to_string(),
                    )
                })?;
                if parsed.is_object() {
                    Ok(parsed)
                } else {
                    Err(ProviderError::Upstream(
                        "upstream Ollama tool call arguments must be a JSON object".to_string(),
                    ))
                }
            }
        }
        Some(_) => Err(ProviderError::Upstream(
            "upstream Ollama tool call arguments must be a JSON object".to_string(),
        )),
    }
}

fn map_done_reason(reason: Option<&str>) -> &'static str {
    match reason.map(str::trim) {
        Some("length") => "MAX_TOKENS",
        Some("safety" | "content_filter") => "SAFETY",
        Some("recitation") => "RECITATION",
        _ => "STOP",
    }
}

fn resolve_model_version<'a>(
    resp_model: Option<&'a str>,
    fallback_model: &'a str,
) -> Option<&'a str> {
    resp_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = fallback_model.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
}

fn build_usage_metadata(resp: &OllamaChatResponse) -> Option<Value> {
    if resp.prompt_eval_count.is_none()
        && resp.prompt_eval_cached_count.is_none()
        && resp.eval_count.is_none()
    {
        return None;
    }

    let prompt_tokens = resp.prompt_eval_count.unwrap_or(0);
    let output_tokens = resp.eval_count.unwrap_or(0);
    let total_tokens = prompt_tokens.saturating_add(output_tokens);

    let mut usage = Map::new();
    usage.insert("promptTokenCount".to_string(), json!(prompt_tokens));
    if let Some(cached) = resp.prompt_eval_cached_count
        && cached > 0
    {
        usage.insert("cachedContentTokenCount".to_string(), json!(cached));
    }
    usage.insert("candidatesTokenCount".to_string(), json!(output_tokens));
    usage.insert("totalTokenCount".to_string(), json!(total_tokens));
    Some(Value::Object(usage))
}

fn build_gemini_response_chunk(
    parts: Vec<Value>,
    finish_reason: Option<&str>,
    response_id: Option<&str>,
    model_version: Option<&str>,
    usage_metadata: Option<Value>,
) -> Value {
    let mut candidate = Map::new();
    candidate.insert(
        "content".to_string(),
        json!({
            "role": "model",
            "parts": parts
        }),
    );
    if let Some(reason) = finish_reason {
        candidate.insert(
            "finishReason".to_string(),
            Value::String(reason.to_string()),
        );
    }
    candidate.insert("index".to_string(), json!(0));

    let mut root = Map::new();
    root.insert(
        "candidates".to_string(),
        Value::Array(vec![Value::Object(candidate)]),
    );
    if let Some(id) = response_id {
        root.insert("responseId".to_string(), Value::String(id.to_string()));
    }
    if let Some(mv) = model_version {
        root.insert("modelVersion".to_string(), Value::String(mv.to_string()));
    }
    if let Some(usage) = usage_metadata {
        root.insert("usageMetadata".to_string(), usage);
    }
    Value::Object(root)
}

#[cfg(test)]
mod tests {
    use companion_core::sanitize_response_id;
    use serde_json::json;

    use super::*;

    #[test]
    fn translates_system_instruction_options_and_stream_flag() {
        let body = json!({
            "systemInstruction": {
                "parts": [
                    { "text": "Be concise." },
                    { "text": "internal thought", "thought": true },
                    { "text": "Follow rules." }
                ]
            },
            "contents": [
                { "role": "user", "parts": [{ "text": "hello" }] }
            ],
            "generationConfig": {
                "temperature": 0.5,
                "topP": 0.9,
                "topK": 40,
                "maxOutputTokens": 2048,
                "stopSequences": ["STOP"]
            }
        });
        let out =
            translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), false)
                .expect("translate");
        assert_eq!(out["model"], "kimi-k3.1-pro");
        assert_eq!(out["stream"], false);
        assert_eq!(out["messages"][0]["role"], "system");
        assert_eq!(
            out["messages"][0]["content"],
            "Be concise.\n\nFollow rules."
        );
        assert_eq!(out["messages"][1]["role"], "user");
        assert_eq!(out["messages"][1]["content"], "hello");
        assert_eq!(out["options"]["temperature"], 0.5);
        assert_eq!(out["options"]["top_p"], 0.9);
        assert_eq!(out["options"]["top_k"], 40);
        assert_eq!(out["options"]["num_predict"], 2048);
        assert_eq!(out["options"]["stop"], json!(["STOP"]));

        let minimal = json!({
            "systemInstruction": "Plain sys",
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
        });
        let out2 = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            minimal.to_string().as_bytes(),
            true,
        )
        .expect("translate minimal");
        assert_eq!(out2["stream"], true);
        assert_eq!(out2["messages"][0]["content"], "Plain sys");
        assert!(out2.get("options").is_none());
    }

    #[test]
    fn rejects_cloud_structured_outputs_with_invalid_request() {
        for gen_cfg in [
            json!({ "responseSchema": { "type": "OBJECT" } }),
            json!({ "response_schema": { "type": "STRING" } }),
            json!({ "responseJsonSchema": { "type": "object" } }),
            json!({ "responseMimeType": "application/json" }),
            json!({ "response_mime_type": "Application/JSON; charset=utf-8" }),
            json!({ "responseMimeType": "text/x.enum" }),
        ] {
            let body = json!({
                "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
                "generationConfig": gen_cfg
            });
            let err = translate_gemini_to_ollama_request(
                "kimi-k3.1-pro",
                body.to_string().as_bytes(),
                true,
            )
            .expect_err("must reject structured output");
            assert!(matches!(err, ProviderError::InvalidRequest(_)));
        }

        let allowed = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": {
                "responseSchema": null,
                "responseMimeType": "text/plain"
            }
        });
        translate_gemini_to_ollama_request("kimi-k3.1-pro", allowed.to_string().as_bytes(), true)
            .expect("text/plain and null schema allowed");
    }

    #[test]
    fn strips_foreign_thought_signatures_and_replays_assistant_thinking() {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "solve" }] },
                {
                    "role": "model",
                    "parts": [
                        { "text": "plan step 1", "thought": true, "thoughtSignature": "sig1" },
                        { "text": "", "thought": true, "thoughtSignature": "codex-carrier" },
                        { "text": "final answer", "thoughtSignature": "sig2" },
                        {
                            "functionCall": { "name": "read_file", "args": { "path": "a.rs" } },
                            "thoughtSignature": "sig3"
                        }
                    ]
                }
            ]
        });
        let out =
            translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), true)
                .expect("translate");
        let serialized = out.to_string();
        assert!(!serialized.contains("thoughtSignature"));
        assert!(!serialized.contains("thought_signature"));
        assert_eq!(out["messages"][1]["role"], "assistant");
        assert_eq!(out["messages"][1]["thinking"], "plan step 1");
        assert_eq!(out["messages"][1]["content"], "final answer");
        assert_eq!(
            out["messages"][1]["tool_calls"][0]["function"]["name"],
            "read_file"
        );

        let carrier_only = json!({
            "contents": [
                {
                    "role": "model",
                    "parts": [
                        { "text": "", "thought": true, "thoughtSignature": "carrier" },
                        { "text": "hi" }
                    ]
                }
            ]
        });
        let out2 = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            carrier_only.to_string().as_bytes(),
            true,
        )
        .expect("carrier only");
        assert!(out2["messages"][0].get("thinking").is_none());
    }

    #[test]
    fn enforces_tool_flush_ordering_and_correlates_parallel_call_ids() {
        let huge_id = "x".repeat(80);
        let body = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "check files" }] },
                {
                    "role": "model",
                    "parts": [
                        { "functionCall": { "name": "read_file", "args": { "path": "a" } } },
                        { "functionCall": { "name": "read_file", "args": { "path": "b" } } },
                        { "functionCall": { "id": huge_id, "name": "list_dir", "args": {} } }
                    ]
                },
                {
                    "role": "user",
                    "parts": [
                        { "text": "preface " },
                        { "functionResponse": { "name": "read_file", "response": { "ok": 1 } } },
                        { "functionResponse": { "name": "read_file", "response": "raw text" } },
                        { "functionResponse": { "id": huge_id, "response": { "files": [] } } },
                        { "inlineData": { "mimeType": "image/png", "data": "AQID" } },
                        { "text": "summarize" }
                    ]
                }
            ]
        });

        let out =
            translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), true)
                .expect("translate");
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 6);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        let tcs = msgs[1]["tool_calls"].as_array().unwrap();
        assert_eq!(tcs[0]["id"], "call_1_0");
        assert_eq!(tcs[1]["id"], "call_1_1");
        let id2 = tcs[2]["id"].as_str().unwrap();
        assert!(id2.starts_with("call_h") && id2.len() <= MAX_OLLAMA_CALL_ID_LEN);

        assert_eq!(msgs[2]["role"], "tool");
        assert_eq!(msgs[2]["tool_name"], "read_file");
        assert_eq!(msgs[2]["tool_call_id"], "call_1_0");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_name"], "read_file");
        assert_eq!(msgs[3]["tool_call_id"], "call_1_1");
        assert_eq!(msgs[4]["role"], "tool");
        assert_eq!(msgs[4]["tool_name"], "list_dir");
        assert_eq!(msgs[4]["tool_call_id"], id2);
        assert_eq!(msgs[5]["role"], "user");
        assert_eq!(msgs[5]["content"], "preface summarize");
        assert_eq!(msgs[5]["images"], json!(["AQID"]));

        // Pure functionResponse turn must not emit trailing empty user message
        let pure_fr = json!({
            "contents": [
                { "role": "model", "parts": [{ "functionCall": { "name": "ping", "args": {} } }] },
                { "role": "user", "parts": [{ "functionResponse": { "name": "ping", "response": {} } }, { "text": "" }] }
            ]
        });
        let pure_out = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            pure_fr.to_string().as_bytes(),
            true,
        )
        .expect("pure fr");
        assert_eq!(pure_out["messages"].as_array().unwrap().len(), 2);
        assert_eq!(pure_out["messages"][1]["role"], "tool");
    }

    #[test]
    fn maps_thinking_config_against_curated_ollama_thinking_support() {
        let req = |cfg: serde_json::Value| {
            json!({
                "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
                "generationConfig": { "thinkingConfig": cfg }
            })
        };

        // None / unknown models omit think always
        for model in [
            "mistral-large-4",
            "minimax-m3.1-flash",
            "qwen3:32b",
            "gpt-oss:20b",
        ] {
            let out = translate_gemini_to_ollama_request(
                model,
                req(json!({ "thinkingLevel": "HIGH", "thinkingBudget": 4096 }))
                    .to_string()
                    .as_bytes(),
                true,
            )
            .unwrap();
            assert!(out.get("think").is_none(), "expected no think for {model}");
        }

        // Bool { default: false } -> gemma4:31b
        assert_eq!(
            translate_gemini_to_ollama_request(
                "gemma4:31b",
                req(json!({ "includeThoughts": true }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            true
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "gemma4:31b",
                req(json!({ "thinkingLevel": "NONE" }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            false
        );

        // Levels { allow_disable: false } -> glm-5.3, gpt-oss:120b
        let disabled_glm = translate_gemini_to_ollama_request(
            "glm-5.3",
            req(json!({ "thinkingLevel": "NONE" }))
                .to_string()
                .as_bytes(),
            true,
        )
        .unwrap();
        assert!(disabled_glm.get("think").is_none());

        assert_eq!(
            translate_gemini_to_ollama_request(
                "glm-5.3",
                req(json!({ "thinkingLevel": "XHIGH" }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            "max"
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "gpt-oss:120b",
                req(json!({ "thinkingLevel": 7 })).to_string().as_bytes(),
                true
            )
            .unwrap()["think"],
            "high"
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "glm-5.3",
                req(json!({ "thinkingLevel": "MEDIUM" }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            "low"
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "gpt-oss:120b",
                req(json!({ "thinkingLevel": "MEDIUM" }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            "medium"
        );

        // Levels { allow_disable: true } -> kimi-k3.1-pro, muse-spark-open
        assert_eq!(
            translate_gemini_to_ollama_request(
                "kimi-k3.1-pro",
                req(json!({ "thinkingBudget": 0 })).to_string().as_bytes(),
                true
            )
            .unwrap()["think"],
            false
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "muse-spark-open",
                req(json!({ "thinkingLevel": "XHIGH" }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            "xhigh"
        );
    }

    #[test]
    fn translates_tools_with_normalized_schema_and_tool_config_none_and_images() {
        let body = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    { "inlineData": { "mimeType": "image/jpeg", "data": "/9j/4AAQ" } },
                    { "text": "describe" }
                ]
            }],
            "tools": [{
                "functionDeclarations": [
                    {
                        "name": "keep_me",
                        "description": "desc",
                        "parameters": {
                            "type": "OBJECT",
                            "propertyOrdering": ["x"],
                            "properties": { "x": { "type": "STRING", "nullable": true } }
                        }
                    },
                    { "name": "drop_me", "parameters": { "type": "OBJECT" } }
                ]
            }],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "ANY",
                    "allowedFunctionNames": ["keep_me"]
                }
            }
        });
        let out =
            translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), true)
                .unwrap();
        assert_eq!(out["messages"][0]["images"], json!(["/9j/4AAQ"]));
        let tools = out["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["function"]["name"], "keep_me");
        assert_eq!(tools[0]["function"]["parameters"]["type"], "object");
        assert!(
            tools[0]["function"]["parameters"]
                .get("propertyOrdering")
                .is_none()
        );
        assert_eq!(
            tools[0]["function"]["parameters"]["properties"]["x"]["type"],
            json!(["string", "null"])
        );

        let none_mode = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "tools": [{ "functionDeclarations": [{ "name": "f", "parameters": { "type": "OBJECT" } }] }],
            "toolConfig": { "functionCallingConfig": { "mode": "NONE" } }
        });
        let out_none = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            none_mode.to_string().as_bytes(),
            true,
        )
        .unwrap();
        assert!(out_none.get("tools").is_none());

        let bad_mime = json!({
            "contents": [{
                "role": "user",
                "parts": [{ "inlineData": { "mimeType": "application/pdf", "data": "AA==" } }]
            }]
        });
        assert!(matches!(
            translate_gemini_to_ollama_request(
                "kimi-k3.1-pro",
                bad_mime.to_string().as_bytes(),
                true
            ),
            Err(ProviderError::InvalidRequest(_))
        ));
    }

    #[test]
    fn translates_ndjson_deltas_tool_calls_final_done_chunk_and_usage_metadata() {
        let resp_id = synthesize_ollama_response_id();
        assert!(resp_id.starts_with("agyc-ollama-"));
        assert!(sanitize_response_id(&resp_id).is_some());

        let mut tr = OllamaNdjsonTranslator::with_response_id("kimi-k3.1-pro", resp_id.clone());

        let s1 = tr
            .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","thinking":"think..."},"done":false}"#)
            .unwrap();
        assert_eq!(
            s1.chunks[0]["candidates"][0]["content"]["parts"][0],
            json!({ "text": "think...", "thought": true })
        );

        let s2 = tr
            .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","content":"hi "},"done":false}"#)
            .unwrap();
        assert_eq!(
            s2.chunks[0]["candidates"][0]["content"]["parts"][0],
            json!({ "text": "hi " })
        );

        let s3 = tr
            .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","tool_calls":[{"function":{"name":"read_file","arguments":{"path":"a.rs"}}},{"id":"call_xyz","function":{"name":"list_dir","arguments":{}}}]},"done":false}"#)
            .unwrap();
        assert!(tr.emitted_tool_calls());
        let p3 = &s3.chunks[0]["candidates"][0]["content"]["parts"];
        assert_eq!(p3[0]["functionCall"]["id"], "call_ollama_1");
        assert_eq!(p3[1]["functionCall"]["id"], "call_xyz");

        let s4 = tr
            .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","content":"done!"},"done":true,"done_reason":"stop","prompt_eval_count":100,"prompt_eval_cached_count":40,"eval_count":25}"#)
            .unwrap();
        let final_chunk = &s4.chunks[0];
        assert_eq!(final_chunk["candidates"][0]["finishReason"], "STOP");
        assert_eq!(
            final_chunk["candidates"][0]["content"]["parts"][0]["text"],
            "done!"
        );
        assert_eq!(final_chunk["responseId"], resp_id);
        assert_eq!(final_chunk["modelVersion"], "kimi-k3.1-pro");
        assert_eq!(
            final_chunk["usageMetadata"],
            json!({
                "promptTokenCount": 100,
                "cachedContentTokenCount": 40,
                "candidatesTokenCount": 25,
                "totalTokenCount": 125
            })
        );
        assert!(tr.finish().unwrap().is_empty());
    }

    #[test]
    fn translates_unary_generate_content_response_with_thinking_content_tools_and_usage() {
        let body = json!({
            "model": "kimi-k3.1-pro",
            "message": {
                "role": "assistant",
                "thinking": "let me check",
                "content": "checking",
                "tool_calls": [{ "function": { "name": "ls", "arguments": { "dir": "." } } }]
            },
            "done": true,
            "done_reason": "length",
            "prompt_eval_count": 50,
            "prompt_eval_cached_count": 0,
            "eval_count": 10
        });
        let (status, out) =
            translate_ollama_unary_response("kimi-k3.1-pro", body.to_string().as_bytes())
                .expect("unary");
        assert_eq!(status, 200);
        assert_eq!(out["candidates"][0]["finishReason"], "MAX_TOKENS");
        let parts = out["candidates"][0]["content"]["parts"].as_array().unwrap();
        assert_eq!(parts[0], json!({ "text": "let me check", "thought": true }));
        assert_eq!(parts[1], json!({ "text": "checking" }));
        assert_eq!(parts[2]["functionCall"]["name"], "ls");
        assert!(sanitize_response_id(out["responseId"].as_str().unwrap()).is_some());
        assert_eq!(out["modelVersion"], "kimi-k3.1-pro");
        assert!(
            out["usageMetadata"]
                .get("cachedContentTokenCount")
                .is_none()
        );
        assert_eq!(out["usageMetadata"]["totalTokenCount"], 60);
    }

    #[test]
    fn translates_mid_stream_ndjson_error_to_sanitized_sse_error_and_terminal_err_and_rejects_eof_without_done()
     {
        let mut tr = OllamaNdjsonTranslator::new("kimi-k3.1-pro");
        let step = tr
            .push_line(br#"{"error":"upstream failed with key AIzaSySecret123"}"#)
            .expect("returns translation with terminal_error");
        assert!(step.terminal_error.is_some());
        assert_eq!(step.chunks[0]["error"]["code"], 502);
        assert!(!step.chunks[0].to_string().contains("AIzaSySecret123"));

        let mut tr2 = OllamaNdjsonTranslator::new("kimi-k3.1-pro");
        tr2.push_line(br#"{"message":{"content":"partial"},"done":false}"#)
            .unwrap();
        assert!(matches!(tr2.finish(), Err(ProviderError::Upstream(_))));
    }

    #[test]
    fn maps_all_curated_ollama_thinking_efforts_to_exact_api_chat_think_values() {
        let req = |cfg: serde_json::Value| {
            json!({
                "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
                "generationConfig": { "thinkingConfig": cfg }
            })
        };

        // 1. Every Levels model maps Antigravity's string & numeric thinkingLevel cleanly.
        struct EffortCase {
            level_str: &'static str,
            level_num: i64,
            expected_think: &'static str,
        }
        struct ModelEffortSpec {
            model: &'static str,
            levels: &'static [EffortCase],
        }
        const LEVEL_CASES: &[ModelEffortSpec] = &[
            ModelEffortSpec {
                model: "kimi-k3.1-pro",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "MEDIUM",
                        level_num: 2,
                        expected_think: "medium",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                    EffortCase {
                        level_str: "MAX",
                        level_num: 6,
                        expected_think: "max",
                    },
                ],
            },
            ModelEffortSpec {
                model: "glm-5.3",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                    EffortCase {
                        level_str: "MAX",
                        level_num: 6,
                        expected_think: "max",
                    },
                ],
            },
            ModelEffortSpec {
                model: "deepseek-v4-pro:0813",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                    EffortCase {
                        level_str: "MAX",
                        level_num: 6,
                        expected_think: "max",
                    },
                ],
            },
            ModelEffortSpec {
                model: "muse-spark-open",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "MEDIUM",
                        level_num: 2,
                        expected_think: "medium",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                    EffortCase {
                        level_str: "XHIGH",
                        level_num: 7,
                        expected_think: "xhigh",
                    },
                ],
            },
            ModelEffortSpec {
                model: "deepseek-v4.1-flash",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                    EffortCase {
                        level_str: "MAX",
                        level_num: 6,
                        expected_think: "max",
                    },
                ],
            },
            ModelEffortSpec {
                model: "deepseek-v4.1-flash:1214",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                    EffortCase {
                        level_str: "MAX",
                        level_num: 6,
                        expected_think: "max",
                    },
                ],
            },
            ModelEffortSpec {
                model: "glm-5.3-flash",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                    EffortCase {
                        level_str: "MAX",
                        level_num: 6,
                        expected_think: "max",
                    },
                ],
            },
            ModelEffortSpec {
                model: "gpt-oss:120b",
                levels: &[
                    EffortCase {
                        level_str: "LOW",
                        level_num: 1,
                        expected_think: "low",
                    },
                    EffortCase {
                        level_str: "MEDIUM",
                        level_num: 2,
                        expected_think: "medium",
                    },
                    EffortCase {
                        level_str: "HIGH",
                        level_num: 3,
                        expected_think: "high",
                    },
                ],
            },
        ];

        for spec in LEVEL_CASES {
            for case in spec.levels {
                let out_str = translate_gemini_to_ollama_request(
                    spec.model,
                    req(json!({ "includeThoughts": true, "thinkingLevel": case.level_str }))
                        .to_string()
                        .as_bytes(),
                    true,
                )
                .unwrap();
                assert_eq!(
                    out_str["think"], case.expected_think,
                    "{} string {}",
                    spec.model, case.level_str
                );

                let out_num = translate_gemini_to_ollama_request(
                    spec.model,
                    req(json!({ "includeThoughts": true, "thinkingLevel": case.level_num }))
                        .to_string()
                        .as_bytes(),
                    true,
                )
                .unwrap();
                assert_eq!(
                    out_num["think"], case.expected_think,
                    "{} numeric {}",
                    spec.model, case.level_num
                );
            }
        }

        // Verify numeric 4 (MINIMAL), 5/100 (EXTRA_HIGH), 200 (MAX) match genaisdk.toGenaiThinkingLevel.
        assert_eq!(
            translate_gemini_to_ollama_request(
                "kimi-k3.1-pro",
                req(json!({ "thinkingLevel": 4 })).to_string().as_bytes(),
                true
            )
            .unwrap()["think"],
            "low"
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "muse-spark-open",
                req(json!({ "thinkingLevel": 5 })).to_string().as_bytes(),
                true
            )
            .unwrap()["think"],
            "xhigh"
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "muse-spark-open",
                req(json!({ "thinkingLevel": 100 })).to_string().as_bytes(),
                true
            )
            .unwrap()["think"],
            "xhigh"
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "kimi-k3.1-pro",
                req(json!({ "thinkingLevel": 200 })).to_string().as_bytes(),
                true
            )
            .unwrap()["think"],
            "max"
        );

        // Distinct Max vs XHigh preference: Max prefers "max" over "xhigh", XHigh prefers "xhigh" over "max".
        assert_eq!(
            translate_gemini_to_ollama_request(
                "kimi-k3.1-pro",
                req(json!({ "thinkingLevel": "MAX" }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            "max"
        );
        assert_eq!(
            translate_gemini_to_ollama_request(
                "muse-spark-open",
                req(json!({ "thinkingLevel": "XHIGH" }))
                    .to_string()
                    .as_bytes(),
                true
            )
            .unwrap()["think"],
            "xhigh"
        );

        // 2. Bool models: language_server 1-slot sentinel {includeThoughts: true, thinkingBudget: 0}
        // must enable thinking (think: true), while thinkingBudget: 0 alone or includeThoughts: false disables it.
        for model in ["hy4", "mimo-v2.6-pro", "gemma4:31b"] {
            let ls_sentinel = translate_gemini_to_ollama_request(
                model,
                req(json!({ "includeThoughts": true, "thinkingBudget": 0 }))
                    .to_string()
                    .as_bytes(),
                true,
            )
            .unwrap();
            assert_eq!(
                ls_sentinel["think"], true,
                "{model} with includeThoughts:true + thinkingBudget:0 must emit think:true"
            );

            let budget_zero_only = translate_gemini_to_ollama_request(
                model,
                req(json!({ "thinkingBudget": 0 })).to_string().as_bytes(),
                true,
            )
            .unwrap();
            assert_eq!(
                budget_zero_only["think"], false,
                "{model} with thinkingBudget:0 alone must emit think:false"
            );

            let explicit_off = translate_gemini_to_ollama_request(
                model,
                req(json!({ "includeThoughts": false, "thinkingBudget": 0 }))
                    .to_string()
                    .as_bytes(),
                true,
            )
            .unwrap();
            assert_eq!(
                explicit_off["think"], false,
                "{model} with includeThoughts:false + thinkingBudget:0 must emit think:false"
            );

            let level_off = translate_gemini_to_ollama_request(
                model,
                req(json!({ "thinkingLevel": "OFF" }))
                    .to_string()
                    .as_bytes(),
                true,
            )
            .unwrap();
            assert_eq!(
                level_off["think"], false,
                "{model} with thinkingLevel:OFF must emit think:false"
            );
        }

        // 3. None models omit think even when thinkingLevel/includeThoughts are sent.
        for model in ["mistral-large-4", "minimax-m3.1-flash"] {
            let out = translate_gemini_to_ollama_request(
                model,
                req(json!({ "includeThoughts": true, "thinkingLevel": "HIGH" }))
                    .to_string()
                    .as_bytes(),
                true,
            )
            .unwrap();
            assert!(out.get("think").is_none(), "{model} must omit think");
        }
    }

    #[test]
    fn multi_turn_serialized_request_preserves_byte_for_byte_prefix_stability() {
        let huge_id =
            "call_very_long_identifier_exceeding_sixty_four_characters_for_fnv1a_hashing_check";
        assert!(huge_id.len() > MAX_OLLAMA_CALL_ID_LEN);

        let tools_canonical = json!([{
            "functionDeclarations": [
                {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {
                        "type": "OBJECT",
                        "properties": {
                            "path": { "type": "STRING" },
                            "encoding": { "type": "STRING", "nullable": true }
                        },
                        "required": ["path"]
                    }
                },
                {
                    "name": "list_dir",
                    "description": "List directory",
                    "parameters": {
                        "type": "OBJECT",
                        "properties": {
                            "recursive": { "type": "BOOLEAN" },
                            "dir": { "type": "STRING" }
                        }
                    }
                }
            ]
        }]);

        let tools_shuffled = serde_json::from_str::<Value>(
            r#"[{
                "functionDeclarations": [
                    {
                        "parameters": {
                            "required": ["path"],
                            "properties": {
                                "encoding": { "nullable": true, "type": "STRING" },
                                "path": { "type": "STRING" }
                            },
                            "type": "OBJECT"
                        },
                        "description": "Read a file",
                        "name": "read_file"
                    },
                    {
                        "parameters": {
                            "properties": {
                                "dir": { "type": "STRING" },
                                "recursive": { "type": "BOOLEAN" }
                            },
                            "type": "OBJECT"
                        },
                        "name": "list_dir",
                        "description": "List directory"
                    }
                ]
            }]"#,
        )
        .unwrap();

        let sys = json!({ "parts": [{ "text": "System prompt" }] });
        let gen_cfg = json!({
            "temperature": 0.2,
            "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "MAX" }
        });

        let turn1_contents = json!([
            { "role": "user", "parts": [{ "text": "Inspect repo" }] }
        ]);
        let req_t1 = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            json!({
                "systemInstruction": sys,
                "contents": turn1_contents,
                "tools": tools_canonical,
                "generationConfig": gen_cfg
            })
            .to_string()
            .as_bytes(),
            true,
        )
        .unwrap();

        let turn2_contents = json!([
            { "role": "user", "parts": [{ "text": "Inspect repo" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "thinking turn 1", "thought": true, "thoughtSignature": "sig-a" },
                    { "functionCall": { "name": "read_file", "args": { "path": "a.rs", "encoding": "utf-8" } } },
                    { "functionCall": { "name": "read_file", "args": { "path": "b.rs", "encoding": "utf-8" } } },
                    { "functionCall": { "id": huge_id, "name": "list_dir", "args": { "dir": "src", "recursive": true } } }
                ]
            },
            {
                "role": "user",
                "parts": [
                    { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 12 } } },
                    { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 34 } } },
                    { "functionResponse": { "id": huge_id, "name": "list_dir", "response": { "entries": ["lib.rs"] } } }
                ]
            }
        ]);
        let req_t2 = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            json!({
                "systemInstruction": sys,
                "contents": turn2_contents,
                "tools": tools_canonical,
                "generationConfig": gen_cfg
            })
            .to_string()
            .as_bytes(),
            true,
        )
        .unwrap();

        let turn3_contents = json!([
            { "role": "user", "parts": [{ "text": "Inspect repo" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "thinking turn 1", "thought": true, "thoughtSignature": "sig-a" },
                    { "functionCall": { "name": "read_file", "args": { "path": "a.rs", "encoding": "utf-8" } } },
                    { "functionCall": { "name": "read_file", "args": { "path": "b.rs", "encoding": "utf-8" } } },
                    { "functionCall": { "id": huge_id, "name": "list_dir", "args": { "dir": "src", "recursive": true } } }
                ]
            },
            {
                "role": "user",
                "parts": [
                    { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 12 } } },
                    { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 34 } } },
                    { "functionResponse": { "id": huge_id, "name": "list_dir", "response": { "entries": ["lib.rs"] } } }
                ]
            },
            {
                "role": "model",
                "parts": [
                    { "text": "thinking turn 2", "thought": true },
                    { "text": "Found lib.rs" }
                ]
            },
            { "role": "user", "parts": [{ "text": "Now inspect Cargo.toml" }] }
        ]);
        let req_t3 = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            json!({
                "systemInstruction": sys,
                "contents": turn3_contents,
                "tools": tools_canonical,
                "generationConfig": gen_cfg
            })
            .to_string()
            .as_bytes(),
            true,
        )
        .unwrap();

        // Shuffled JSON object key order in parameters & args must produce identical bytes.
        let turn2_shuffled_contents = serde_json::from_str::<Value>(
            &turn2_contents
                .to_string()
                .replace(
                    r#""args":{"path":"a.rs","encoding":"utf-8"}"#,
                    r#""args":{"encoding":"utf-8","path":"a.rs"}"#,
                )
                .replace(
                    r#""args":{"dir":"src","recursive":true}"#,
                    r#""args":{"recursive":true,"dir":"src"}"#,
                ),
        )
        .unwrap();
        let req_t2_shuffled = translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            json!({
                "generationConfig": gen_cfg,
                "tools": tools_shuffled,
                "contents": turn2_shuffled_contents,
                "systemInstruction": sys
            })
            .to_string()
            .as_bytes(),
            true,
        )
        .unwrap();

        assert_eq!(
            serde_json::to_vec(&req_t2).unwrap(),
            serde_json::to_vec(&req_t2_shuffled).unwrap(),
            "Shuffled JSON object keys must serialize to identical /api/chat bytes"
        );

        // Constant scalar & tools fields across Turn 1 -> Turn 2 -> Turn 3.
        for field in ["model", "stream", "think", "options", "tools"] {
            assert_eq!(
                serde_json::to_vec(&req_t1[field]).unwrap(),
                serde_json::to_vec(&req_t2[field]).unwrap(),
                "{field} changed between Turn 1 and Turn 2"
            );
            assert_eq!(
                serde_json::to_vec(&req_t2[field]).unwrap(),
                serde_json::to_vec(&req_t3[field]).unwrap(),
                "{field} changed between Turn 2 and Turn 3"
            );
        }

        // Byte-for-byte prefix equality on serialized messages[..N].
        let msgs_t1 = req_t1["messages"].as_array().unwrap();
        let msgs_t2 = req_t2["messages"].as_array().unwrap();
        let msgs_t3 = req_t3["messages"].as_array().unwrap();
        assert_eq!(msgs_t1.len(), 2);
        assert_eq!(msgs_t2.len(), 6);
        assert_eq!(msgs_t3.len(), 8);

        assert_eq!(
            serde_json::to_vec(msgs_t1).unwrap(),
            serde_json::to_vec(&msgs_t2[..msgs_t1.len()]).unwrap(),
            "Turn 2 message prefix must match Turn 1 byte-for-byte"
        );
        assert_eq!(
            serde_json::to_vec(msgs_t2).unwrap(),
            serde_json::to_vec(&msgs_t3[..msgs_t2.len()]).unwrap(),
            "Turn 3 message prefix must match Turn 2 byte-for-byte"
        );

        // Stable tool_calls[].id and tool_call_id across Turn 2 and Turn 3.
        assert_eq!(msgs_t2[2]["tool_calls"], msgs_t3[2]["tool_calls"]);
        for idx in 3..=5 {
            assert_eq!(msgs_t2[idx]["tool_call_id"], msgs_t3[idx]["tool_call_id"]);
        }
    }

    #[test]
    fn translate_gemini_to_ollama_request_with_effort_overrides_think_without_thinking_config() {
        let plain_body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
        let high_cfg_body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH"}}}"#;

        // Bool-thinking model (`gemma4:31b`): On -> true, Off -> false even when thinkingConfig omitted or set to HIGH.
        let gemma_on = translate_gemini_to_ollama_request_with_effort(
            "gemma4:31b",
            plain_body,
            true,
            Some(RoutingEffort::On),
        )
        .unwrap();
        assert_eq!(gemma_on["think"], json!(true));

        let gemma_off = translate_gemini_to_ollama_request_with_effort(
            "gemma4:31b",
            high_cfg_body,
            false,
            Some(RoutingEffort::Off),
        )
        .unwrap();
        assert_eq!(gemma_off["think"], json!(false));

        // Levels-thinking model (`kimi-k3.1-pro`): On -> default ("max"), XHigh -> "max", Off -> false.
        let kimi_on = translate_gemini_to_ollama_request_with_effort(
            "kimi-k3.1-pro",
            plain_body,
            true,
            Some(RoutingEffort::On),
        )
        .unwrap();
        assert_eq!(kimi_on["think"], json!("max"));

        let kimi_med = translate_gemini_to_ollama_request_with_effort(
            "kimi-k3.1-pro",
            plain_body,
            true,
            Some(RoutingEffort::Medium),
        )
        .unwrap();
        assert_eq!(kimi_med["think"], json!("medium"));

        let kimi_xhigh = translate_gemini_to_ollama_request_with_effort(
            "kimi-k3.1-pro",
            plain_body,
            true,
            Some(RoutingEffort::XHigh),
        )
        .unwrap();
        assert_eq!(kimi_xhigh["think"], json!("max"));

        let kimi_off = translate_gemini_to_ollama_request_with_effort(
            "kimi-k3.1-pro",
            high_cfg_body,
            true,
            Some(RoutingEffort::Off),
        )
        .unwrap();
        assert_eq!(kimi_off["think"], json!(false));

        // `glm-5.3` (`allow_disable: false`) omits `think` on `Off` rather than sending `false`.
        let glm_off = translate_gemini_to_ollama_request_with_effort(
            "glm-5.3",
            plain_body,
            true,
            Some(RoutingEffort::Off),
        )
        .unwrap();
        assert!(glm_off.get("think").is_none());

        // `minimax-m3.1-flash` (`OllamaThinkingSupport::None`) omits `think` on any effort.
        let none_high = translate_gemini_to_ollama_request_with_effort(
            "minimax-m3.1-flash",
            plain_body,
            true,
            Some(RoutingEffort::High),
        )
        .unwrap();
        assert!(none_high.get("think").is_none());
    }
}
