use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use serde_json::{Map, Value, json};

use super::dialect::{AnthropicMessagesDialect, ResolvedMessagesModel};
use super::reasoning::{
    MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES, MAX_ANTHROPIC_THINKING_BLOCKS,
    decode_anthropic_thinking_signature,
};
use super::request_params::{
    apply_max_tokens_and_budget, apply_sampling_params, apply_system_and_cache_control,
    apply_thinking_tool_choice_guard, apply_trailing_tool_chain_guard, clamp_anthropic_tool_choice,
    parse_thinking_intent, resolve_initial_tool_choice, resolve_thinking_state, translate_tools,
    write_thinking_fields,
};
use crate::ProviderError;
use crate::translate_common::{extract_developer_instructions, extract_tool_config, fnv1a_64};

const MAX_ANTHROPIC_ID_LEN: usize = 64;

/// Maximum per-part base64 string length for inline images (~7.5 MiB decoded).
const MAX_INLINE_IMAGE_BASE64_BYTES: usize = 10 * 1024 * 1024;
/// Maximum per-part base64 string length for inline PDF documents (~33.75 MiB decoded).
const MAX_INLINE_PDF_BASE64_BYTES: usize = 45 * 1024 * 1024;
/// Maximum aggregate base64 byte length across all inline parts in one request.
const MAX_TOTAL_INLINE_BASE64_BYTES: usize = 48 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MsgRole {
    User,
    Assistant,
}

#[derive(Debug, Clone)]
struct AnthropicMsg {
    role: MsgRole,
    blocks: Vec<Value>,
}

/// Call-ID correlator enforcing Anthropic's `^[a-zA-Z0-9_-]{1,64}$` constraint.
struct AnthropicCallIdCorrelator {
    pending_by_name: HashMap<String, VecDeque<String>>,
    explicit_id_map: HashMap<String, String>,
    used_ids: HashSet<String>,
    fallback_seq: u64,
}

impl AnthropicCallIdCorrelator {
    fn new() -> Self {
        Self {
            pending_by_name: HashMap::new(),
            explicit_id_map: HashMap::new(),
            used_ids: HashSet::new(),
            fallback_seq: 0,
        }
    }

    fn clear_pending(&mut self) {
        self.pending_by_name.clear();
    }

    fn normalize_explicit_id(&mut self, raw: &str) -> String {
        if let Some(mapped) = self.explicit_id_map.get(raw) {
            return mapped.clone();
        }
        let candidate = if is_valid_anthropic_identifier(raw) {
            raw.to_string()
        } else {
            format!("toolu_h{:016x}", fnv1a_64(raw.as_bytes()))
        };
        self.explicit_id_map
            .insert(raw.to_string(), candidate.clone());
        candidate
    }

    fn allocate_synthetic_id(&mut self, prefix: &str, turn_idx: usize, part_idx: usize) -> String {
        let base = format!("{prefix}_{turn_idx}_{part_idx}");
        if base.len() <= MAX_ANTHROPIC_ID_LEN && self.used_ids.insert(base.clone()) {
            return base;
        }
        loop {
            self.fallback_seq = self.fallback_seq.wrapping_add(1);
            let candidate = format!("{prefix}_{}_{}", self.fallback_seq, part_idx);
            let bounded = if candidate.len() <= MAX_ANTHROPIC_ID_LEN {
                candidate
            } else {
                format!("toolu_s{:016x}", fnv1a_64(candidate.as_bytes()))
            };
            if self.used_ids.insert(bounded.clone()) {
                return bounded;
            }
        }
    }

    fn register_call(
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
            None => self.allocate_synthetic_id("toolu", turn_idx, part_idx),
        };
        self.pending_by_name
            .entry(name.to_string())
            .or_default()
            .push_back(call_id.clone());
        call_id
    }

    fn resolve_response(&mut self, explicit_id: Option<&str>, name: &str) -> Option<String> {
        if let Some(raw) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
            let id = self.normalize_explicit_id(raw);
            if let Some(queue) = self.pending_by_name.get_mut(name)
                && let Some(pos) = queue.iter().position(|queued| queued == &id)
            {
                queue.remove(pos);
            }
            return Some(id);
        }
        if let Some(queue) = self.pending_by_name.get_mut(name)
            && let Some(call_id) = queue.pop_front()
        {
            return Some(call_id);
        }
        None
    }
}

