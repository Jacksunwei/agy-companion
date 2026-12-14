use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::Stream;
use serde_json::{Map, Value, json};

use super::dialect::{
    ChatCompletionDialect, ObservedCallCost, ResolvedChatModel, UsageCostObserver,
};
use super::reasoning::ReasoningDetailsAccumulator;
use super::response::{
    extract_safe_chat_error_fields_from_value, extract_usage_and_cost, map_chat_finish_reason,
    parse_tool_call_arguments, sanitize_chat_completion_error_json, synthesize_chat_response_id,
};
use crate::ProviderError;
use crate::http_client::format_sanitized_reqwest_error;
use crate::tool_args::ToolSchemas;
use crate::translate_common::{
    DEFAULT_MAX_SSE_EVENT_BYTES, DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
    DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES, MAX_CONCURRENT_TOOL_CALLS, format_gemini_sse_frame,
    trim_ascii_whitespace,
};

const RETAIN_BUFFER_CAPACITY_LIMIT: usize = 64 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
const MAX_TOOL_CALL_ID_BYTES: usize = 256;
const MAX_TOOL_CALL_NAME_BYTES: usize = 1024;

#[derive(Debug, Default)]
struct PendingStreamToolCall {
    id: String,
    name: String,
    arguments: String,
}

/// Bounded incremental SSE translator (`OpenAI / OpenRouter Chat Completions SSE -> Gemini SSE`).
pub struct ChatCompletionSseTranslator {
    provider_display_name: &'static str,
    thought_signature_prefix: &'static str,
    supports_reasoning_details_roundtrip: bool,
    upstream_model: String,
    canonical_model: String,
    response_id: String,
    response_id_locked: bool,
    observer: Option<Arc<dyn UsageCostObserver>>,
    pending_observed_cost: Option<ObservedCallCost>,
    cost_observed: bool,
    max_event_bytes: usize,
    max_tool_args_bytes: usize,
    max_total_tool_args_bytes: usize,
    line_buf: Vec<u8>,
    event_data: Vec<u8>,
    has_data_field: bool,
    pending_cr: bool,
    first_line_seen: bool,
    comment_line_discarded: bool,
    pending_calls: BTreeMap<u64, PendingStreamToolCall>,
    total_tool_args_bytes: usize,
    synthetic_call_seq: u64,
    reasoning_acc: ReasoningDetailsAccumulator,
    thought_sig_emitted: bool,
    emitted_any_text_or_thought: bool,
    saw_terminal_finish_reason: bool,
    saw_done: bool,
    tool_schemas: Option<Arc<ToolSchemas>>,
}

