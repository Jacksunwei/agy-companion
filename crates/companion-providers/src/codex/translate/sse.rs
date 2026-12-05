use bytes::Bytes;
use serde_json::{Map, Value, json};

use super::reasoning::encode_codex_reasoning_signature;
use super::response::{extract_safe_codex_error_fields_from_value, sanitize_codex_error_json};
use crate::ProviderError;

/// Maximum per-line / per-event byte buffer in [`CodexSseTranslator`] (S4/S7 OOM guard).
pub const DEFAULT_MAX_CODEX_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum buffered JSON arguments size for a single streamed `function_call` item.
pub const DEFAULT_MAX_TOOL_CALL_ARGS_BYTES: usize = 2 * 1024 * 1024;
/// Maximum aggregate buffered JSON arguments across all concurrently open tool calls.
pub const DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES: usize = 4 * 1024 * 1024;
/// Maximum simultaneously open tool calls in a single Codex response stream.
pub const MAX_CONCURRENT_TOOL_CALLS: usize = 128;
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
}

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

/// Result of feeding a chunk (or EOF flush) into `CodexSseTranslator` for streaming consumers.
#[derive(Debug)]
pub struct CodexStreamTranslation {
    pub chunks: Vec<Value>,
    pub terminal_error: Option<ProviderError>,
}

/// Bounded incremental SSE parser and translator (`Codex Responses SSE → Gemini SSE JSON chunks`).
#[derive(Debug)]
pub struct CodexSseTranslator {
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
}