pub(super) fn is_valid_anthropic_identifier(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_ANTHROPIC_ID_LEN
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Translates an inbound Gemini GenerateContent JSON payload into an Anthropic Messages API
/// `/v1/messages` request body using the deterministic 6-step pipeline.
pub fn translate_gemini_to_messages_request<D: AnthropicMessagesDialect>(
    dialect: &D,
    resolved: &ResolvedMessagesModel,
    gemini_body: &[u8],
    is_streaming: bool,
) -> Result<Value, ProviderError> {
    let parsed: Value = serde_json::from_slice(gemini_body).map_err(|_| {
        ProviderError::InvalidRequest("request body must be valid JSON".to_string())
    })?;
    let root = parsed.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("request body must be a JSON object".to_string())
    })?;

    let mut out = Map::new();
    out.insert(
        "model".to_string(),
        Value::String(resolved.upstream_model.clone()),
    );
    out.insert("stream".to_string(), Value::Bool(is_streaming));

    // Step 1: system, messages[], roles, inlineData, and tool_use <-> tool_result correlation.
    let (system_text, mut messages) = translate_system_and_messages(dialect, resolved, root)?;

    // Step 2: ThinkingIntent & deterministic thinking / output_config matrix.
    let gen_cfg = root
        .get("generationConfig")
        .or_else(|| root.get("generation_config"))
        .and_then(Value::as_object);
    let intent = parse_thinking_intent(resolved.effort_override, gen_cfg);
    let mut thinking_state = resolve_thinking_state(&resolved.caps, intent);

    // Step 3: tools, clamp_anthropic_tool_choice, thinking x forced tool_choice, trailing tool chain.
    let (tool_choice_mode, allowed_function_names) = extract_tool_config(root);
    let tools = translate_tools(root, allowed_function_names.as_ref())?;
    if !tools.is_empty() {
        let emitted_names: Vec<String> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        out.insert("tools".to_string(), Value::Array(tools));
        if let Some(choice) = resolve_initial_tool_choice(
            tool_choice_mode,
            allowed_function_names.as_ref(),
            &emitted_names,
        ) {
            out.insert("tool_choice".to_string(), choice);
        }
    }

    // Serialize messages temporarily into `out` so tool-history checks and clamping operate uniformly.
    let serialized_messages: Vec<Value> = messages
        .drain(..)
        .map(|m| {
            json!({
                "role": match m.role {
                    MsgRole::User => "user",
                    MsgRole::Assistant => "assistant",
                },
                "content": m.blocks,
            })
        })
        .collect();
    out.insert("messages".to_string(), Value::Array(serialized_messages));

    clamp_anthropic_tool_choice(&mut out, resolved.caps.tool_choices.as_deref());

    // Step 4 preview: drop Enabled thinking that cannot fit MIN_THINKING_BUDGET_TOKENS BEFORE
    // running the thinking x tool_choice guard so forced tool_choice is never stranded for nothing.
    let requested_max_tokens = gen_cfg
        .and_then(|cfg| {
            cfg.get("maxOutputTokens")
                .or_else(|| cfg.get("max_output_tokens"))
        })
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    super::request_params::drop_unfit_enabled_thinking(
        &resolved.caps,
        requested_max_tokens,
        &mut thinking_state,
    );

    apply_trailing_tool_chain_guard(&resolved.caps, &mut thinking_state, &out);
    apply_thinking_tool_choice_guard(&resolved.caps, &mut thinking_state, &mut out);

    // Step 4: Panic-free max_tokens & budget_tokens.
    let max_tokens =
        apply_max_tokens_and_budget(&resolved.caps, requested_max_tokens, &mut thinking_state);
    out.insert("max_tokens".to_string(), Value::from(max_tokens));

    write_thinking_fields(&thinking_state, &mut out);

    // Step 5: Sampling params (omitted when thinking is active) & stop_sequences.
    apply_sampling_params(&resolved.caps, gen_cfg, &thinking_state, &mut out);

    // Step 6: Prompt caching (cache_control) strictly AFTER clamping.
    apply_system_and_cache_control(&resolved.caps, system_text.as_deref(), &mut out);

    dialect.customize_request_body(&mut out, resolved);
    dialect.customize_request_from_gemini(&mut out, resolved, root);

    Ok(Value::Object(out))
}

