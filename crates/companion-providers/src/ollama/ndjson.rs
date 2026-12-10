use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::Stream;

use super::provider::sanitize_ollama_reqwest_error;
use super::translate::{
    OllamaNdjsonTranslator, OllamaStreamTranslation, sanitized_502_sse_error_frame,
};
use crate::ProviderError;
use crate::translate_common::format_gemini_sse_frame;

pub const DEFAULT_MAX_NDJSON_LINE_BYTES: usize = 2 * 1024 * 1024;
const RETAIN_BUFFER_CAPACITY_LIMIT: usize = 64 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

#[derive(Debug)]
pub struct NdjsonLineDecoder {
    max_line_bytes: usize,
    line_buf: Vec<u8>,
    pending_cr: bool,
    first_line_seen: bool,
    failed: bool,
}

impl Default for NdjsonLineDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl NdjsonLineDecoder {
    pub fn new() -> Self {
        Self::with_max_line_bytes(DEFAULT_MAX_NDJSON_LINE_BYTES)
    }

    pub fn with_max_line_bytes(max_line_bytes: usize) -> Self {
        Self {
            max_line_bytes: max_line_bytes.max(1),
            line_buf: Vec::new(),
            pending_cr: false,
            first_line_seen: false,
            failed: false,
        }
    }

    fn finalize_line_bytes(&mut self, mut line: Vec<u8>) -> Option<Bytes> {
        if !self.first_line_seen {
            self.first_line_seen = true;
            if line.starts_with(&UTF8_BOM) {
                line.drain(..UTF8_BOM.len());
            }
        }
        let start = line
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(line.len());
        let end = line
            .iter()
            .rposition(|b| !b.is_ascii_whitespace())
            .map_or(start, |idx| idx + 1);
        if start >= end {
            None
        } else if start == 0 && end == line.len() {
            Some(Bytes::from(line))
        } else {
            Some(Bytes::copy_from_slice(&line[start..end]))
        }
    }

    pub fn push_chunk_into(
        &mut self,
        mut chunk: &[u8],
        out: &mut VecDeque<Result<Bytes, ProviderError>>,
    ) {
        if self.failed {
            return;
        }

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
                    if self.line_buf.len().saturating_add(segment.len()) > self.max_line_bytes {
                        self.line_buf.clear();
                        self.failed = true;
                        out.push_back(Err(ProviderError::Upstream(
                            "upstream Ollama NDJSON line exceeded maximum size limit".to_string(),
                        )));
                        return;
                    }
                    self.line_buf.extend_from_slice(segment);
                    let completed = std::mem::take(&mut self.line_buf);
                    if completed.capacity() > RETAIN_BUFFER_CAPACITY_LIMIT {
                        self.line_buf = Vec::new();
                    }
                    if let Some(line) = self.finalize_line_bytes(completed) {
                        out.push_back(Ok(line));
                    }
                    if delim == b'\r' {
                        self.pending_cr = true;
                    }
                    chunk = &chunk[delim_idx + 1..];
                }
                None => {
                    if self.line_buf.len().saturating_add(chunk.len()) > self.max_line_bytes {
                        self.line_buf.clear();
                        self.failed = true;
                        out.push_back(Err(ProviderError::Upstream(
                            "upstream Ollama NDJSON line exceeded maximum size limit".to_string(),
                        )));
                        return;
                    }
                    self.line_buf.extend_from_slice(chunk);
                    break;
                }
            }
        }
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<Bytes>, ProviderError> {
        let mut queue = VecDeque::new();
        self.push_chunk_into(chunk, &mut queue);
        let mut out = Vec::with_capacity(queue.len());
        for item in queue {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn finish(&mut self) -> Result<Option<Bytes>, ProviderError> {
        self.pending_cr = false;
        if self.failed {
            self.line_buf.clear();
            return Ok(None);
        }
        if self.line_buf.is_empty() {
            return Ok(None);
        }
        let trailing = std::mem::take(&mut self.line_buf);
        Ok(self.finalize_line_bytes(trailing))
    }
}

pub struct NdjsonByteStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    decoder: NdjsonLineDecoder,
    buffered: VecDeque<Result<Bytes, ProviderError>>,
    inner_done: bool,
    failed: bool,
}

impl NdjsonByteStream {
    pub fn new(inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>) -> Self {
        Self::with_max_line_bytes(inner, DEFAULT_MAX_NDJSON_LINE_BYTES)
    }

    pub fn with_max_line_bytes(
        inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
        max_line_bytes: usize,
    ) -> Self {
        Self {
            inner,
            decoder: NdjsonLineDecoder::with_max_line_bytes(max_line_bytes),
            buffered: VecDeque::new(),
            inner_done: false,
            failed: false,
        }
    }
}

