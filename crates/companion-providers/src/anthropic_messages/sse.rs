use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::Stream;
use serde_json::{Map, Value, json};

use super::adapter::sanitize_messages_reqwest_error;
use super::dialect::{AnthropicMessagesDialect, AnthropicTranslatorConfig};
use super::reasoning::{
    AnthropicThinkingAccumulator, AnthropicThinkingBlock, MAX_RAW_ACCUMULATED_BYTES,
};
use super::request::is_valid_anthropic_identifier;
use super::response::{
    AnthropicUsageAcc, MAX_TOOL_CALL_ID_BYTES, MAX_TOOL_CALL_NAME_BYTES,
    extract_safe_messages_error_fields_from_value, map_messages_stop_reason,
    sanitize_messages_error_json_with_messages, synthesize_messages_response_id,
};
use crate::tool_args::ToolSchemas;
pub use crate::translate_common::{
    DEFAULT_MAX_SSE_EVENT_BYTES as DEFAULT_MAX_MESSAGES_SSE_EVENT_BYTES,
    DEFAULT_MAX_TOOL_CALL_ARGS_BYTES, DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES,
    MAX_CONCURRENT_TOOL_CALLS,
};
use crate::translate_common::{format_gemini_sse_frame, trim_ascii_whitespace};
use crate::{ExtraUsageSlot, ProviderError};

const RETAIN_BUFFER_CAPACITY_LIMIT: usize = 64 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

#[derive(Debug)]
struct PendingToolUse {
    id: String,
    name: String,
    initial_input: Option<Value>,
    initial_input_bytes: usize,
    partial_json: String,
}

#[derive(Debug)]
enum ActiveBlock {
    Text,
    Thinking { thinking: String, signature: String },
    RedactedThinking { data: String },
    ToolUse(PendingToolUse),
}

/// Result wrapper returned by [`AnthropicSseTranslator::push_chunk_stream`] and
/// [`AnthropicSseTranslator::finish_stream`].
#[derive(Debug)]
pub struct AnthropicStreamTranslation {
    pub chunks: Vec<Value>,
}

/// Bounded incremental SSE translator (`Anthropic Messages SSE -> Gemini SSE`).
pub struct AnthropicSseTranslator {
    config: AnthropicTranslatorConfig,
    response_id: String,
    response_id_locked: bool,
    max_event_bytes: usize,
    max_tool_args_bytes: usize,
    max_total_tool_args_bytes: usize,
    line_buf: Vec<u8>,
    event_data: Vec<u8>,
    current_event_type: Option<String>,
    has_data_field: bool,
    pending_cr: bool,
    first_line_seen: bool,
    comment_line_discarded: bool,
    active_blocks: BTreeMap<u64, ActiveBlock>,
    in_flight_thinking_bytes: usize,
    total_tool_args_bytes: usize,
    synthetic_call_seq: u64,
    thinking_acc: AnthropicThinkingAccumulator,
    usage_acc: AnthropicUsageAcc,
    finish_reason: Option<&'static str>,
    saw_message_stop: bool,
    tool_schemas: Option<Arc<ToolSchemas>>,
    extra_usage: Option<Arc<ExtraUsageSlot>>,
}

impl AnthropicSseTranslator {
    pub fn from_dialect<D: AnthropicMessagesDialect>(dialect: &D) -> Self {
        Self::with_config(dialect.translator_config())
    }

    pub fn with_config(config: AnthropicTranslatorConfig) -> Self {
        Self::with_config_and_limits(
            config,
            DEFAULT_MAX_MESSAGES_SSE_EVENT_BYTES,
            DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
        )
    }

    pub fn with_config_and_limits(
        config: AnthropicTranslatorConfig,
        max_event_bytes: usize,
        max_tool_args_bytes: usize,
    ) -> Self {
        let total_cap = max_tool_args_bytes
            .saturating_mul(2)
            .min(DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES)
            .max(max_tool_args_bytes);
        let response_id = synthesize_messages_response_id(config.synthetic_response_id_prefix);
        Self {
            config,
            response_id,
            response_id_locked: false,
            max_event_bytes,
            max_tool_args_bytes,
            max_total_tool_args_bytes: total_cap,
            line_buf: Vec::new(),
            event_data: Vec::new(),
            current_event_type: None,
            has_data_field: false,
            pending_cr: false,
            first_line_seen: false,
            comment_line_discarded: false,
            active_blocks: BTreeMap::new(),
            in_flight_thinking_bytes: 0,
            total_tool_args_bytes: 0,
            synthetic_call_seq: 0,
            thinking_acc: AnthropicThinkingAccumulator::new(),
            usage_acc: AnthropicUsageAcc::default(),
            finish_reason: None,
            saw_message_stop: false,
            tool_schemas: None,
            extra_usage: None,
        }
    }