fn translate_system_and_messages<D: AnthropicMessagesDialect>(
    dialect: &D,
    resolved: &ResolvedMessagesModel,
    root: &Map<String, Value>,
) -> Result<(Option<String>, Vec<AnthropicMsg>), ProviderError> {
    let mut system_segments: Vec<String> = Vec::new();
    if let Some(dev_text) = extract_developer_instructions(root) {
        system_segments.push(dev_text);
    }

    let contents = match root.get("contents") {
        Some(Value::Array(arr)) => arr.as_slice(),
        Some(_) => {
            return Err(ProviderError::InvalidRequest(
                "'contents' must be a JSON array".to_string(),
            ));
        }
        None => &[],
    };

    let mut raw_messages: Vec<AnthropicMsg> = Vec::new();
    let mut correlator = AnthropicCallIdCorrelator::new();
    let mut total_inline_bytes: usize = 0;
    let sig_prefix = dialect.thought_signature_prefix();
    let provider_display = dialect.provider_display_name();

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
            "system" | "developer" => {
                for part in parts {
                    let Some(part_obj) = part.as_object() else {
                        return Err(ProviderError::InvalidRequest(
                            "each part in 'contents' must be a JSON object".to_string(),
                        ));
                    };
                    if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    reject_file_data(part_obj, provider_display)?;
                    if part_obj.contains_key("inlineData") || part_obj.contains_key("inline_data") {
                        return Err(ProviderError::InvalidRequest(
                            "inlineData is only supported in user turns".to_string(),
                        ));
                    }
                    if let Some(text) = part_obj.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        system_segments.push(text.to_string());
                    }
                }
            }
            "model" | "assistant" => {
                if raw_messages.last().is_some_and(|m| m.role == MsgRole::User) {
                    correlator.clear_pending();
                }
                let mut lifted_user_since_assistant = false;
                let mut blocks: Vec<Value> = Vec::new();
                for (part_idx, part) in parts.iter().enumerate() {
                    let Some(part_obj) = part.as_object() else {
                        return Err(ProviderError::InvalidRequest(
                            "each part in 'contents' must be a JSON object".to_string(),
                        ));
                    };

                    if let Some(sig) = part_obj
                        .get("thoughtSignature")
                        .or_else(|| part_obj.get("thought_signature"))
                        .and_then(Value::as_str)
                        && let Some(decoded) = decode_anthropic_thinking_signature(sig_prefix, sig)
                    {
                        if lifted_user_since_assistant {
                            correlator.clear_pending();
                            lifted_user_since_assistant = false;
                        }
                        for item in decoded {
                            blocks.push(item.to_json_value());
                        }
                    }

                    if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }

                    reject_file_data(part_obj, provider_display)?;
                    if part_obj.contains_key("inlineData") || part_obj.contains_key("inline_data") {
                        return Err(ProviderError::InvalidRequest(
                            "inlineData is only supported in user turns".to_string(),
                        ));
                    }

                    if let Some(text) = part_obj.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        if lifted_user_since_assistant {
                            correlator.clear_pending();
                            lifted_user_since_assistant = false;
                        }
                        blocks.push(json!({ "type": "text", "text": text }));
                    }

                    if let Some(func_call) = part_obj
                        .get("functionCall")
                        .or_else(|| part_obj.get("function_call"))
                    {
                        if lifted_user_since_assistant {
                            correlator.clear_pending();
                            lifted_user_since_assistant = false;
                        }
                        blocks.push(translate_function_call_part(
                            func_call,
                            turn_idx,
                            part_idx,
                            &mut correlator,
                        )?);
                    }

                    if let Some(func_resp) = part_obj
                        .get("functionResponse")
                        .or_else(|| part_obj.get("function_response"))
                    {
                        if !blocks.is_empty() {
                            raw_messages.push(AnthropicMsg {
                                role: MsgRole::Assistant,
                                blocks: std::mem::take(&mut blocks),
                            });
                        }
                        if let Some(result_block) =
                            translate_function_response_part(func_resp, &mut correlator)?
                        {
                            raw_messages.push(AnthropicMsg {
                                role: MsgRole::User,
                                blocks: vec![result_block],
                            });
                            lifted_user_since_assistant = true;
                        }
                    }
                }
                if !blocks.is_empty() {
                    raw_messages.push(AnthropicMsg {
                        role: MsgRole::Assistant,
                        blocks,
                    });
                }
            }
            _ => {
                let allow_inline_data = role == "user";
                let mut blocks: Vec<Value> = Vec::new();
                for part in parts {
                    let Some(part_obj) = part.as_object() else {
                        return Err(ProviderError::InvalidRequest(
                            "each part in 'contents' must be a JSON object".to_string(),
                        ));
                    };
                    if part_obj.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    reject_file_data(part_obj, provider_display)?;
                    if let Some(inline_data) = part_obj
                        .get("inlineData")
                        .or_else(|| part_obj.get("inline_data"))
                    {
                        if !allow_inline_data {
                            return Err(ProviderError::InvalidRequest(
                                "inlineData is only supported in user turns".to_string(),
                            ));
                        }
                        blocks.push(translate_inline_data_part(
                            inline_data,
                            resolved.caps.supports_pdf,
                            provider_display,
                            &mut total_inline_bytes,
                        )?);
                    }
                    if part_obj.contains_key("functionCall")
                        || part_obj.contains_key("function_call")
                    {
                        return Err(ProviderError::InvalidRequest(
                            "functionCall parts are only allowed in model turns".to_string(),
                        ));
                    }
                    if let Some(text) = part_obj.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        blocks.push(json!({ "type": "text", "text": text }));
                    }
                    if let Some(func_resp) = part_obj
                        .get("functionResponse")
                        .or_else(|| part_obj.get("function_response"))
                        && let Some(result_block) =
                            translate_function_response_part(func_resp, &mut correlator)?
                    {
                        blocks.push(result_block);
                    }
                }
                if !blocks.is_empty() {
                    raw_messages.push(AnthropicMsg {
                        role: MsgRole::User,
                        blocks,
                    });
                }
            }
        }
    }

    let mut merged = merge_and_partition(raw_messages);
    correlate_tool_use_and_results(&mut merged);
    merged = merge_and_partition(merged);

    if merged.is_empty() || merged[0].role != MsgRole::User {
        return Err(ProviderError::InvalidRequest(
            "Anthropic Messages request requires at least one user message first".to_string(),
        ));
    }

    let system_text = if system_segments.is_empty() {
        None
    } else {
        let joined = system_segments.join("\n\n");
        if joined.trim().is_empty() {
            None
        } else {
            Some(joined)
        }
    };

    Ok((system_text, merged))
}

