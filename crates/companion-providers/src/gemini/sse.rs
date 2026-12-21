use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::Stream;
use serde_json::{Map, Value};

use super::response::{contains_thought_signature_key, wrap_gemini_response_value};
use super::sanitize_reqwest_error;
use crate::ProviderError;
use crate::translate_common::trim_ascii_whitespace;

/// Maximum per-event byte buffer before transitioning non-signature SSE events to raw passthru.
pub const MAX_GEMINI_SSE_PARSE_BYTES: usize = 16 * 1024 * 1024;

/// Event payload threshold (`1 MiB`) above which rewritten SSE events carrying `usageMetadata`
/// split `usageMetadata` into a compact trailing frame so `SseUsageTracker` (`2 MiB` cap) never
/// drops token telemetry on large `thoughtSignature` chunks.
pub const GEMINI_SSE_USAGE_SPLIT_THRESHOLD_BYTES: usize = 1024 * 1024;

const RETAIN_BUFFER_CAPACITY_LIMIT: usize = 64 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Selective-mutation incremental Gemini SSE translator:
/// - Zero-copy raw pass-through when `thoughtSignature` / `thought_signature` is absent.
/// - Wraps AI Studio `thoughtSignature` values as `base64(prefix + raw_bytes)` when present.
/// - Splits `usageMetadata` into a compact trailing SSE frame when rewritten events exceed `1 MiB`.
/// - Falls back to raw streaming pass-through on `> 16 MiB` events without `thoughtSignature`.
#[derive(Debug)]
pub struct GeminiSseTranslator {
    thought_signature_prefix: &'static str,
    max_parse_bytes: usize,
    usage_split_threshold_bytes: usize,
    raw_event_bytes: Vec<u8>,
    line_buf: Vec<u8>,
    event_data: Vec<u8>,
    has_data_field: bool,
    pending_cr: bool,
    pending_cr_was_rewritten_flush: bool,
    first_line_seen: bool,
    passthru_until_blank_line: bool,
    passthru_line_empty: bool,
}

impl GeminiSseTranslator {
    pub fn new(thought_signature_prefix: &'static str) -> Self {
        Self::with_limits(
            thought_signature_prefix,
            MAX_GEMINI_SSE_PARSE_BYTES,
            GEMINI_SSE_USAGE_SPLIT_THRESHOLD_BYTES,
        )
    }

    pub fn with_limits(
        thought_signature_prefix: &'static str,
        max_parse_bytes: usize,
        usage_split_threshold_bytes: usize,
    ) -> Self {
        Self {
            thought_signature_prefix,
            max_parse_bytes,
            usage_split_threshold_bytes,
            raw_event_bytes: Vec::new(),
            line_buf: Vec::new(),
            event_data: Vec::new(),
            has_data_field: false,
            pending_cr: false,
            pending_cr_was_rewritten_flush: false,
            first_line_seen: false,
            passthru_until_blank_line: false,
            passthru_line_empty: true,
        }
    }

