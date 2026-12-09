use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::Stream;
use serde_json::{Map, Value, json};

use super::adapter::sanitize_responses_reqwest_error;
use super::dialect::{ResponsesDialect, ResponsesTranslatorConfig};
use super::reasoning::encode_responses_reasoning_signature;
use super::response::{
    extract_responses_usage_metadata, extract_safe_responses_error_fields_from_value,
    join_reasoning_content_parts, join_reasoning_summary_parts, map_responses_finish_reason,
    parse_function_call_arguments, sanitize_responses_error_json_with_messages,
    update_trailing_newlines,
};
use crate::ProviderError;
use crate::tool_args::ToolSchemas;
pub use crate::translate_common::{
    DEFAULT_MAX_SSE_EVENT_BYTES as DEFAULT_MAX_RESPONSES_SSE_EVENT_BYTES,
    DEFAULT_MAX_TOOL_CALL_ARGS_BYTES, DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES,
    MAX_CONCURRENT_TOOL_CALLS,
};
use crate::translate_common::{format_gemini_sse_frame, trim_ascii_whitespace};

/// Maximum simultaneously tracked in-flight reasoning items for summary deduplication.
const MAX_TRACKED_REASONING_ITEMS: usize = 128;

const RETAIN_BUFFER_CAPACITY_LIMIT: usize = 64 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

#[derive(Debug)]
struct PendingFunctionCall {
    item_id: Option<String>,
    output_index: Option<u64>,
    call_id: String,
    name: String,
    arguments: String,
}

#[derive(Debug)]
struct StreamedReasoningItem {
    item_id: Option<String>,
    output_index: Option<u64>,
    emitted_summary: bool,
}

/// Result of feeding a chunk (or EOF flush) into [`ResponsesSseTranslator`] for streaming
/// consumers.
#[derive(Debug)]
pub struct ResponsesStreamTranslation {
    pub chunks: Vec<Value>,
    pub terminal_error: Option<ProviderError>,
}

/// Bounded incremental SSE parser and translator (`OpenAI Responses SSE -> Gemini SSE JSON chunks`).
#[derive(Debug)]
pub struct ResponsesSseTranslator {
    config: ResponsesTranslatorConfig,
    max_event_bytes: usize,
    max_tool_args_bytes: usize,
    max_total_tool_args_bytes: usize,
    line_buf: Vec<u8>,
    event_data: Vec<u8>,
    has_data_field: bool,
    pending_cr: bool,
    first_line_seen: bool,
    comment_line_discarded: bool,
    pending_calls: Vec<PendingFunctionCall>,
    total_tool_args_bytes: usize,
    synthetic_call_seq: u64,
    streamed_reasoning_items: Vec<StreamedReasoningItem>,
    needs_reasoning_part_separator: bool,
    reasoning_trailing_newlines: u8,
    saw_terminal_event: bool,
    terminal_error: Option<ProviderError>,
    tool_schemas: Option<Arc<ToolSchemas>>,
}

impl ResponsesSseTranslator {
    pub fn from_dialect<D: ResponsesDialect>(dialect: &D) -> Self {
        Self::with_config(dialect.translator_config())
    }

    pub fn with_config(config: ResponsesTranslatorConfig) -> Self {
        Self::with_config_and_limits(
            config,
            DEFAULT_MAX_RESPONSES_SSE_EVENT_BYTES,
            DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
        )
    }

    pub fn with_config_and_limits(
        config: ResponsesTranslatorConfig,
        max_event_bytes: usize,
        max_tool_args_bytes: usize,
    ) -> Self {
        let total_cap = max_tool_args_bytes
            .saturating_mul(2)
            .min(DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES)
            .max(max_tool_args_bytes);
        Self {
            config,
            max_event_bytes,
            max_tool_args_bytes,
            max_total_tool_args_bytes: total_cap,
            line_buf: Vec::new(),
            event_data: Vec::new(),
            has_data_field: false,
            pending_cr: false,
            first_line_seen: false,
            comment_line_discarded: false,
            pending_calls: Vec::new(),
            total_tool_args_bytes: 0,
            synthetic_call_seq: 0,
            streamed_reasoning_items: Vec::new(),
            needs_reasoning_part_separator: false,
            reasoning_trailing_newlines: 0,
            saw_terminal_event: false,
            terminal_error: None,
            tool_schemas: None,
        }
    }