fn reject_file_data(
    part_obj: &Map<String, Value>,
    provider_display: &str,
) -> Result<(), ProviderError> {
    if part_obj.contains_key("fileData") || part_obj.contains_key("file_data") {
        return Err(ProviderError::InvalidRequest(format!(
            "fileData parts are not supported by {provider_display}"
        )));
    }
    Ok(())
}

fn translate_inline_data_part(
    inline_data: &Value,
    supports_pdf: bool,
    provider_display: &str,
    total_inline_bytes: &mut usize,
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

    let (block_type, per_part_limit) = match lower_mime.as_str() {
        "image/png" | "image/jpeg" | "image/webp" | "image/gif" => {
            ("image", MAX_INLINE_IMAGE_BASE64_BYTES)
        }
        "application/pdf" if supports_pdf => ("document", MAX_INLINE_PDF_BASE64_BYTES),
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
                "unsupported inlineData MIME type for {provider_display}: {detail}"
            )));
        }
    };

    let data = obj
        .get("data")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ProviderError::InvalidRequest("inlineData part is missing base64 data".to_string())
        })?;

    // Check size bounds BEFORE decoding or cloning.
    if data.len() > per_part_limit {
        return Err(ProviderError::InvalidRequest(format!(
            "inlineData {block_type} exceeds maximum size limit"
        )));
    }
    if total_inline_bytes.saturating_add(data.len()) > MAX_TOTAL_INLINE_BASE64_BYTES {
        return Err(ProviderError::InvalidRequest(
            "total inlineData payload exceeds maximum size limit".to_string(),
        ));
    }

    // Validate base64 and pad STANDARD_NO_PAD inputs with '=' before cloning into the outbound JSON payload.
    let emitted_data: Cow<'_, str> = if STANDARD.decode(data).is_ok() {
        Cow::Borrowed(data)
    } else if STANDARD_NO_PAD.decode(data).is_ok() {
        let pad = (4 - (data.len() % 4)) % 4;
        let mut padded = String::with_capacity(data.len() + pad);
        padded.push_str(data);
        for _ in 0..pad {
            padded.push('=');
        }
        Cow::Owned(padded)
    } else {
        return Err(ProviderError::InvalidRequest(
            "inlineData part contains invalid base64 data".to_string(),
        ));
    };

    if emitted_data.len() > per_part_limit {
        return Err(ProviderError::InvalidRequest(format!(
            "inlineData {block_type} exceeds maximum size limit"
        )));
    }
    let next_total = total_inline_bytes.saturating_add(emitted_data.len());
    if next_total > MAX_TOTAL_INLINE_BASE64_BYTES {
        return Err(ProviderError::InvalidRequest(
            "total inlineData payload exceeds maximum size limit".to_string(),
        ));
    }

    *total_inline_bytes = next_total;

    Ok(json!({
        "type": block_type,
        "source": {
            "type": "base64",
            "media_type": lower_mime,
            "data": emitted_data,
        }
    }))
}