impl Stream for NdjsonByteStream {
    type Item = Result<Bytes, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        loop {
            if let Some(item) = this.buffered.pop_front() {
                if item.is_err() {
                    this.failed = true;
                }
                return Poll::Ready(Some(item));
            }
            if this.failed || this.inner_done {
                return Poll::Ready(None);
            }

            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    this.decoder.push_chunk_into(&chunk, &mut this.buffered);
                }
                Poll::Ready(Some(Err(req_err))) => {
                    this.failed = true;
                    return Poll::Ready(Some(Err(sanitize_ollama_reqwest_error(req_err))));
                }
                Poll::Ready(None) => {
                    this.inner_done = true;
                    match this.decoder.finish() {
                        Ok(Some(line)) => this.buffered.push_back(Ok(line)),
                        Ok(None) => {}
                        Err(err) => {
                            this.failed = true;
                            this.buffered.push_back(Err(err));
                        }
                    }
                }
            }
        }
    }
}

pub struct NdjsonToGeminiSseStream {
    ndjson: NdjsonByteStream,
    translator: OllamaNdjsonTranslator,
    queued: VecDeque<Result<Bytes, ProviderError>>,
    terminal: bool,
    yield_before_err: bool,
}

impl NdjsonToGeminiSseStream {
    pub fn new(ndjson: NdjsonByteStream, translator: OllamaNdjsonTranslator) -> Self {
        Self {
            ndjson,
            translator,
            queued: VecDeque::new(),
            terminal: false,
            yield_before_err: false,
        }
    }

    fn enqueue_sanitized_error(&mut self, err: ProviderError) {
        self.terminal = true;
        if let Ok(frame) = sanitized_502_sse_error_frame() {
            self.queued.push_back(Ok(frame));
        }
        self.queued.push_back(Err(err));
    }
}