    /// Feeds raw upstream bytes into the SSE translator and returns any completed output frames.
    pub fn push_chunk(&mut self, mut chunk: &[u8]) -> Result<Vec<Bytes>, ProviderError> {
        let mut out = Vec::new();
        while !chunk.is_empty() {
            if self.pending_cr {
                self.pending_cr = false;
                let was_rewritten = self.pending_cr_was_rewritten_flush;
                self.pending_cr_was_rewritten_flush = false;
                if chunk[0] == b'\n' {
                    chunk = &chunk[1..];
                    if !was_rewritten {
                        if self.passthru_until_blank_line || self.raw_event_bytes.is_empty() {
                            out.push(Bytes::from_static(b"\n"));
                        } else if self.raw_event_bytes.len() < self.max_parse_bytes {
                            self.raw_event_bytes.push(b'\n');
                        } else if contains_thought_signature_key(&self.raw_event_bytes) {
                            self.reset_buffers();
                            return Err(ProviderError::Upstream(
                                "upstream Gemini SSE event exceeded maximum parse size limit"
                                    .to_string(),
                            ));
                        } else {
                            let line_empty = self.line_buf.is_empty();
                            self.transition_to_passthru(line_empty, &mut out);
                            out.push(Bytes::from_static(b"\n"));
                            self.passthru_line_empty = true;
                        }
                    }
                    continue;
                }
            }

            if self.passthru_until_blank_line {
                match chunk.iter().position(|&b| b == b'\n' || b == b'\r') {
                    Some(delim_idx) => {
                        let (delim_len, is_bare_cr_at_end) = if chunk[delim_idx] == b'\r' {
                            if chunk.get(delim_idx + 1) == Some(&b'\n') {
                                (2, false)
                            } else if delim_idx + 1 == chunk.len() {
                                (1, true)
                            } else {
                                (1, false)
                            }
                        } else {
                            (1, false)
                        };
                        let slice = &chunk[..delim_idx + delim_len];
                        if delim_idx > 0 {
                            self.passthru_line_empty = false;
                        }
                        out.push(Bytes::copy_from_slice(slice));
                        if self.passthru_line_empty {
                            self.passthru_until_blank_line = false;
                            self.passthru_line_empty = true;
                        } else {
                            self.passthru_line_empty = true;
                        }
                        if is_bare_cr_at_end {
                            self.pending_cr = true;
                            self.pending_cr_was_rewritten_flush = false;
                        }
                        chunk = &chunk[delim_idx + delim_len..];
                    }
                    None => {
                        self.passthru_line_empty = false;
                        out.push(Bytes::copy_from_slice(chunk));
                        break;
                    }
                }
                continue;
            }

            match chunk.iter().position(|&b| b == b'\n' || b == b'\r') {
                Some(delim_idx) => {
                    let segment = &chunk[..delim_idx];
                    let (delim_len, is_bare_cr_at_end) = if chunk[delim_idx] == b'\r' {
                        if chunk.get(delim_idx + 1) == Some(&b'\n') {
                            (2, false)
                        } else if delim_idx + 1 == chunk.len() {
                            (1, true)
                        } else {
                            (1, false)
                        }
                    } else {
                        (1, false)
                    };
                    let raw_line_with_delim = &chunk[..delim_idx + delim_len];

                    if self
                        .raw_event_bytes
                        .len()
                        .saturating_add(raw_line_with_delim.len())
                        > self.max_parse_bytes
                    {
                        let remaining = self
                            .max_parse_bytes
                            .saturating_sub(self.raw_event_bytes.len());
                        let take = segment.len().min(remaining);
                        self.raw_event_bytes.extend_from_slice(&segment[..take]);
                        if contains_thought_signature_key(&self.raw_event_bytes) {
                            self.reset_buffers();
                            return Err(ProviderError::Upstream(
                                "upstream Gemini SSE event exceeded maximum parse size limit"
                                    .to_string(),
                            ));
                        }
                        let line_empty = self.line_buf.is_empty() && take == 0;
                        self.transition_to_passthru(line_empty, &mut out);
                        chunk = &chunk[take..];
                        continue;
                    }

                    self.raw_event_bytes.extend_from_slice(raw_line_with_delim);
                    self.line_buf.extend_from_slice(segment);
                    let was_rewritten = self.finish_line(&mut out)?;
                    if is_bare_cr_at_end {
                        self.pending_cr = true;
                        self.pending_cr_was_rewritten_flush = was_rewritten;
                    }
                    chunk = &chunk[delim_idx + delim_len..];
                }
                None => {
                    if self.raw_event_bytes.len().saturating_add(chunk.len()) > self.max_parse_bytes
                    {
                        let remaining = self
                            .max_parse_bytes
                            .saturating_sub(self.raw_event_bytes.len());
                        self.raw_event_bytes.extend_from_slice(&chunk[..remaining]);
                        if contains_thought_signature_key(&self.raw_event_bytes) {
                            self.reset_buffers();
                            return Err(ProviderError::Upstream(
                                "upstream Gemini SSE event exceeded maximum parse size limit"
                                    .to_string(),
                            ));
                        }
                        let line_empty = self.line_buf.is_empty() && remaining == 0;
                        self.transition_to_passthru(line_empty, &mut out);
                        chunk = &chunk[remaining..];
                        continue;
                    }

                    self.raw_event_bytes.extend_from_slice(chunk);
                    self.line_buf.extend_from_slice(chunk);
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Flushes any trailing unterminated line or event at EOF.
    pub fn finish(&mut self) -> Result<Vec<Bytes>, ProviderError> {
        let mut out = Vec::new();
        self.pending_cr = false;
        self.pending_cr_was_rewritten_flush = false;
        if self.passthru_until_blank_line {
            if !self.raw_event_bytes.is_empty() {
                out.push(Bytes::from(std::mem::take(&mut self.raw_event_bytes)));
            }
            self.passthru_until_blank_line = false;
            self.passthru_line_empty = true;
            return Ok(out);
        }
        if !self.line_buf.is_empty() {
            let line = std::mem::take(&mut self.line_buf);
            let _ = self.process_line(&line, &mut out)?;
        }
        if !self.raw_event_bytes.is_empty() {
            let _ = self.flush_event(&mut out)?;
        }
        Ok(out)
    }

    fn reset_buffers(&mut self) {
        self.raw_event_bytes = Vec::new();
        self.line_buf = Vec::new();
        self.event_data = Vec::new();
        self.has_data_field = false;
    }

    fn transition_to_passthru(&mut self, line_empty: bool, out: &mut Vec<Bytes>) {
        self.passthru_until_blank_line = true;
        self.passthru_line_empty = line_empty;
        self.line_buf = Vec::new();
        self.event_data = Vec::new();
        self.has_data_field = false;
        if !self.raw_event_bytes.is_empty() {
            out.push(Bytes::from(std::mem::take(&mut self.raw_event_bytes)));
        }
    }

    fn finish_line(&mut self, out: &mut Vec<Bytes>) -> Result<bool, ProviderError> {
        let mut line = std::mem::take(&mut self.line_buf);
        let res = self.process_line(&line, out);
        if line.capacity() <= RETAIN_BUFFER_CAPACITY_LIMIT {
            line.clear();
            self.line_buf = line;
        }
        res
    }

    fn process_line(
        &mut self,
        raw_line: &[u8],
        out: &mut Vec<Bytes>,
    ) -> Result<bool, ProviderError> {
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
            return Ok(false);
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
            if self.has_data_field {
                self.event_data.push(b'\n');
            }
            self.event_data.extend_from_slice(field_value);
            self.has_data_field = true;
        }

        Ok(false)
    }

    fn flush_event(&mut self, out: &mut Vec<Bytes>) -> Result<bool, ProviderError> {
        let had_data = self.has_data_field;
        self.has_data_field = false;

        let mut raw = std::mem::take(&mut self.raw_event_bytes);
        let mut data = std::mem::take(&mut self.event_data);

        let res = if raw.is_empty() {
            Ok(false)
        } else if !had_data || data.is_empty() || !contains_thought_signature_key(&data) {
            out.push(Bytes::from(std::mem::take(&mut raw)));
            Ok(false)
        } else {
            let trimmed = trim_ascii_whitespace(&data);
            if trimmed.is_empty() || trimmed == b"[DONE]" {
                out.push(Bytes::from(std::mem::take(&mut raw)));
                Ok(false)
            } else {
                match serde_json::from_slice::<Value>(trimmed) {
                    Err(_) => {
                        out.push(Bytes::from(std::mem::take(&mut raw)));
                        Ok(false)
                    }
                    Ok(mut value) => {
                        let rewrote_any_signature =
                            wrap_gemini_response_value(&mut value, self.thought_signature_prefix);
                        let json_bytes = serde_json::to_vec(&value).map_err(|_| {
                            ProviderError::Upstream(
                                "failed to serialize rewritten Gemini SSE event".to_string(),
                            )
                        })?;

                        if !rewrote_any_signature
                            && json_bytes.len() <= self.usage_split_threshold_bytes
                        {
                            out.push(Bytes::from(std::mem::take(&mut raw)));
                            Ok(false)
                        } else if json_bytes.len() > self.usage_split_threshold_bytes
                            && let Some((candidate_frame, usage_frame)) =
                                split_usage_metadata_frames(&mut value)?
                        {
                            out.push(candidate_frame);
                            out.push(usage_frame);
                            Ok(true)
                        } else {
                            out.push(format_sse_data_frame(&json_bytes));
                            Ok(true)
                        }
                    }
                }
            }
        };

        if raw.capacity() <= RETAIN_BUFFER_CAPACITY_LIMIT {
            raw.clear();
            self.raw_event_bytes = raw;
        }
        if data.capacity() <= RETAIN_BUFFER_CAPACITY_LIMIT {
            data.clear();
            self.event_data = data;
        }
        res
    }
}

fn format_sse_data_frame(json_bytes: &[u8]) -> Bytes {
    let mut frame = Vec::with_capacity(json_bytes.len().saturating_add(8));
    frame.extend_from_slice(b"data: ");
    frame.extend_from_slice(json_bytes);
    frame.extend_from_slice(b"\n\n");
    Bytes::from(frame)
}

fn split_usage_metadata_frames(value: &mut Value) -> Result<Option<(Bytes, Bytes)>, ProviderError> {
    let Some(obj) = value.as_object_mut() else {
        return Ok(None);
    };

    let usage = if obj.get("usageMetadata").is_some_and(|v| !v.is_null()) {
        obj.remove("usageMetadata")
    } else if let Some(resp_obj) = obj.get_mut("response").and_then(Value::as_object_mut)
        && resp_obj.get("usageMetadata").is_some_and(|v| !v.is_null())
    {
        resp_obj.remove("usageMetadata")
    } else {
        None
    };

    let Some(usage_val) = usage else {
        return Ok(None);
    };

    let response_id = obj
        .get("responseId")
        .and_then(Value::as_str)
        .or_else(|| {
            obj.get("response")
                .and_then(Value::as_object)
                .and_then(|r| r.get("responseId"))
                .and_then(Value::as_str)
        })
        .map(str::to_string);

    let candidate_json = serde_json::to_vec(obj).map_err(|_| {
        ProviderError::Upstream("failed to serialize rewritten Gemini SSE event".to_string())
    })?;

    let mut usage_map = Map::new();
    if let Some(resp_id) = response_id {
        usage_map.insert("responseId".to_string(), Value::String(resp_id));
    }
    usage_map.insert("usageMetadata".to_string(), usage_val);
    let usage_json = serde_json::to_vec(&usage_map).map_err(|_| {
        ProviderError::Upstream("failed to serialize Gemini SSE usageMetadata frame".to_string())
    })?;

    Ok(Some((
        format_sse_data_frame(&candidate_json),
        format_sse_data_frame(&usage_json),
    )))
}

/// Async byte stream wrapping a raw upstream Gemini SSE byte stream through [`GeminiSseTranslator`].
pub(crate) struct GeminiSseByteStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    translator: GeminiSseTranslator,
    buffered_frames: VecDeque<Bytes>,
    inner_done: bool,
    failed: bool,
}

impl GeminiSseByteStream {
    pub(crate) fn new(
        inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        translator: GeminiSseTranslator,
    ) -> Self {
        Self {
            inner,
            translator,
            buffered_frames: VecDeque::new(),
            inner_done: false,
            failed: false,
        }
    }
}

impl Stream for GeminiSseByteStream {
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
                    Ok(frames) => this.buffered_frames.extend(frames),
                    Err(err) => {
                        this.failed = true;
                        return Poll::Ready(Some(Err(err)));
                    }
                },
                Poll::Ready(Some(Err(req_err))) => {
                    this.failed = true;
                    return Poll::Ready(Some(Err(sanitize_reqwest_error(req_err))));
                }
                Poll::Ready(None) => {
                    this.inner_done = true;
                    match this.translator.finish() {
                        Ok(frames) => this.buffered_frames.extend(frames),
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