fn translate_function_call_part(
    func_call: &Value,
    turn_idx: usize,
    part_idx: usize,
    correlator: &mut AnthropicCallIdCorrelator,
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
    if !is_valid_anthropic_identifier(name) {
        return Err(ProviderError::InvalidRequest(
            "functionCall name must match ^[a-zA-Z0-9_-]{1,64}$".to_string(),
        ));
    }
    let explicit_id = obj.get("id").and_then(Value::as_str);
    let call_id = correlator.register_call(explicit_id, name, turn_idx, part_idx);

    let input = match obj.get("args") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(val @ Value::Object(_)) => val.clone(),
        Some(_) => {
            return Err(ProviderError::InvalidRequest(
                "functionCall args must be a JSON object".to_string(),
            ));
        }
    };

    Ok(json!({
        "type": "tool_use",
        "id": call_id,
        "name": name,
        "input": input,
    }))
}

fn translate_function_response_part(
    func_resp: &Value,
    correlator: &mut AnthropicCallIdCorrelator,
) -> Result<Option<Value>, ProviderError> {
    let obj = func_resp.as_object().ok_or_else(|| {
        ProviderError::InvalidRequest("functionResponse part must be a JSON object".to_string())
    })?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let explicit_id = obj.get("id").and_then(Value::as_str);

    let Some(call_id) = correlator.resolve_response(explicit_id, name) else {
        // Orphan functionResponse without a matching call is dropped (never emit call_unmatched_*).
        return Ok(None);
    };

    let content = match obj.get("response") {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(val) => serde_json::to_string(val).map_err(|_| {
            ProviderError::InvalidRequest(
                "functionResponse payload could not be serialized".to_string(),
            )
        })?,
    };

    Ok(Some(json!({
        "type": "tool_result",
        "tool_use_id": call_id,
        "content": content,
    })))
}