    /// Attaches declared tool schemas so stringified nested tool arguments are repaired before
    /// emitting Gemini `functionCall` parts.
    pub fn with_tool_schemas(mut self, tool_schemas: Arc<ToolSchemas>) -> Self {
        self.tool_schemas = (!tool_schemas.is_empty()).then_some(tool_schemas);
        self
    }

    /// Attaches an [`ExtraUsageSlot`] populated with `cache_creation_input_tokens` before stream
    /// completion.
    pub fn with_extra_usage(mut self, extra_usage: Arc<ExtraUsageSlot>) -> Self {
        self.extra_usage = Some(extra_usage);
        self
    }

    /// Formats a translated Gemini chunk JSON value into a wire SSE frame (`data: <json>\n\n`).
    pub fn format_gemini_sse_frame(chunk: &Value) -> Result<Bytes, ProviderError> {
        format_gemini_sse_frame(chunk)
    }

    /// Returns the active response ID (upstream-sanitized or synthesized).
    pub fn response_id(&self) -> &str {
        &self.response_id
    }

    /// Feeds raw bytes from the upstream Anthropic Messages SSE stream and returns translated Gemini
    /// chunks completed by this slice.
    pub fn push_chunk(&mut self, mut chunk: &[u8]) -> Result<Vec<Value>, ProviderError> {
        let mut out = Vec::new();
        while !chunk.is_empty() {
            if self.pending_cr {
                self.pending_cr = false;
                if chunk[0] == b'\n' {
                    chunk = &chunk[1..];
                    continue;
                }
            }

            match chunk.iter().position(|&b| b == b'\n' || b == b'\r') {
                Some(delim_idx) => {
                    let segment = &chunk[..delim_idx];
                    let delim = chunk[delim_idx];
                    self.append_line_bytes(segment)?;
                    if delim == b'\r' {
                        self.pending_cr = true;
                    }
                    self.finish_line(&mut out)?;
                    chunk = &chunk[delim_idx + 1..];
                }
                None => {
                    self.append_line_bytes(chunk)?;
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn push_chunk_stream(
        &mut self,
        chunk: &[u8],
    ) -> Result<AnthropicStreamTranslation, ProviderError> {
        let chunks = self.push_chunk(chunk)?;
        Ok(AnthropicStreamTranslation { chunks })
    }

    /// Flushes any trailing line/event at EOF and fails with `ProviderError::Upstream` if the
    /// stream ended before `message_stop`.
    pub fn finish(&mut self) -> Result<Vec<Value>, ProviderError> {
        let mut out = Vec::new();
        self.pending_cr = false;
        if self.comment_line_discarded {
            self.first_line_seen = true;
            self.comment_line_discarded = false;
        } else if !self.line_buf.is_empty() {
            let line = std::mem::take(&mut self.line_buf);
            self.process_line(&line, &mut out)?;
        }
        self.flush_event(&mut out)?;
        if !self.saw_message_stop {
            return Err(ProviderError::Upstream(format!(
                "upstream {} SSE stream ended before message_stop",
                self.config.provider_display_name
            )));
        }
        Ok(out)
    }

    pub fn finish_stream(&mut self) -> Result<AnthropicStreamTranslation, ProviderError> {
        let chunks = self.finish()?;
        Ok(AnthropicStreamTranslation { chunks })
    }

    fn append_line_bytes(&mut self, segment: &[u8]) -> Result<(), ProviderError> {
        if self.comment_line_discarded || segment.is_empty() {
            return Ok(());
        }

        if self.line_buf.len().saturating_add(segment.len()) > self.max_event_bytes {
            let mut prefix = [0u8; 4];
            let mut count = 0;
            for &b in self.line_buf.iter().chain(segment.iter()).take(4) {
                prefix[count] = b;
                count += 1;
            }
            let slice = &prefix[..count];
            let effective = if !self.first_line_seen {
                slice.strip_prefix(&UTF8_BOM).unwrap_or(slice)
            } else {
                slice
            };
            if effective.first() == Some(&b':') {
                self.line_buf = Vec::new();
                self.comment_line_discarded = true;
                return Ok(());
            }

            self.line_buf = Vec::new();
            self.event_data = Vec::new();
            self.current_event_type = None;
            self.has_data_field = false;
            return Err(ProviderError::Upstream(format!(
                "upstream {} SSE line exceeded maximum size limit",
                self.config.provider_display_name
            )));
        }

        self.line_buf.extend_from_slice(segment);
        Ok(())
    }

    fn finish_line(&mut self, out: &mut Vec<Value>) -> Result<(), ProviderError> {
        if self.comment_line_discarded {
            self.first_line_seen = true;
            self.comment_line_discarded = false;
            return Ok(());
        }

        let mut line = std::mem::take(&mut self.line_buf);
        let res = self.process_line(&line, out);
        if line.capacity() <= RETAIN_BUFFER_CAPACITY_LIMIT {
            line.clear();
            self.line_buf = line;
        }
        res
    }

    fn process_line(&mut self, raw_line: &[u8], out: &mut Vec<Value>) -> Result<(), ProviderError> {
        let line = if !self.first_line_seen {
            self.first_line_seen = true;
            raw_line.strip_prefix(&UTF8_BOM).unwrap_or(raw_line)
        } else {
            raw_line
        };

        if line.is_empty() {
            return self.flush_event(out);
        }

        if line[0] == b':' {
            return Ok(());
        }

        let (field_name, field_value) = match line.iter().position(|&b| b == b':') {
            Some(colon) => {
                let raw_val = &line[colon + 1..];
                let val = raw_val.strip_prefix(b" ").unwrap_or(raw_val);
                (&line[..colon], val)
            }
            None => (line, &[][..]),
        };

        if field_name == b"event" {
            if let Ok(name) = std::str::from_utf8(trim_ascii_whitespace(field_value))
                && !name.is_empty()
                && name.len() <= 128
            {
                self.current_event_type = Some(name.to_string());
            }
        } else if field_name == b"data" {
            let extra = usize::from(self.has_data_field).saturating_add(field_value.len());
            if self.event_data.len().saturating_add(extra) > self.max_event_bytes {
                self.event_data = Vec::new();
                self.current_event_type = None;
                self.has_data_field = false;
                return Err(ProviderError::Upstream(format!(
                    "upstream {} SSE event exceeded maximum size limit",
                    self.config.provider_display_name
                )));
            }
            if self.has_data_field {
                self.event_data.push(b'\n');
            }
            self.event_data.extend_from_slice(field_value);
            self.has_data_field = true;
        }

        Ok(())
    }

    fn flush_event(&mut self, out: &mut Vec<Value>) -> Result<(), ProviderError> {
        let had_data = self.has_data_field;
        self.has_data_field = false;
        let event_hint = self.current_event_type.take();

        let mut data = std::mem::take(&mut self.event_data);
        let res = if had_data && !data.is_empty() {
            let trimmed = trim_ascii_whitespace(&data);
            if trimmed.is_empty() || trimmed == b"[DONE]" {
                Ok(())
            } else {
                self.translate_event_payload(trimmed, event_hint.as_deref(), out)
            }
        } else {
            Ok(())
        };

        if data.capacity() <= RETAIN_BUFFER_CAPACITY_LIMIT {
            data.clear();
            self.event_data = data;
        }
        res
    }

    fn translate_event_payload(
        &mut self,
        payload: &[u8],
        event_hint: Option<&str>,
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let event: Value = serde_json::from_slice(payload).map_err(|_| {
            ProviderError::Upstream(format!(
                "upstream {} SSE event contained malformed JSON",
                self.config.provider_display_name
            ))
        })?;
        let Some(root) = event.as_object() else {
            return Ok(());
        };

        let event_type = root
            .get("type")
            .and_then(Value::as_str)
            .or(event_hint)
            .unwrap_or("");

        match event_type {
            "ping" => {}
            "error" => {
                let (mapped_status, _) = sanitize_messages_error_json_with_messages(
                    self.config.provider_display_name,
                    &self.config.auth_error_message,
                    &self.config.rate_limit_error_message,
                    503,
                    payload,
                );
                let (error_code, error_type) =
                    extract_safe_messages_error_fields_from_value(&event);
                tracing::warn!(
                    provider = self.config.provider_display_name,
                    mapped_status,
                    error_code = error_code.as_deref().unwrap_or("none"),
                    error_type = error_type.as_deref().unwrap_or("none"),
                    "Anthropic Messages SSE stream reported mid-stream error"
                );
                return Err(ProviderError::Upstream(format!(
                    "upstream {} SSE stream reported error (mapped HTTP {mapped_status})",
                    self.config.provider_display_name
                )));
            }
            "message_start" => {
                if let Some(msg) = root.get("message").and_then(Value::as_object) {
                    if !self.response_id_locked
                        && let Some(valid_id) = msg
                            .get("id")
                            .and_then(Value::as_str)
                            .and_then(companion_core::sanitize_response_id)
                    {
                        self.response_id = valid_id;
                    }
                    if let Some(usage) = msg.get("usage").and_then(Value::as_object) {
                        self.usage_acc.update_from_object(usage);
                        self.sync_extra_usage();
                    }
                }
            }
            "content_block_start" => {
                self.handle_content_block_start(root, out)?;
            }
            "content_block_delta" => {
                self.handle_content_block_delta(root, out)?;
            }
            "content_block_stop" => {
                self.handle_content_block_stop(root, out)?;
            }
            "message_delta" => {
                if let Some(stop_reason) = root
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.finish_reason = Some(map_messages_stop_reason(Some(stop_reason)));
                }
                if let Some(usage) = root.get("usage").and_then(Value::as_object) {
                    self.usage_acc.update_from_object(usage);
                    self.sync_extra_usage();
                }
            }
            "message_stop" => {
                self.saw_message_stop = true;
                self.sync_extra_usage();
                self.emit_message_stop(out);
            }
            _ => {}
        }

        Ok(())
    }

    fn block_thinking_bytes(block: &ActiveBlock) -> usize {
        match block {
            ActiveBlock::Thinking {
                thinking,
                signature,
            } => thinking.len().saturating_add(signature.len()),
            ActiveBlock::RedactedThinking { data } => data.len(),
            ActiveBlock::Text | ActiveBlock::ToolUse(_) => 0,
        }
    }

    fn block_tool_args_bytes(block: &ActiveBlock) -> usize {
        match block {
            ActiveBlock::ToolUse(pending) => pending
                .initial_input_bytes
                .saturating_add(pending.partial_json.len()),
            ActiveBlock::Text
            | ActiveBlock::Thinking { .. }
            | ActiveBlock::RedactedThinking { .. } => 0,
        }
    }

    fn release_block_accounting(&mut self, block: &ActiveBlock) {
        match block {
            ActiveBlock::Text => {}
            ActiveBlock::Thinking {
                thinking,
                signature,
            } => {
                self.in_flight_thinking_bytes = self
                    .in_flight_thinking_bytes
                    .saturating_sub(thinking.len().saturating_add(signature.len()));
            }
            ActiveBlock::RedactedThinking { data } => {
                self.in_flight_thinking_bytes =
                    self.in_flight_thinking_bytes.saturating_sub(data.len());
            }
            ActiveBlock::ToolUse(pending) => {
                self.total_tool_args_bytes = self.total_tool_args_bytes.saturating_sub(
                    pending
                        .initial_input_bytes
                        .saturating_add(pending.partial_json.len()),
                );
            }
        }
    }

    fn insert_active_block(&mut self, index: u64, block: ActiveBlock) {
        if let Some(prev) = self.active_blocks.insert(index, block) {
            self.release_block_accounting(&prev);
        }
    }

    fn overflow_thinking(&mut self) {
        self.thinking_acc.mark_overflowed();
        for block in self.active_blocks.values_mut() {
            match block {
                ActiveBlock::Thinking {
                    thinking,
                    signature,
                } => {
                    *thinking = String::new();
                    *signature = String::new();
                }
                ActiveBlock::RedactedThinking { data } => {
                    *data = String::new();
                }
                ActiveBlock::Text | ActiveBlock::ToolUse(_) => {}
            }
        }
        self.in_flight_thinking_bytes = 0;
    }

    fn handle_content_block_start(
        &mut self,
        root: &Map<String, Value>,
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let index = root.get("index").and_then(Value::as_u64).unwrap_or(0);
        let Some(block) = root.get("content_block").and_then(Value::as_object) else {
            return Ok(());
        };
        let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");

        if !self.active_blocks.contains_key(&index)
            && self.active_blocks.len() >= MAX_CONCURRENT_TOOL_CALLS
        {
            return Err(ProviderError::Upstream(format!(
                "upstream {} stream exceeded maximum active content blocks",
                self.config.provider_display_name
            )));
        }

        match block_type {
            "text" => {
                if let Some(text) = block
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.emit_drained_signature_carrier(out);
                    self.emit_visible_text(text, out);
                }
                self.insert_active_block(index, ActiveBlock::Text);
            }
            "thinking" => {
                let initial_thinking = block.get("thinking").and_then(Value::as_str).unwrap_or("");
                let initial_signature =
                    block.get("signature").and_then(Value::as_str).unwrap_or("");
                if !initial_thinking.is_empty() {
                    self.emit_visible_thought(initial_thinking, out);
                }
                let initial_len = initial_thinking
                    .len()
                    .saturating_add(initial_signature.len());
                let prev_bytes = self
                    .active_blocks
                    .get(&index)
                    .map_or(0, Self::block_thinking_bytes);
                let projected = self
                    .in_flight_thinking_bytes
                    .saturating_sub(prev_bytes)
                    .saturating_add(initial_len);
                if self.thinking_acc.can_buffer_in_flight(projected) {
                    self.in_flight_thinking_bytes =
                        self.in_flight_thinking_bytes.saturating_add(initial_len);
                    self.insert_active_block(
                        index,
                        ActiveBlock::Thinking {
                            thinking: initial_thinking.to_string(),
                            signature: initial_signature.to_string(),
                        },
                    );
                } else {
                    self.overflow_thinking();
                    self.insert_active_block(
                        index,
                        ActiveBlock::Thinking {
                            thinking: String::new(),
                            signature: String::new(),
                        },
                    );
                }
            }
            "redacted_thinking" => {
                let raw_data = block.get("data").and_then(Value::as_str).unwrap_or("");
                let prev_bytes = self
                    .active_blocks
                    .get(&index)
                    .map_or(0, Self::block_thinking_bytes);
                let projected = self
                    .in_flight_thinking_bytes
                    .saturating_sub(prev_bytes)
                    .saturating_add(raw_data.len());
                if self.thinking_acc.can_buffer_in_flight(projected) {
                    self.in_flight_thinking_bytes =
                        self.in_flight_thinking_bytes.saturating_add(raw_data.len());
                    self.insert_active_block(
                        index,
                        ActiveBlock::RedactedThinking {
                            data: raw_data.to_string(),
                        },
                    );
                } else {
                    self.overflow_thinking();
                    self.insert_active_block(
                        index,
                        ActiveBlock::RedactedThinking {
                            data: String::new(),
                        },
                    );
                }
            }
            "tool_use" => {
                let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                if id.len() > MAX_TOOL_CALL_ID_BYTES {
                    return Err(ProviderError::Upstream(format!(
                        "upstream {} tool call id exceeded maximum size limit",
                        self.config.provider_display_name
                    )));
                }
                let raw_name = block.get("name").and_then(Value::as_str).unwrap_or("");
                if raw_name.len() > MAX_TOOL_CALL_NAME_BYTES {
                    return Err(ProviderError::Upstream(format!(
                        "upstream {} tool call name exceeded maximum size limit",
                        self.config.provider_display_name
                    )));
                }
                let name = raw_name.trim();
                if name.is_empty() {
                    return Err(ProviderError::Upstream(format!(
                        "upstream {} tool_use block missing name",
                        self.config.provider_display_name
                    )));
                }
                if !is_valid_anthropic_identifier(name) {
                    return Err(ProviderError::Upstream(format!(
                        "upstream {} tool_use emitted invalid tool name",
                        self.config.provider_display_name
                    )));
                }
                let prev_tool_bytes = self
                    .active_blocks
                    .get(&index)
                    .map_or(0, Self::block_tool_args_bytes);
                let (initial_input, initial_input_bytes) = match block.get("input") {
                    None | Some(Value::Null) => (None, 0),
                    Some(val @ Value::Object(map)) if !map.is_empty() => {
                        let bytes = serde_json::to_vec(val).map(|b| b.len()).unwrap_or(0);
                        self.check_args_budget(0, prev_tool_bytes, bytes)?;
                        self.total_tool_args_bytes =
                            self.total_tool_args_bytes.saturating_add(bytes);
                        (Some(val.clone()), bytes)
                    }
                    Some(val @ Value::Object(_)) => (Some(val.clone()), 0),
                    Some(_) => {
                        return Err(ProviderError::Upstream(format!(
                            "upstream {} tool_use input must be a JSON object",
                            self.config.provider_display_name
                        )));
                    }
                };
                self.insert_active_block(
                    index,
                    ActiveBlock::ToolUse(PendingToolUse {
                        id: id.to_string(),
                        name: name.to_string(),
                        initial_input,
                        initial_input_bytes,
                        partial_json: String::new(),
                    }),
                );
            }
            _ => {}
        }

        Ok(())
    }

    fn handle_content_block_delta(
        &mut self,
        root: &Map<String, Value>,
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let index = root.get("index").and_then(Value::as_u64).unwrap_or(0);
        let Some(delta) = root.get("delta").and_then(Value::as_object) else {
            return Ok(());
        };
        let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");

        match delta_type {
            "text_delta" => {
                if let Some(text) = delta
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.emit_drained_signature_carrier(out);
                    self.emit_visible_text(text, out);
                }
            }
            "thinking_delta" => {
                if let Some(thinking_delta) = delta
                    .get("thinking")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    // Always stream visible thinking text even if signature accumulator overflowed.
                    self.emit_visible_thought(thinking_delta, out);
                    let fits = match self.active_blocks.get(&index) {
                        Some(ActiveBlock::Thinking {
                            thinking,
                            signature,
                        }) => {
                            let next = thinking
                                .len()
                                .saturating_add(signature.len())
                                .saturating_add(thinking_delta.len());
                            next <= MAX_RAW_ACCUMULATED_BYTES
                                && self.thinking_acc.can_buffer_in_flight(
                                    self.in_flight_thinking_bytes
                                        .saturating_add(thinking_delta.len()),
                                )
                        }
                        _ => false,
                    };
                    if fits {
                        if let Some(ActiveBlock::Thinking { thinking, .. }) =
                            self.active_blocks.get_mut(&index)
                        {
                            thinking.push_str(thinking_delta);
                            self.in_flight_thinking_bytes = self
                                .in_flight_thinking_bytes
                                .saturating_add(thinking_delta.len());
                        }
                    } else if matches!(
                        self.active_blocks.get(&index),
                        Some(ActiveBlock::Thinking { .. })
                    ) {
                        self.overflow_thinking();
                    }
                }
            }
            "signature_delta" => {
                if let Some(sig_delta) = delta
                    .get("signature")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let fits = match self.active_blocks.get(&index) {
                        Some(ActiveBlock::Thinking {
                            thinking,
                            signature,
                        }) => {
                            let next = thinking
                                .len()
                                .saturating_add(signature.len())
                                .saturating_add(sig_delta.len());
                            next <= MAX_RAW_ACCUMULATED_BYTES
                                && self.thinking_acc.can_buffer_in_flight(
                                    self.in_flight_thinking_bytes
                                        .saturating_add(sig_delta.len()),
                                )
                        }
                        _ => false,
                    };
                    if fits {
                        if let Some(ActiveBlock::Thinking { signature, .. }) =
                            self.active_blocks.get_mut(&index)
                        {
                            signature.push_str(sig_delta);
                            self.in_flight_thinking_bytes = self
                                .in_flight_thinking_bytes
                                .saturating_add(sig_delta.len());
                        }
                    } else if matches!(
                        self.active_blocks.get(&index),
                        Some(ActiveBlock::Thinking { .. })
                    ) {
                        self.overflow_thinking();
                    }
                }
            }
            "input_json_delta" => {
                if let Some(partial) = delta
                    .get("partial_json")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let (current_item_bytes, is_tool_use) = match self.active_blocks.get(&index) {
                        Some(ActiveBlock::ToolUse(pending)) => (
                            pending
                                .initial_input_bytes
                                .saturating_add(pending.partial_json.len()),
                            true,
                        ),
                        _ => (0, false),
                    };
                    if is_tool_use {
                        self.check_args_budget(current_item_bytes, 0, partial.len())?;
                        if let Some(ActiveBlock::ToolUse(pending)) =
                            self.active_blocks.get_mut(&index)
                        {
                            pending.partial_json.push_str(partial);
                            self.total_tool_args_bytes =
                                self.total_tool_args_bytes.saturating_add(partial.len());
                        }
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn handle_content_block_stop(
        &mut self,
        root: &Map<String, Value>,
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let index = root.get("index").and_then(Value::as_u64).unwrap_or(0);
        let Some(block) = self.active_blocks.remove(&index) else {
            return Ok(());
        };
        self.release_block_accounting(&block);

        match block {
            ActiveBlock::Text => {}
            ActiveBlock::Thinking {
                thinking,
                signature,
            } => {
                if !signature.is_empty() {
                    self.thinking_acc
                        .push_block(AnthropicThinkingBlock::Thinking {
                            thinking,
                            signature,
                        });
                }
            }
            ActiveBlock::RedactedThinking { data } => {
                if !data.is_empty() {
                    self.thinking_acc
                        .push_block(AnthropicThinkingBlock::RedactedThinking { data });
                }
            }
            ActiveBlock::ToolUse(pending) => {
                let name = pending.name.trim();
                if name.is_empty() {
                    return Err(ProviderError::Upstream(format!(
                        "upstream {} tool_use block missing name",
                        self.config.provider_display_name
                    )));
                }
                let call_id = if !pending.id.is_empty() {
                    pending.id.clone()
                } else {
                    self.synthetic_call_seq = self.synthetic_call_seq.wrapping_add(1);
                    format!("toolu_out_{}", self.synthetic_call_seq)
                };

                let mut args = if !pending.partial_json.trim().is_empty() {
                    let val: Value = serde_json::from_str(&pending.partial_json).map_err(|_| {
                        ProviderError::Upstream(format!(
                            "upstream {} tool_use emitted malformed JSON arguments",
                            self.config.provider_display_name
                        ))
                    })?;
                    if !val.is_object() {
                        return Err(ProviderError::Upstream(format!(
                            "upstream {} tool_use arguments must be a JSON object",
                            self.config.provider_display_name
                        )));
                    }
                    val
                } else if let Some(init) = pending.initial_input {
                    init
                } else {
                    Value::Object(Map::new())
                };

                if let Some(schemas) = &self.tool_schemas {
                    args = schemas.repair(name, args);
                }

                let mut fc_part = Map::new();
                fc_part.insert(
                    "functionCall".to_string(),
                    json!({
                        "id": call_id,
                        "name": name,
                        "args": args,
                    }),
                );
                if let Some(sig) = self
                    .thinking_acc
                    .drain_signature(self.config.thought_signature_prefix)
                {
                    fc_part.insert("thoughtSignature".to_string(), Value::String(sig));
                }

                self.response_id_locked = true;
                out.push(json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [Value::Object(fc_part)],
                        },
                        "index": 0,
                    }],
                    "responseId": self.response_id,
                }));
            }
        }

        Ok(())
    }

    fn emit_drained_signature_carrier(&mut self, out: &mut Vec<Value>) {
        if let Some(sig) = self
            .thinking_acc
            .drain_signature(self.config.thought_signature_prefix)
        {
            self.response_id_locked = true;
            out.push(json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "text": "",
                            "thought": true,
                            "thoughtSignature": sig,
                        }],
                    },
                    "index": 0,
                }],
                "responseId": self.response_id,
            }));
        }
    }

    fn emit_visible_text(&mut self, text: &str, out: &mut Vec<Value>) {
        self.response_id_locked = true;
        out.push(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": text }],
                },
                "index": 0,
            }],
            "responseId": self.response_id,
        }));
    }

    fn emit_visible_thought(&mut self, text: &str, out: &mut Vec<Value>) {
        self.response_id_locked = true;
        out.push(json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": text, "thought": true }],
                },
                "index": 0,
            }],
            "responseId": self.response_id,
        }));
    }

    fn emit_message_stop(&mut self, out: &mut Vec<Value>) {
        let mut candidate = Map::new();
        if let Some(sig) = self
            .thinking_acc
            .drain_signature(self.config.thought_signature_prefix)
        {
            candidate.insert(
                "content".to_string(),
                json!({
                    "role": "model",
                    "parts": [{
                        "text": "",
                        "thought": true,
                        "thoughtSignature": sig,
                    }],
                }),
            );
        }
        candidate.insert(
            "finishReason".to_string(),
            Value::String(self.finish_reason.unwrap_or("STOP").to_string()),
        );
        candidate.insert("index".to_string(), json!(0));

        self.response_id_locked = true;
        out.push(json!({
            "candidates": [Value::Object(candidate)],
            "usageMetadata": self.usage_acc.to_gemini_usage_metadata(),
            "responseId": self.response_id,
        }));
    }

    fn sync_extra_usage(&self) {
        if let Some(slot) = &self.extra_usage {
            slot.set_cache_write_tokens(self.usage_acc.cache_write_tokens);
        }
    }

    fn check_args_budget(
        &mut self,
        current_item_bytes: usize,
        reclaimed_total_bytes: usize,
        added_bytes: usize,
    ) -> Result<(), ProviderError> {
        let projected_total = self
            .total_tool_args_bytes
            .saturating_sub(reclaimed_total_bytes)
            .saturating_add(added_bytes);
        if current_item_bytes.saturating_add(added_bytes) > self.max_tool_args_bytes
            || projected_total > self.max_total_tool_args_bytes
        {
            self.active_blocks.clear();
            self.total_tool_args_bytes = 0;
            return Err(ProviderError::Upstream(format!(
                "upstream {} tool_use arguments exceeded maximum size limit",
                self.config.provider_display_name
            )));
        }
        Ok(())
    }
}