    /// Attaches declared tool schemas so stringified nested tool arguments are repaired before
    /// emitting Gemini `functionCall` parts.
    pub fn with_tool_schemas(mut self, tool_schemas: Arc<ToolSchemas>) -> Self {
        self.tool_schemas = (!tool_schemas.is_empty()).then_some(tool_schemas);
        self
    }

    /// Formats a translated Gemini chunk JSON value into a wire SSE frame (`data: <json>\n\n`).
    pub fn format_gemini_sse_frame(chunk: &Value) -> Result<Bytes, ProviderError> {
        format_gemini_sse_frame(chunk)
    }

    /// Feeds raw bytes from the upstream Responses SSE stream and returns any translated Gemini
    /// response chunks completed by this byte slice.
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

    /// Feeds raw bytes from the upstream Responses SSE stream for streaming callers, surfacing any
    /// terminal `response.failed`/`error` event separately so the HTTP stream can abort cleanly.
    pub fn push_chunk_stream(
        &mut self,
        chunk: &[u8],
    ) -> Result<ResponsesStreamTranslation, ProviderError> {
        let chunks = self.push_chunk(chunk)?;
        Ok(ResponsesStreamTranslation {
            chunks,
            terminal_error: self.terminal_error.take(),
        })
    }

    /// Flushes any unterminated trailing line or event at EOF.
    ///
    /// Fails with `ProviderError::Upstream` if the stream ended before a terminal
    /// `response.completed`, `response.incomplete`, `response.failed`, or `error` event.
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
        if !self.saw_terminal_event {
            return Err(ProviderError::Upstream(format!(
                "upstream {} SSE stream ended before response.completed",
                self.config.provider_display_name
            )));
        }
        Ok(out)
    }

    /// Flushes any unterminated trailing line or event at EOF for streaming callers.
    pub fn finish_stream(&mut self) -> Result<ResponsesStreamTranslation, ProviderError> {
        let chunks = self.finish()?;
        Ok(ResponsesStreamTranslation {
            chunks,
            terminal_error: self.terminal_error.take(),
        })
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
                // Ignore oversized SSE keep-alive comments without corrupting the active event.
                self.line_buf = Vec::new();
                self.comment_line_discarded = true;
                return Ok(());
            }

            self.line_buf = Vec::new();
            self.event_data = Vec::new();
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

        if field_name == b"data" {
            let extra = usize::from(self.has_data_field).saturating_add(field_value.len());
            if self.event_data.len().saturating_add(extra) > self.max_event_bytes {
                self.event_data = Vec::new();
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

        let mut data = std::mem::take(&mut self.event_data);
        let res = if had_data && !data.is_empty() {
            let trimmed = trim_ascii_whitespace(&data);
            if trimmed.is_empty() || trimmed == b"[DONE]" {
                Ok(())
            } else {
                self.translate_event_payload(trimmed, out)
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

    fn find_pending_call_index(
        &self,
        item_id: Option<&str>,
        output_index: Option<u64>,
    ) -> Option<usize> {
        if let Some(id) = item_id
            && let Some(pos) = self
                .pending_calls
                .iter()
                .position(|c| c.item_id.as_deref() == Some(id))
        {
            return Some(pos);
        }
        if let Some(idx) = output_index {
            return self
                .pending_calls
                .iter()
                .position(|c| c.output_index == Some(idx));
        }
        None
    }

    fn reset_reasoning_part_separator(&mut self) {
        self.needs_reasoning_part_separator = false;
        self.reasoning_trailing_newlines = 0;
    }

    fn find_streamed_reasoning_index(
        &self,
        item_id: Option<&str>,
        output_index: Option<u64>,
    ) -> Option<usize> {
        if let Some(id) = item_id
            && let Some(pos) = self
                .streamed_reasoning_items
                .iter()
                .position(|item| item.item_id.as_deref() == Some(id))
        {
            return Some(pos);
        }
        if let Some(idx) = output_index
            && let Some(pos) = self.streamed_reasoning_items.iter().position(|item| {
                item.output_index == Some(idx) && (item_id.is_none() || item.item_id.is_none())
            })
        {
            return Some(pos);
        }
        if let Some(pos) = self
            .streamed_reasoning_items
            .iter()
            .position(|item| item.item_id.is_none() && item.output_index.is_none())
        {
            return Some(pos);
        }
        if item_id.is_none() && output_index.is_none() {
            return self.streamed_reasoning_items.len().checked_sub(1);
        }
        None
    }

    fn record_streamed_reasoning_item(
        &mut self,
        item_id: Option<&str>,
        output_index: Option<u64>,
        is_summary: bool,
    ) {
        if let Some(pos) = self.find_streamed_reasoning_index(item_id, output_index) {
            let entry = &mut self.streamed_reasoning_items[pos];
            if entry.item_id.is_none() {
                entry.item_id = item_id.map(str::to_owned);
            }
            if entry.output_index.is_none() {
                entry.output_index = output_index;
            }
            entry.emitted_summary |= is_summary;
            return;
        }
        if self.streamed_reasoning_items.len() >= MAX_TRACKED_REASONING_ITEMS {
            self.streamed_reasoning_items.remove(0);
        }
        self.streamed_reasoning_items.push(StreamedReasoningItem {
            item_id: item_id.map(str::to_owned),
            output_index,
            emitted_summary: is_summary,
        });
    }

    fn translate_event_payload(
        &mut self,
        payload: &[u8],
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let event: Value = serde_json::from_slice(payload).map_err(|_| {
            ProviderError::Upstream(format!(
                "upstream {} SSE event contained malformed JSON",
                self.config.provider_display_name
            ))
        })?;
        let Some(event_type) = event.get("type").and_then(Value::as_str) else {
            return Ok(());
        };

        match event_type {
            "response.reasoning_summary_part.added" | "response.reasoning_summary_part.done" => {
                let item_id = non_empty_str(event.get("item_id"));
                let output_index = event.get("output_index").and_then(Value::as_u64);
                if self
                    .find_streamed_reasoning_index(item_id, output_index)
                    .is_some()
                {
                    self.needs_reasoning_part_separator = true;
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let is_summary = event_type == "response.reasoning_summary_text.delta";
                    let item_id = non_empty_str(event.get("item_id"));
                    let output_index = event.get("output_index").and_then(Value::as_u64);
                    if !is_summary
                        && self
                            .find_streamed_reasoning_index(item_id, output_index)
                            .is_some_and(|pos| self.streamed_reasoning_items[pos].emitted_summary)
                    {
                        return Ok(());
                    }
                    let emitted = if self.needs_reasoning_part_separator {
                        self.needs_reasoning_part_separator = false;
                        let leading_newlines = delta.bytes().take_while(|&b| b == b'\n').count();
                        let existing_newlines = usize::from(self.reasoning_trailing_newlines)
                            .saturating_add(leading_newlines);
                        let needed = 2usize.saturating_sub(existing_newlines);
                        if needed == 0 {
                            delta.to_string()
                        } else {
                            let mut combined = String::with_capacity(delta.len() + needed);
                            for _ in 0..needed {
                                combined.push('\n');
                            }
                            combined.push_str(delta);
                            combined
                        }
                    } else {
                        delta.to_string()
                    };
                    self.record_streamed_reasoning_item(item_id, output_index, is_summary);
                    self.reasoning_trailing_newlines =
                        update_trailing_newlines(self.reasoning_trailing_newlines, &emitted);
                    out.push(gemini_thought_chunk(&emitted));
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    out.push(json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [{ "text": delta }]
                            },
                            "index": 0
                        }]
                    }));
                }
            }
            "response.output_item.added" => {
                if let Some(item) = event.get("item").and_then(Value::as_object) {
                    if item.get("type").and_then(Value::as_str) == Some("reasoning") {
                        self.reset_reasoning_part_separator();
                    } else if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let item_id = item.get("id").and_then(Value::as_str).map(str::to_string);
                        let output_index = event.get("output_index").and_then(Value::as_u64);
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let initial_args =
                            item.get("arguments").and_then(Value::as_str).unwrap_or("");
                        self.check_args_budget(0, initial_args.len())?;

                        if let Some(pos) =
                            self.find_pending_call_index(item_id.as_deref(), output_index)
                        {
                            let entry = &mut self.pending_calls[pos];
                            if entry.call_id.is_empty() {
                                entry.call_id = call_id;
                            }
                            if entry.name.is_empty() {
                                entry.name = name;
                            }
                            if entry.arguments.is_empty() && !initial_args.is_empty() {
                                self.total_tool_args_bytes = self
                                    .total_tool_args_bytes
                                    .saturating_add(initial_args.len());
                                entry.arguments.push_str(initial_args);
                            }
                        } else {
                            if self.pending_calls.len() >= MAX_CONCURRENT_TOOL_CALLS {
                                return Err(ProviderError::Upstream(format!(
                                    "upstream {} stream exceeded maximum concurrent tool calls",
                                    self.config.provider_display_name
                                )));
                            }
                            self.total_tool_args_bytes = self
                                .total_tool_args_bytes
                                .saturating_add(initial_args.len());
                            self.pending_calls.push(PendingFunctionCall {
                                item_id,
                                output_index,
                                call_id,
                                name,
                                arguments: initial_args.to_string(),
                            });
                        }
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let item_id = event.get("item_id").and_then(Value::as_str);
                    let output_index = event.get("output_index").and_then(Value::as_u64);
                    let pos = match self.find_pending_call_index(item_id, output_index) {
                        Some(pos) => pos,
                        None => {
                            if self.pending_calls.len() >= MAX_CONCURRENT_TOOL_CALLS {
                                return Err(ProviderError::Upstream(format!(
                                    "upstream {} stream exceeded maximum concurrent tool calls",
                                    self.config.provider_display_name
                                )));
                            }
                            self.pending_calls.push(PendingFunctionCall {
                                item_id: item_id.map(str::to_string),
                                output_index,
                                call_id: String::new(),
                                name: String::new(),
                                arguments: String::new(),
                            });
                            self.pending_calls.len() - 1
                        }
                    };
                    let current_len = self.pending_calls[pos].arguments.len();
                    self.check_args_budget(current_len, delta.len())?;
                    self.pending_calls[pos].arguments.push_str(delta);
                    self.total_tool_args_bytes =
                        self.total_tool_args_bytes.saturating_add(delta.len());
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(full_args) = event.get("arguments").and_then(Value::as_str)
                    && !full_args.is_empty()
                {
                    let item_id = event.get("item_id").and_then(Value::as_str);
                    let output_index = event.get("output_index").and_then(Value::as_u64);
                    if let Some(pos) = self.find_pending_call_index(item_id, output_index)
                        && self.pending_calls[pos].arguments.is_empty()
                    {
                        self.check_args_budget(0, full_args.len())?;
                        self.pending_calls[pos].arguments = full_args.to_string();
                        self.total_tool_args_bytes =
                            self.total_tool_args_bytes.saturating_add(full_args.len());
                    }
                }
            }
            "response.output_item.done" => {
                if let Some(item) = event.get("item").and_then(Value::as_object) {
                    match item.get("type").and_then(Value::as_str) {
                        Some("reasoning") => {
                            let id = non_empty_str(item.get("id"));
                            let output_index = event.get("output_index").and_then(Value::as_u64);
                            let summary = item.get("summary").and_then(Value::as_array);
                            if let Some(pos) = self.find_streamed_reasoning_index(id, output_index)
                            {
                                self.streamed_reasoning_items.remove(pos);
                                if pos == self.streamed_reasoning_items.len() {
                                    self.reset_reasoning_part_separator();
                                }
                            } else {
                                let mut text = summary
                                    .map(|s| join_reasoning_summary_parts(s))
                                    .unwrap_or_default();
                                if text.is_empty()
                                    && let Some(content) =
                                        item.get("content").and_then(Value::as_array)
                                {
                                    text = join_reasoning_content_parts(content);
                                }
                                if !text.is_empty() {
                                    out.push(gemini_thought_chunk(&text));
                                }
                            }
                            if self.config.include_encrypted_reasoning
                                && let Some(encrypted_content) =
                                    item.get("encrypted_content").and_then(Value::as_str)
                                && !encrypted_content.trim().is_empty()
                                && let Some(sig) = encode_responses_reasoning_signature(
                                    self.config.thought_signature_prefix,
                                    id,
                                    summary.cloned().unwrap_or_default(),
                                    encrypted_content,
                                )
                            {
                                out.push(json!({
                                    "candidates": [{
                                        "content": {
                                            "role": "model",
                                            "parts": [{
                                                "text": "",
                                                "thought": true,
                                                "thoughtSignature": sig
                                            }]
                                        },
                                        "index": 0
                                    }]
                                }));
                            }
                        }
                        Some("function_call") => {
                            let item_id = item.get("id").and_then(Value::as_str);
                            let output_index = event.get("output_index").and_then(Value::as_u64);
                            let pending = self
                                .find_pending_call_index(item_id, output_index)
                                .map(|pos| self.pending_calls.remove(pos));
                            if let Some(ref entry) = pending {
                                self.total_tool_args_bytes = self
                                    .total_tool_args_bytes
                                    .saturating_sub(entry.arguments.len());
                            }

                            let call_id = item
                                .get("call_id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .or_else(|| {
                                    pending
                                        .as_ref()
                                        .map(|p| p.call_id.clone())
                                        .filter(|s| !s.is_empty())
                                })
                                .or_else(|| item_id.filter(|s| !s.is_empty()).map(str::to_string))
                                .unwrap_or_else(|| {
                                    self.synthetic_call_seq =
                                        self.synthetic_call_seq.wrapping_add(1);
                                    format!("call_out_{}", self.synthetic_call_seq)
                                });

                            let name = item
                                .get("name")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .or_else(|| {
                                    pending
                                        .as_ref()
                                        .map(|p| p.name.clone())
                                        .filter(|s| !s.is_empty())
                                })
                                .ok_or_else(|| {
                                    ProviderError::Upstream(format!(
                                        "upstream {} function_call item missing name",
                                        self.config.provider_display_name
                                    ))
                                })?;

                            let raw_args = pending
                                .as_ref()
                                .map(|p| p.arguments.as_str())
                                .filter(|s| !s.is_empty())
                                .or_else(|| item.get("arguments").and_then(Value::as_str))
                                .unwrap_or("");
                            let mut parsed_args = parse_function_call_arguments(
                                raw_args,
                                self.max_tool_args_bytes,
                                self.config.provider_display_name,
                            )?;
                            if let Some(schemas) = &self.tool_schemas {
                                parsed_args = schemas.repair(&name, parsed_args);
                            }

                            out.push(json!({
                                "candidates": [{
                                    "content": {
                                        "role": "model",
                                        "parts": [{
                                            "functionCall": {
                                                "id": call_id,
                                                "name": name,
                                                "args": parsed_args
                                            }
                                        }]
                                    },
                                    "index": 0
                                }]
                            }));
                        }
                        _ => {}
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                self.saw_terminal_event = true;
                let resp = event.get("response").unwrap_or(&event);
                let incomplete_reason = resp
                    .get("incomplete_details")
                    .and_then(|d| d.get("reason"))
                    .and_then(Value::as_str);
                let finish_reason = map_responses_finish_reason(
                    incomplete_reason,
                    event_type == "response.incomplete",
                );

                let mut chunk = Map::new();
                chunk.insert(
                    "candidates".to_string(),
                    json!([{
                        "finishReason": finish_reason,
                        "index": 0
                    }]),
                );
                if let Some(resp_id) = resp
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(companion_core::sanitize_response_id)
                {
                    chunk.insert("responseId".to_string(), Value::String(resp_id));
                }

                if let Some(usage) = resp.get("usage").and_then(Value::as_object) {
                    chunk.insert(
                        "usageMetadata".to_string(),
                        extract_responses_usage_metadata(usage),
                    );
                }

                out.push(Value::Object(chunk));
            }
            "response.failed" | "error" => {
                self.saw_terminal_event = true;
                let (mapped_status, err_json) = sanitize_responses_error_json_with_messages(
                    self.config.provider_display_name,
                    &self.config.auth_error_message,
                    &self.config.rate_limit_error_message,
                    503,
                    payload,
                );
                let (error_code, error_type) =
                    extract_safe_responses_error_fields_from_value(&event);
                let grpc_status = err_json
                    .get("error")
                    .and_then(|e| e.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or("UNAVAILABLE");
                tracing::warn!(
                    provider = self.config.provider_display_name,
                    event_type,
                    mapped_status,
                    grpc_status,
                    error_code = error_code.as_deref().unwrap_or("none"),
                    error_type = error_type.as_deref().unwrap_or("none"),
                    "Responses SSE stream reported error event"
                );
                self.terminal_error = Some(ProviderError::Upstream(format!(
                    "upstream {} SSE stream reported {event_type} (mapped HTTP {mapped_status})",
                    self.config.provider_display_name
                )));
                out.push(err_json);
            }
            _ => {}
        }

        Ok(())
    }

    fn check_args_budget(
        &mut self,
        current_item_bytes: usize,
        added_bytes: usize,
    ) -> Result<(), ProviderError> {
        if current_item_bytes.saturating_add(added_bytes) > self.max_tool_args_bytes
            || self.total_tool_args_bytes.saturating_add(added_bytes)
                > self.max_total_tool_args_bytes
        {
            self.pending_calls.clear();
            self.total_tool_args_bytes = 0;
            return Err(ProviderError::Upstream(format!(
                "upstream {} function call arguments exceeded maximum size limit",
                self.config.provider_display_name
            )));
        }
        Ok(())
    }
}

/// Async byte stream wrapping a raw upstream `reqwest` byte stream and translating OpenAI
/// Responses SSE frames into Gemini SSE frames on the fly.
pub(super) struct ResponsesSseByteStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: ResponsesSseTranslator,
    provider_display_name: &'static str,
    buffered_frames: VecDeque<Bytes>,
    inner_done: bool,
    failed: bool,
}