pub(super) fn block_type_str(block: &Value) -> &str {
    block.get("type").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn is_thinking_block(block: &Value) -> bool {
    matches!(block_type_str(block), "thinking" | "redacted_thinking")
}

fn partition_assistant_blocks(blocks: Vec<Value>) -> Vec<Value> {
    let mut thinking = Vec::new();
    let mut text = Vec::new();
    let mut tool_use = Vec::new();
    let mut seen_thinking_keys: HashSet<u64> = HashSet::new();
    let mut replayed_bytes: usize = 0;

    for block in blocks {
        match block_type_str(&block) {
            "thinking" | "redacted_thinking" => {
                if thinking.len() >= MAX_ANTHROPIC_THINKING_BLOCKS {
                    continue;
                }
                let serialized = serde_json::to_vec(&block).unwrap_or_default();
                let key = fnv1a_64(&serialized);
                if !seen_thinking_keys.insert(key) {
                    continue;
                }
                if replayed_bytes.saturating_add(serialized.len())
                    > MAX_ANTHROPIC_REASONING_SIGNATURE_BYTES
                {
                    continue;
                }
                replayed_bytes = replayed_bytes.saturating_add(serialized.len());
                thinking.push(block);
            }
            "tool_use" => tool_use.push(block),
            _ => text.push(block),
        }
    }

    thinking.extend(text);
    thinking.extend(tool_use);
    thinking
}

fn partition_user_blocks(blocks: Vec<Value>) -> Vec<Value> {
    let mut tool_results = Vec::new();
    let mut others = Vec::new();
    for block in blocks {
        if block_type_str(&block) == "tool_result" {
            tool_results.push(block);
        } else {
            others.push(block);
        }
    }
    tool_results.extend(others);
    tool_results
}

fn merge_and_partition(raw: Vec<AnthropicMsg>) -> Vec<AnthropicMsg> {
    let mut merged: Vec<AnthropicMsg> = Vec::with_capacity(raw.len());
    for msg in raw {
        if msg.blocks.is_empty() {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && last.role == msg.role
        {
            last.blocks.extend(msg.blocks);
        } else {
            merged.push(msg);
        }
    }
    for msg in &mut merged {
        let taken = std::mem::take(&mut msg.blocks);
        msg.blocks = match msg.role {
            MsgRole::Assistant => partition_assistant_blocks(taken),
            MsgRole::User => partition_user_blocks(taken),
        };
    }
    merged.retain(|m| !m.blocks.is_empty());
    merged
}

fn correlate_tool_use_and_results(messages: &mut Vec<AnthropicMsg>) {
    // Pass 1: Drop orphan and duplicate `tool_result`s in User turns.
    for idx in 0..messages.len() {
        if messages[idx].role != MsgRole::User {
            continue;
        }
        let expected_ids: HashSet<String> =
            if idx > 0 && messages[idx - 1].role == MsgRole::Assistant {
                messages[idx - 1]
                    .blocks
                    .iter()
                    .filter(|b| block_type_str(b) == "tool_use")
                    .filter_map(|b| b.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect()
            } else {
                HashSet::new()
            };

        let mut seen_result_ids: HashSet<String> = HashSet::new();
        messages[idx].blocks.retain(|block| {
            if block_type_str(block) != "tool_result" {
                return true;
            }
            let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                return false;
            };
            expected_ids.contains(id) && seen_result_ids.insert(id.to_string())
        });
    }

    // Re-merge any adjacent Assistant messages exposed by dropping orphan-only User messages.
    *messages = merge_and_partition(std::mem::take(messages));

    // Pass 2: Ensure every Assistant `tool_use` has a matching `tool_result` in the next User turn.
    let mut out: Vec<AnthropicMsg> = Vec::with_capacity(messages.len());
    let mut iter = std::mem::take(messages).into_iter().peekable();
    while let Some(msg) = iter.next() {
        if msg.role != MsgRole::Assistant {
            out.push(msg);
            continue;
        }
        let mut seen_expected: HashSet<String> = HashSet::new();
        let expected_ids: Vec<String> = msg
            .blocks
            .iter()
            .filter(|b| block_type_str(b) == "tool_use")
            .filter_map(|b| b.get("id").and_then(Value::as_str))
            .filter(|id| seen_expected.insert((*id).to_string()))
            .map(str::to_string)
            .collect();
        out.push(msg);
        if expected_ids.is_empty() {
            continue;
        }

        let synthetic_for = |id: String| {
            json!({
                "type": "tool_result",
                "tool_use_id": id,
                "content": "Tool call did not return a result.",
                "is_error": true,
            })
        };

        match iter.peek_mut() {
            Some(next_msg) if next_msg.role == MsgRole::User => {
                let present: HashSet<String> = next_msg
                    .blocks
                    .iter()
                    .filter(|b| block_type_str(b) == "tool_result")
                    .filter_map(|b| {
                        b.get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .collect();
                let missing: Vec<Value> = expected_ids
                    .into_iter()
                    .filter(|id| !present.contains(id))
                    .map(synthetic_for)
                    .collect();
                if !missing.is_empty() {
                    let mut combined = std::mem::take(&mut next_msg.blocks);
                    combined.extend(missing);
                    next_msg.blocks = partition_user_blocks(combined);
                }
            }
            _ => {
                let synthetic_blocks: Vec<Value> =
                    expected_ids.into_iter().map(synthetic_for).collect();
                out.push(AnthropicMsg {
                    role: MsgRole::User,
                    blocks: synthetic_blocks,
                });
            }
        }
    }
    *messages = out;
}