/// Async byte stream wrapping a raw upstream `reqwest` byte stream and translating Anthropic
/// Messages SSE frames into Gemini SSE frames on the fly.
pub(super) struct AnthropicSseByteStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: AnthropicSseTranslator,
    provider_display_name: &'static str,
    buffered_frames: VecDeque<Bytes>,
    inner_done: bool,
    failed: bool,
}

impl AnthropicSseByteStream {
    pub(super) fn new(
        inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        translator: AnthropicSseTranslator,
        provider_display_name: &'static str,
    ) -> Self {
        Self {
            inner,
            translator,
            provider_display_name,
            buffered_frames: VecDeque::new(),
            inner_done: false,
            failed: false,
        }
    }
}

impl Stream for AnthropicSseByteStream {
    type Item = Result<Bytes, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        loop {
            if let Some(frame) = this.buffered_frames.pop_front() {
                return Poll::Ready(Some(Ok(frame)));
            }
            if this.failed || this.inner_done {
                return Poll::Ready(None);
            }

            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => match this.translator.push_chunk(&chunk) {
                    Ok(items) => {
                        for item in items {
                            match AnthropicSseTranslator::format_gemini_sse_frame(&item) {
                                Ok(frame) => this.buffered_frames.push_back(frame),
                                Err(err) => {
                                    this.failed = true;
                                    return Poll::Ready(Some(Err(err)));
                                }
                            }
                        }
                    }
                    Err(err) => {
                        this.failed = true;
                        return Poll::Ready(Some(Err(err)));
                    }
                },
                Poll::Ready(Some(Err(req_err))) => {
                    let err = sanitize_messages_reqwest_error(req_err, this.provider_display_name);
                    this.failed = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    this.inner_done = true;
                    match this.translator.finish() {
                        Ok(trailing) => {
                            for item in trailing {
                                match AnthropicSseTranslator::format_gemini_sse_frame(&item) {
                                    Ok(frame) => this.buffered_frames.push_back(frame),
                                    Err(err) => {
                                        this.failed = true;
                                        return Poll::Ready(Some(Err(err)));
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            this.failed = true;
                            return Poll::Ready(Some(Err(err)));
                        }
                    }
                }
            }
        }
    }
}