impl ResponsesSseByteStream {
    pub(super) fn new(
        inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        translator: ResponsesSseTranslator,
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

impl Stream for ResponsesSseByteStream {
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
                Poll::Ready(Some(Ok(chunk))) => match this.translator.push_chunk_stream(&chunk) {
                    Ok(ResponsesStreamTranslation {
                        chunks,
                        terminal_error,
                    }) => {
                        if let Some(err) = terminal_error {
                            tracing::warn!(
                                provider = this.provider_display_name,
                                error = %err,
                                "Responses SSE stream terminated with error"
                            );
                            this.failed = true;
                            return Poll::Ready(Some(Err(err)));
                        }
                        for item in chunks {
                            match ResponsesSseTranslator::format_gemini_sse_frame(&item) {
                                Ok(frame) => this.buffered_frames.push_back(frame),
                                Err(err) => {
                                    tracing::warn!(
                                        provider = this.provider_display_name,
                                        error = %err,
                                        "Responses SSE stream terminated with error"
                                    );
                                    this.failed = true;
                                    return Poll::Ready(Some(Err(err)));
                                }
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            provider = this.provider_display_name,
                            error = %err,
                            "Responses SSE stream terminated with error"
                        );
                        this.failed = true;
                        return Poll::Ready(Some(Err(err)));
                    }
                },
                Poll::Ready(Some(Err(req_err))) => {
                    let err = sanitize_responses_reqwest_error(req_err, this.provider_display_name);
                    tracing::warn!(
                        provider = this.provider_display_name,
                        error = %err,
                        "Responses SSE stream terminated with error"
                    );
                    this.failed = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    this.inner_done = true;
                    match this.translator.finish_stream() {
                        Ok(ResponsesStreamTranslation {
                            chunks,
                            terminal_error,
                        }) => {
                            if let Some(err) = terminal_error {
                                tracing::warn!(
                                    provider = this.provider_display_name,
                                    error = %err,
                                    "Responses SSE stream terminated with error"
                                );
                                this.failed = true;
                                return Poll::Ready(Some(Err(err)));
                            }
                            for item in chunks {
                                match ResponsesSseTranslator::format_gemini_sse_frame(&item) {
                                    Ok(frame) => this.buffered_frames.push_back(frame),
                                    Err(err) => {
                                        tracing::warn!(
                                            provider = this.provider_display_name,
                                            error = %err,
                                            "Responses SSE stream terminated with error"
                                        );
                                        this.failed = true;
                                        return Poll::Ready(Some(Err(err)));
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                provider = this.provider_display_name,
                                error = %err,
                                "Responses SSE stream terminated with error"
                            );
                            this.failed = true;
                            return Poll::Ready(Some(Err(err)));
                        }
                    }
                }
            }
        }
    }
}

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn gemini_thought_chunk(text: &str) -> Value {
    json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{ "text": text, "thought": true }]
            },
            "index": 0
        }]
    })
}