impl ChatCompletionSseTranslator {
    pub fn from_dialect<D: ChatCompletionDialect>(
        dialect: &D,
        resolved: &ResolvedChatModel,
    ) -> Self {
        Self::with_limits(
            dialect.provider_display_name(),
            dialect.synthetic_response_id_prefix(),
            dialect.thought_signature_prefix(),
            dialect.supports_reasoning_details_roundtrip(&resolved.upstream_model),
            resolved.upstream_model.clone(),
            resolved.canonical_model.clone(),
            dialect.usage_cost_observer(),
            DEFAULT_MAX_SSE_EVENT_BYTES,
            DEFAULT_MAX_TOOL_CALL_ARGS_BYTES,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_limits(
        provider_display_name: &'static str,
        response_id_prefix: &'static str,
        thought_signature_prefix: &'static str,
        supports_reasoning_details_roundtrip: bool,
        upstream_model: String,
        canonical_model: String,
        observer: Option<Arc<dyn UsageCostObserver>>,
        max_event_bytes: usize,
        max_tool_args_bytes: usize,
    ) -> Self {
        let total_cap = max_tool_args_bytes
            .saturating_mul(2)
            .min(DEFAULT_MAX_TOTAL_TOOL_CALL_ARGS_BYTES)
            .max(max_tool_args_bytes);
        Self {
            provider_display_name,
            thought_signature_prefix,
            supports_reasoning_details_roundtrip,
            upstream_model,
            canonical_model,
            response_id: synthesize_chat_response_id(response_id_prefix),
            response_id_locked: false,
            observer,
            pending_observed_cost: None,
            cost_observed: false,
            max_event_bytes,
            max_tool_args_bytes,
            max_total_tool_args_bytes: total_cap,
            line_buf: Vec::new(),
            event_data: Vec::new(),
            has_data_field: false,
            pending_cr: false,
            first_line_seen: false,
            comment_line_discarded: false,
            pending_calls: BTreeMap::new(),
            total_tool_args_bytes: 0,
            synthetic_call_seq: 0,
            reasoning_acc: ReasoningDetailsAccumulator::new(),
            thought_sig_emitted: false,
            emitted_any_text_or_thought: false,
            saw_terminal_finish_reason: false,
            saw_done: false,
            tool_schemas: None,
        }
    }

    /// Repairs stringified nested tool-call arguments against these declared schemas.
    pub fn with_tool_schemas(mut self, schemas: Arc<ToolSchemas>) -> Self {
        self.tool_schemas = (!schemas.is_empty()).then_some(schemas);
        self
    }

    /// Returns the active response ID (upstream-sanitized or synthesized).
    pub fn response_id(&self) -> &str {
        &self.response_id
    }

    /// Feeds raw bytes from the upstream Chat Completions SSE stream and returns any translated
    /// Gemini response chunks completed by this slice.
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

    /// Flushes any trailing line/event at EOF and enforces the mid-stream EOF abort contract:
    /// returns `Err(ProviderError::Upstream)` if EOF (or `[DONE]`) occurred before a terminal
    /// `finish_reason`.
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

        if !self.saw_terminal_finish_reason {
            self.pending_observed_cost = None;
            let reason = if self.saw_done {
                "received [DONE] before terminal finish_reason"
            } else {
                "ended before terminal finish_reason"
            };
            return Err(ProviderError::Upstream(format!(
                "upstream {} SSE stream {reason}",
                self.provider_display_name
            )));
        }
        self.flush_pending_observed_cost();
        Ok(out)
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
                // Ignore oversized SSE keep-alive comments without corrupting active state.
                self.line_buf = Vec::new();
                self.comment_line_discarded = true;
                return Ok(());
            }

            self.line_buf = Vec::new();
            self.event_data = Vec::new();
            self.has_data_field = false;
            return Err(ProviderError::Upstream(format!(
                "upstream {} SSE line exceeded maximum size limit",
                self.provider_display_name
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
            // OpenRouter emits `: OPENROUTER PROCESSING` keep-alive comments during warm-up.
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
                    self.provider_display_name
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
            if trimmed.is_empty() {
                Ok(())
            } else if trimmed == b"[DONE]" {
                self.saw_done = true;
                if self.saw_terminal_finish_reason {
                    self.flush_pending_observed_cost();
                }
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

    fn translate_event_payload(
        &mut self,
        payload: &[u8],
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let event: Value = serde_json::from_slice(payload).map_err(|_| {
            ProviderError::Upstream(format!(
                "upstream {} SSE event contained malformed JSON",
                self.provider_display_name
            ))
        })?;
        let Some(root) = event.as_object() else {
            return Ok(());
        };

        // Mid-stream HTTP 200 JSON error abort (zero raw body reflection).
        if root.get("error").is_some_and(|v| !v.is_null()) {
            self.pending_observed_cost = None;
            let (mapped_status, _) =
                sanitize_chat_completion_error_json(self.provider_display_name, 200, payload);
            let (error_code, error_type) = extract_safe_chat_error_fields_from_value(&event);
            tracing::warn!(
                provider = self.provider_display_name,
                mapped_status,
                error_code = error_code.as_deref().unwrap_or("none"),
                error_type = error_type.as_deref().unwrap_or("none"),
                "Chat Completions SSE stream reported mid-stream JSON error"
            );
            return Err(ProviderError::Upstream(format!(
                "upstream {} SSE stream reported error (mapped HTTP {mapped_status})",
                self.provider_display_name
            )));
        }

        // Adopt sanitized upstream `id` before the first frame locks our responseId.
        if !self.response_id_locked
            && let Some(valid_id) = root
                .get("id")
                .and_then(Value::as_str)
                .and_then(companion_core::sanitize_response_id)
        {
            self.response_id = valid_id;
        }

        let usage_pair = root.get("usage").and_then(Value::as_object).map(|u| {
            extract_usage_and_cost(
                u,
                Some(&self.response_id),
                &self.upstream_model,
                &self.canonical_model,
            )
        });

        let choice_opt = root
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_object);

        if let Some(choice) = choice_opt {
            if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
                self.handle_delta(delta, out)?;
            }

            if let Some(raw_finish) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let finish_reason =
                    match map_chat_finish_reason(raw_finish, self.provider_display_name) {
                        Ok(reason) => reason,
                        Err(err) => {
                            self.pending_observed_cost = None;
                            return Err(err);
                        }
                    };
                self.saw_terminal_finish_reason = true;

                let mut terminal_parts = self.flush_pending_tool_calls()?;
                if let Some(sig) = self.take_pending_thought_signature() {
                    if !self.emitted_any_text_or_thought
                        && let Some(first_call) = terminal_parts
                            .first_mut()
                            .and_then(Value::as_object_mut)
                            .filter(|p| p.contains_key("functionCall"))
                    {
                        first_call.insert("thoughtSignature".to_string(), Value::String(sig));
                    } else {
                        terminal_parts.insert(
                            0,
                            json!({
                                "text": "",
                                "thought": true,
                                "thoughtSignature": sig,
                            }),
                        );
                    }
                }

                let mut candidate = Map::new();
                let has_terminal_parts = !terminal_parts.is_empty();
                if has_terminal_parts {
                    candidate.insert(
                        "content".to_string(),
                        json!({
                            "role": "model",
                            "parts": terminal_parts,
                        }),
                    );
                }
                candidate.insert(
                    "finishReason".to_string(),
                    Value::String(finish_reason.to_string()),
                );
                candidate.insert("index".to_string(), json!(0));

                let mut chunk = Map::new();
                chunk.insert(
                    "candidates".to_string(),
                    Value::Array(vec![Value::Object(candidate)]),
                );
                chunk.insert(
                    "responseId".to_string(),
                    Value::String(self.response_id.clone()),
                );
                let trailing_usage = if has_terminal_parts {
                    // Emit usageMetadata in a separate compact frame so oversized (> 2 MiB)
                    // terminal thoughtSignature payloads never cause SseUsageTracker to drop it.
                    usage_pair
                } else {
                    if let Some((gemini_usage, observed)) = usage_pair {
                        chunk.insert("usageMetadata".to_string(), gemini_usage);
                        self.pending_observed_cost = Some(observed);
                    }
                    None
                };
                self.response_id_locked = true;
                out.push(Value::Object(chunk));
                if let Some((gemini_usage, observed)) = trailing_usage {
                    self.pending_observed_cost = Some(observed);
                    out.push(json!({
                        "usageMetadata": gemini_usage,
                        "responseId": self.response_id,
                    }));
                }
                return Ok(());
            }
        }

        // Handle post-`finish_reason` `choices: []` + `usage` chunk (or standalone usage chunk)
        // cleanly without duplicating `finishReason`.
        if let Some((gemini_usage, observed)) = usage_pair {
            self.pending_observed_cost = Some(observed);
            self.response_id_locked = true;
            out.push(json!({
                "usageMetadata": gemini_usage,
                "responseId": self.response_id,
            }));
        }

        Ok(())
    }

    fn handle_delta(
        &mut self,
        delta: &Map<String, Value>,
        out: &mut Vec<Value>,
    ) -> Result<(), ProviderError> {
        let mut emitted_thought_from_details = false;
        if let Some(details) = delta.get("reasoning_details").and_then(Value::as_array) {
            if !details.is_empty() {
                self.thought_sig_emitted = false;
            }
            for text in self.reasoning_acc.push_details(details) {
                emitted_thought_from_details = true;
                self.emitted_any_text_or_thought = true;
                self.response_id_locked = true;
                out.push(json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [{ "text": text, "thought": true }]
                        },
                        "index": 0
                    }],
                    "responseId": self.response_id,
                }));
            }
        }

        if !emitted_thought_from_details
            && let Some(plain_reasoning) = delta
                .get("reasoning")
                .or_else(|| delta.get("reasoning_content"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            self.emitted_any_text_or_thought = true;
            self.response_id_locked = true;
            out.push(json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "text": plain_reasoning, "thought": true }]
                    },
                    "index": 0
                }],
                "responseId": self.response_id,
            }));
        }

        if let Some(content) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(sig) = self.take_pending_thought_signature() {
                self.response_id_locked = true;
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
                    }],
                    "responseId": self.response_id,
                }));
            }
            self.emitted_any_text_or_thought = true;
            self.response_id_locked = true;
            out.push(json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "text": content }]
                    },
                    "index": 0
                }],
                "responseId": self.response_id,
            }));
        }

        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in tool_calls {
                let Some(tc_obj) = tc.as_object() else {
                    continue;
                };
                let index = tc_obj.get("index").and_then(Value::as_u64).unwrap_or(0);
                if !self.pending_calls.contains_key(&index)
                    && self.pending_calls.len() >= MAX_CONCURRENT_TOOL_CALLS
                {
                    return Err(ProviderError::Upstream(format!(
                        "upstream {} stream exceeded maximum concurrent tool calls",
                        self.provider_display_name
                    )));
                }

                let incoming_args = tc_obj
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or("");

                let current_len = self
                    .pending_calls
                    .get(&index)
                    .map_or(0, |c| c.arguments.len());
                self.check_args_budget(current_len, incoming_args.len())?;

                let entry = self.pending_calls.entry(index).or_default();
                if let Some(id) = tc_obj
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if id.len() > MAX_TOOL_CALL_ID_BYTES {
                        return Err(ProviderError::Upstream(format!(
                            "upstream {} tool call id exceeded maximum size limit",
                            self.provider_display_name
                        )));
                    }
                    entry.id = id.to_string();
                }
                if let Some(name) = tc_obj
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if entry.name.is_empty() {
                        if name.len() > MAX_TOOL_CALL_NAME_BYTES {
                            return Err(ProviderError::Upstream(format!(
                                "upstream {} tool call name exceeded maximum size limit",
                                self.provider_display_name
                            )));
                        }
                        entry.name = name.to_string();
                    } else if entry.name != name {
                        if entry.name.len().saturating_add(name.len()) > MAX_TOOL_CALL_NAME_BYTES {
                            return Err(ProviderError::Upstream(format!(
                                "upstream {} tool call name exceeded maximum size limit",
                                self.provider_display_name
                            )));
                        }
                        entry.name.push_str(name);
                    }
                }
                if !incoming_args.is_empty() {
                    entry.arguments.push_str(incoming_args);
                    self.total_tool_args_bytes = self
                        .total_tool_args_bytes
                        .saturating_add(incoming_args.len());
                }
            }
        }

        Ok(())
    }

    fn flush_pending_tool_calls(&mut self) -> Result<Vec<Value>, ProviderError> {
        let calls = std::mem::take(&mut self.pending_calls);
        self.total_tool_args_bytes = 0;

        let mut parts = Vec::with_capacity(calls.len());
        for (_idx, call) in calls {
            let name = call.name.trim();
            if name.is_empty() {
                return Err(ProviderError::Upstream(format!(
                    "upstream {} tool call missing function name",
                    self.provider_display_name
                )));
            }
            let mut args = parse_tool_call_arguments(&call.arguments, self.provider_display_name)?;
            if let Some(schemas) = &self.tool_schemas {
                args = schemas.repair(name, args);
            }
            let call_id = if !call.id.is_empty() {
                call.id
            } else {
                self.synthetic_call_seq = self.synthetic_call_seq.wrapping_add(1);
                format!("call_out_{}", self.synthetic_call_seq)
            };

            parts.push(json!({
                "functionCall": {
                    "id": call_id,
                    "name": name,
                    "args": args,
                }
            }));
        }
        Ok(parts)
    }

    fn take_pending_thought_signature(&mut self) -> Option<String> {
        if !self.supports_reasoning_details_roundtrip
            || self.thought_sig_emitted
            || self.reasoning_acc.is_empty()
        {
            return None;
        }
        self.thought_sig_emitted = true;
        self.reasoning_acc
            .encode_signature(self.thought_signature_prefix)
    }

    fn flush_pending_observed_cost(&mut self) {
        if self.cost_observed {
            return;
        }
        if let Some(observed) = self.pending_observed_cost.take() {
            self.cost_observed = true;
            if let Some(ref observer) = self.observer {
                observer.on_call_usage(observed);
            }
        }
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
                self.provider_display_name
            )));
        }
        Ok(())
    }
}

/// Streaming adapter converting an upstream `reqwest` byte stream into Gemini SSE `Bytes` frames.
pub(crate) struct ChatCompletionSseByteStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: ChatCompletionSseTranslator,
    provider_display_name: &'static str,
    buffered_frames: VecDeque<Bytes>,
    inner_done: bool,
    failed: bool,
}

impl ChatCompletionSseByteStream {
    pub(crate) fn new(
        inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        translator: ChatCompletionSseTranslator,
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

impl Stream for ChatCompletionSseByteStream {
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
                            match format_gemini_sse_frame(&item) {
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
                Poll::Ready(Some(Err(err))) => {
                    this.failed = true;
                    let sanitized = format_sanitized_reqwest_error(&err.without_url());
                    return Poll::Ready(Some(Err(ProviderError::Upstream(format!(
                        "upstream {} stream transport error: {sanitized}",
                        this.provider_display_name
                    )))));
                }
                Poll::Ready(None) => {
                    this.inner_done = true;
                    match this.translator.finish() {
                        Ok(trailing) => {
                            for item in trailing {
                                match format_gemini_sse_frame(&item) {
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