impl Stream for NdjsonToGeminiSseStream {
    type Item = Result<Bytes, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        loop {
            if this.yield_before_err && matches!(this.queued.front(), Some(Err(_))) {
                this.yield_before_err = false;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if let Some(item) = this.queued.pop_front() {
                if item.is_ok() && matches!(this.queued.front(), Some(Err(_))) {
                    this.yield_before_err = true;
                }
                return Poll::Ready(Some(item));
            }
            if this.terminal {
                return Poll::Ready(None);
            }

            match Pin::new(&mut this.ndjson).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(line))) => match this.translator.push_line(&line) {
                    Ok(OllamaStreamTranslation {
                        chunks,
                        terminal_error,
                    }) => {
                        for chunk in chunks {
                            match format_gemini_sse_frame(&chunk) {
                                Ok(frame) => this.queued.push_back(Ok(frame)),
                                Err(err) => {
                                    this.terminal = true;
                                    this.queued.push_back(Err(err));
                                    break;
                                }
                            }
                        }
                        if let Some(err) = terminal_error {
                            this.terminal = true;
                            this.queued.push_back(Err(err));
                        }
                    }
                    Err(err) => {
                        this.enqueue_sanitized_error(err);
                    }
                },
                Poll::Ready(Some(Err(err))) => {
                    this.enqueue_sanitized_error(err);
                }
                Poll::Ready(None) => {
                    this.terminal = true;
                    match this.translator.finish() {
                        Ok(chunks) => {
                            for chunk in chunks {
                                match format_gemini_sse_frame(&chunk) {
                                    Ok(frame) => this.queued.push_back(Ok(frame)),
                                    Err(err) => {
                                        this.queued.push_back(Err(err));
                                        break;
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            this.enqueue_sanitized_error(err);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use serde_json::Value;

    use super::*;

    #[test]
    fn decodes_split_utf8_and_split_crlf_chunks_preserving_line_boundaries() {
        let mut decoder = NdjsonLineDecoder::new();
        let line1 = "{\"message\":{\"content\":\"🌍 世界 café\"}}";
        let line2 = "{\"done\":true}";
        let mut payload = Vec::new();
        payload.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        payload.extend_from_slice(line1.as_bytes());
        payload.extend_from_slice(b"\r\n");
        payload.extend_from_slice(line2.as_bytes());
        payload.extend_from_slice(b"\r\n");

        let mut decoded = Vec::new();
        for chunk in payload.chunks(3) {
            for item in decoder.push_chunk(chunk).expect("push chunk") {
                decoded.push(String::from_utf8(item.to_vec()).expect("utf8"));
            }
        }
        if let Some(last) = decoder.finish().expect("finish") {
            decoded.push(String::from_utf8(last.to_vec()).expect("utf8"));
        }

        assert_eq!(decoded, vec![line1.to_string(), line2.to_string()]);
    }

    #[test]
    fn skips_blank_lines_and_flushes_trailing_partial_line_on_eof() {
        let mut decoder = NdjsonLineDecoder::new();
        let first = decoder
            .push_chunk(b"\n\n  \r\n{\"a\":1}\n\n{\"b\":2}")
            .expect("push");
        assert_eq!(first, vec![Bytes::from_static(b"{\"a\":1}")]);
        let tail = decoder.finish().expect("finish");
        assert_eq!(tail, Some(Bytes::from_static(b"{\"b\":2}")));
    }

    #[test]
    fn rejects_oversized_line_immediately_and_preserves_preceding_valid_line() {
        let mut decoder = NdjsonLineDecoder::with_max_line_bytes(32);
        let mut out = VecDeque::new();
        decoder.push_chunk_into(
            b"{\"ok\":true}\n{\"too_long\":\"012345678901234567890123456789\"",
            &mut out,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(
            out.pop_front().unwrap().expect("first line ok"),
            Bytes::from_static(b"{\"ok\":true}")
        );
        assert!(matches!(
            out.pop_front().unwrap(),
            Err(ProviderError::Upstream(_))
        ));
    }

    #[tokio::test]
    async fn midstream_ndjson_error_emits_sse_error_frame_then_err() {
        let chunks = vec![
            Ok(Bytes::from_static(
                b"{\"model\":\"kimi-k3.1-pro\",\"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"done\":false}\n",
            )),
            Ok(Bytes::from_static(
                b"{\"error\":\"model runner stopped unexpectedly\"}\n",
            )),
        ];
        let ndjson = NdjsonByteStream::new(Box::pin(futures_util::stream::iter(chunks)));
        let translator =
            OllamaNdjsonTranslator::with_response_id("kimi-k3.1-pro", "agyc-ollama-test".into());
        let mut sse = NdjsonToGeminiSseStream::new(ndjson, translator);

        let first = sse.next().await.expect("first item").expect("first ok");
        let first_str = std::str::from_utf8(&first).unwrap();
        assert!(first_str.starts_with("data: ") && first_str.ends_with("\n\n"));
        let first_val: Value = serde_json::from_str(&first_str[6..first_str.len() - 2]).unwrap();
        assert_eq!(
            first_val["candidates"][0]["content"]["parts"][0]["text"],
            "hi"
        );

        let second = sse
            .next()
            .await
            .expect("second item")
            .expect("sse error frame ok");
        let second_str = std::str::from_utf8(&second).unwrap();
        let second_val: Value = serde_json::from_str(&second_str[6..second_str.len() - 2]).unwrap();
        assert_eq!(second_val["error"]["code"], 502);
        assert!(!second_str.contains("model runner stopped"));

        let third = sse.next().await.expect("third item");
        assert!(matches!(third, Err(ProviderError::Upstream(_))));

        assert!(sse.next().await.is_none());
    }

    #[tokio::test]
    async fn premature_eof_without_done_emits_sse_error_then_err() {
        let chunks = vec![Ok(Bytes::from_static(
            b"{\"model\":\"kimi-k3.1-pro\",\"message\":{\"role\":\"assistant\",\"content\":\"partial\"},\"done\":false}\n",
        ))];
        let ndjson = NdjsonByteStream::new(Box::pin(futures_util::stream::iter(chunks)));
        let translator =
            OllamaNdjsonTranslator::with_response_id("kimi-k3.1-pro", "agyc-ollama-test".into());
        let mut sse = NdjsonToGeminiSseStream::new(ndjson, translator);

        let _ = sse.next().await.expect("first").expect("ok");
        let err_frame = sse.next().await.expect("second").expect("sse error frame");
        let err_str = std::str::from_utf8(&err_frame).unwrap();
        let err_val: Value = serde_json::from_str(&err_str[6..err_str.len() - 2]).unwrap();
        assert_eq!(err_val["error"]["code"], 502);

        let terminal = sse.next().await.expect("third");
        assert!(matches!(terminal, Err(ProviderError::Upstream(_))));
        assert!(sse.next().await.is_none());
    }

    #[test]
    fn yields_pending_with_wakeup_between_sanitized_error_frame_and_terminal_err() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::{Context, Poll, Wake, Waker};

        struct FlagWaker(AtomicBool);
        impl Wake for FlagWaker {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::SeqCst);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let chunks = vec![Ok(Bytes::from_static(
            b"{\"error\":\"secret upstream trace\"}\n",
        ))];
        let ndjson = NdjsonByteStream::new(Box::pin(futures_util::stream::iter(chunks)));
        let translator =
            OllamaNdjsonTranslator::with_response_id("kimi-k3.1-pro", "agyc-ollama-test".into());
        let mut sse = NdjsonToGeminiSseStream::new(ndjson, translator);

        let flag = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);

        let first = Pin::new(&mut sse).poll_next(&mut cx);
        let Poll::Ready(Some(Ok(frame))) = first else {
            panic!("expected sanitized 502 SSE frame, got {first:?}");
        };
        let frame_str = std::str::from_utf8(&frame).unwrap();
        assert!(frame_str.contains("\"code\":502"));
        assert!(!flag.0.load(Ordering::SeqCst));

        let second = Pin::new(&mut sse).poll_next(&mut cx);
        assert!(
            matches!(second, Poll::Pending),
            "expected Poll::Pending to flush frame, got {second:?}"
        );
        assert!(
            flag.0.load(Ordering::SeqCst),
            "waker must be scheduled on Poll::Pending"
        );

        let third = Pin::new(&mut sse).poll_next(&mut cx);
        assert!(matches!(
            third,
            Poll::Ready(Some(Err(ProviderError::Upstream(_))))
        ));

        let fourth = Pin::new(&mut sse).poll_next(&mut cx);
        assert!(matches!(fourth, Poll::Ready(None)));
    }
}