impl Default for CodexSseTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexSseTranslator {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_MAX_CODEX_SSE_EVENT_BYTES,
            DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
        )
    }

    pub fn with_limits(max_event_bytes: usize, max_tool_args_bytes: usize) -> Self {
        let total_cap = max_tool_args_bytes
            .saturating_mul(2)
            .min(DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES)
            .max(max_tool_args_bytes);
        Self {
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
        }
    }

    /// Formats a translated Gemini chunk JSON value into a wire SSE frame (`data: <json>\n\n`).
    pub fn format_gemini_sse_frame(chunk: &Value) -> Result<Bytes, ProviderError> {
        format_gemini_sse_frame(chunk)
    }

    /// Feeds raw bytes from the upstream Codex SSE stream and returns any translated Gemini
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

    /// Feeds raw bytes from the upstream Codex SSE stream for streaming callers, surfacing any
    /// terminal `response.failed`/`error` event separately so the HTTP stream can abort cleanly.
    pub fn push_chunk_stream(
        &mut self,
        chunk: &[u8],
    ) -> Result<CodexStreamTranslation, ProviderError> {
        let chunks = self.push_chunk(chunk)?;
        Ok(CodexStreamTranslation {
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
            return Err(ProviderError::Upstream(
                "upstream Codex SSE stream ended before response.completed".to_string(),
            ));
        }
        Ok(out)
    }

    /// Flushes any unterminated trailing line or event at EOF for streaming callers.
    pub fn finish_stream(&mut self) -> Result<CodexStreamTranslation, ProviderError> {
        let chunks = self.finish()?;
        Ok(CodexStreamTranslation {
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
            return Err(ProviderError::Upstream(
                "upstream Codex SSE line exceeded maximum size limit".to_string(),
            ));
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
                return Err(ProviderError::Upstream(
                    "upstream Codex SSE event exceeded maximum size limit".to_string(),
                ));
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

    fn record_streamed_reasoning_item(&mut self, item_id: Option<&str>, output_index: Option<u64>) {
        if let Some(pos) = self.find_streamed_reasoning_index(item_id, output_index) {
            let entry = &mut self.streamed_reasoning_items[pos];
            if entry.item_id.is_none() {
                entry.item_id = item_id.map(str::to_owned);
            }
            if entry.output_index.is_none() {
                entry.output_index = output_index;
            }
            return;
        }
        if self.streamed_reasoning_items.len() >= MAX_TRACKED_REASONING_ITEMS {
            self.streamed_reasoning_items.remove(0);
        }
        self.streamed_reasoning_items.push(StreamedReasoningItem {
            item_id: item_id.map(str::to_owned),
            output_index,
        });
    }

    fn translate_event_payload(
        &mut self,
        payload: &[u8],
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let event: Value = serde_json::from_slice(payload).map_err(|_| {
            ProviderError::Upstream("upstream Codex SSE event contained malformed JSON".to_string())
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
            "response.reasoning_summary_text.delta" => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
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
                    let item_id = non_empty_str(event.get("item_id"));
                    let output_index = event.get("output_index").and_then(Value::as_u64);
                    self.record_streamed_reasoning_item(item_id, output_index);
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
                                return Err(ProviderError::Upstream(
                                    "upstream Codex stream exceeded maximum concurrent tool calls"
                                        .to_string(),
                                ));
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
                                return Err(ProviderError::Upstream(
                                    "upstream Codex stream exceeded maximum concurrent tool calls"
                                        .to_string(),
                                ));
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
                            } else if let Some(summary) = summary {
                                let text = join_reasoning_summary_parts(summary);
                                if !text.is_empty() {
                                    out.push(gemini_thought_chunk(&text));
                                }
                            }
                            if let Some(encrypted_content) =
                                item.get("encrypted_content").and_then(Value::as_str)
                                && !encrypted_content.trim().is_empty()
                                && let Some(sig) = encode_codex_reasoning_signature(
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
                                    ProviderError::Upstream(
                                        "upstream Codex function_call item missing name"
                                            .to_string(),
                                    )
                                })?;

                            let raw_args = pending
                                .as_ref()
                                .map(|p| p.arguments.as_str())
                                .filter(|s| !s.is_empty())
                                .or_else(|| item.get("arguments").and_then(Value::as_str))
                                .unwrap_or("");
                            if raw_args.len() > self.max_tool_args_bytes {
                                return Err(ProviderError::Upstream(
                            "upstream Codex function call arguments exceeded maximum size limit"
                                .to_string(),
                        ));
                            }

                            let parsed_args = if raw_args.trim().is_empty() {
                                Value::Object(Map::new())
                            } else {
                                let val: Value = serde_json::from_str(raw_args).map_err(|_| {
                                    ProviderError::Upstream(
                                "upstream Codex function call emitted malformed JSON arguments"
                                    .to_string(),
                            )
                                })?;
                                if !val.is_object() {
                                    return Err(ProviderError::Upstream(
                                "upstream Codex function call arguments must be a JSON object"
                                    .to_string(),
                            ));
                                }
                                val
                            };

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
                let finish_reason = match incomplete_reason {
                    Some("max_output_tokens") => "MAX_TOKENS",
                    Some("content_filter") => "SAFETY",
                    _ if event_type == "response.incomplete" => "MAX_TOKENS",
                    _ => "STOP",
                };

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
                    let input_tokens = usage
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let cached_tokens = usage
                        .get("input_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let output_tokens = usage
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let reasoning_tokens = usage
                        .get("output_tokens_details")
                        .and_then(|d| d.get("reasoning_tokens"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let total_tokens = usage
                        .get("total_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or_else(|| input_tokens.saturating_add(output_tokens));

                    chunk.insert(
                        "usageMetadata".to_string(),
                        json!({
                            "promptTokenCount": input_tokens,
                            "cachedContentTokenCount": cached_tokens,
                            "candidatesTokenCount": output_tokens,
                            "thoughtsTokenCount": reasoning_tokens,
                            "totalTokenCount": total_tokens
                        }),
                    );
                }

                out.push(Value::Object(chunk));
            }
            "response.failed" | "error" => {
                self.saw_terminal_event = true;
                let (mapped_status, err_json) = sanitize_codex_error_json(503, payload);
                let (error_code, error_type) = extract_safe_codex_error_fields_from_value(&event);
                let grpc_status = err_json
                    .get("error")
                    .and_then(|e| e.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or("UNAVAILABLE");
                tracing::warn!(
                    event_type,
                    mapped_status,
                    grpc_status,
                    error_code = error_code.as_deref().unwrap_or("none"),
                    error_type = error_type.as_deref().unwrap_or("none"),
                    "OpenAI Codex SSE stream reported error event"
                );
                self.terminal_error = Some(ProviderError::Upstream(format!(
                    "upstream Codex SSE stream reported {event_type} (mapped HTTP {mapped_status})"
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
            return Err(ProviderError::Upstream(
                "upstream Codex function call arguments exceeded maximum size limit".to_string(),
            ));
        }
        Ok(())
    }
}

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn join_reasoning_summary_parts(summary: &[Value]) -> String {
    let mut combined = String::new();
    let mut trailing_newlines = 0u8;
    for text in summary
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("summary_text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
    {
        if !combined.is_empty() {
            let leading_newlines = text.bytes().take_while(|&b| b == b'\n').count();
            let existing_newlines = usize::from(trailing_newlines).saturating_add(leading_newlines);
            let needed = 2usize.saturating_sub(existing_newlines);
            for _ in 0..needed {
                combined.push('\n');
            }
        }
        combined.push_str(text);
        trailing_newlines = update_trailing_newlines(trailing_newlines, text);
    }
    combined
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

fn update_trailing_newlines(prev: u8, emitted: &str) -> u8 {
    let mut count = prev;
    for b in emitted.bytes() {
        if b == b'\n' {
            count = count.saturating_add(1).min(2);
        } else {
            count = 0;
        }
    }
    count
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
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
