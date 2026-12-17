use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use companion_core::dev_debug::{
    CapturedHttpBody, CapturedHttpRequest, CapturedHttpResponse,
    DEBUG_METADATA_BODY_OMITTED_REASON, DebugAttemptCapture, redact_headers,
    redact_secret_patterns,
};
use futures_util::Stream;
use http::HeaderMap;

use crate::ProviderError;
use crate::http_client::format_sanitized_reqwest_error;

tokio::task_local! {
    pub static ACTIVE_DEBUG_RECORDER: Arc<UpstreamDebugRecorder>;
}

pub trait DebugStreamError {
    fn format_debug_error(&self) -> String;
}

impl DebugStreamError for ProviderError {
    fn format_debug_error(&self) -> String {
        redact_secret_patterns(&self.to_string())
    }
}

impl DebugStreamError for reqwest::Error {
    fn format_debug_error(&self) -> String {
        redact_secret_patterns(&format_sanitized_reqwest_error(self))
    }
}

#[derive(Debug)]
struct StreamingResponseAccumulator {
    status: u16,
    headers: BTreeMap<String, String>,
    content_type: Option<String>,
    buf: Vec<u8>,
    total_bytes: u64,
    error: Option<String>,
}

impl StreamingResponseAccumulator {
    fn new(status: u16, headers: BTreeMap<String, String>, content_type: Option<String>) -> Self {
        Self {
            status,
            headers,
            content_type,
            buf: Vec::new(),
            total_bytes: 0,
            error: None,
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len() as u64);
        self.buf.extend_from_slice(chunk);
    }

    fn into_response(self, error_override: Option<&str>) -> CapturedHttpResponse {
        let body = CapturedHttpBody::from_bytes(
            &self.buf,
            self.content_type.as_deref(),
            self.total_bytes,
            false,
        );
        let error = error_override.map(redact_secret_patterns).or(self.error);
        CapturedHttpResponse {
            status: self.status,
            headers: self.headers,
            body: Some(body),
            error,
        }
    }
}

#[derive(Debug)]
struct AttemptBuilder {
    attempt: u32,
    provider: String,
    started_at: Instant,
    request: CapturedHttpRequest,
    response: Option<CapturedHttpResponse>,
    streaming: Option<StreamingResponseAccumulator>,
    error: Option<String>,
    duration_ms: Option<u64>,
}

impl AttemptBuilder {
    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn into_capture(mut self) -> DebugAttemptCapture {
        if self.response.is_none()
            && let Some(streaming) = self.streaming.take()
        {
            self.response = Some(streaming.into_response(None));
        }
        DebugAttemptCapture {
            attempt: self.attempt,
            provider: self.provider,
            request: self.request,
            response: self.response,
            error: self.error,
            duration_ms: self.duration_ms,
        }
    }
}

#[derive(Debug, Default)]
pub struct UpstreamCaptureState {
    attempts: Vec<AttemptBuilder>,
}

/// Thread-safe per-request recorder shared across upstream attempts and streaming tees.
#[derive(Debug, Default)]
pub struct UpstreamDebugRecorder {
    state: Mutex<UpstreamCaptureState>,
}

impl UpstreamDebugRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_request<I, K, V>(
        &self,
        provider: &str,
        method: &str,
        url: &str,
        headers: I,
        body_bytes: &[u8],
        content_type: Option<&str>,
    ) -> usize
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let body = Some(CapturedHttpBody::from_bytes(
            body_bytes,
            content_type,
            body_bytes.len() as u64,
            false,
        ));
        let request = CapturedHttpRequest::new(method, url, headers, body);
        self.push_request(provider, request)
    }

    pub fn record_request_omitted<I, K, V>(
        &self,
        provider: &str,
        method: &str,
        url: &str,
        headers: I,
        body_len: u64,
    ) -> usize
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let body = Some(CapturedHttpBody::omitted(
            DEBUG_METADATA_BODY_OMITTED_REASON,
            body_len,
        ));
        let request = CapturedHttpRequest::new(method, url, headers, body);
        self.push_request(provider, request)
    }

    fn push_request(&self, provider: &str, request: CapturedHttpRequest) -> usize {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let attempt_num = u32::try_from(guard.attempts.len() + 1).unwrap_or(u32::MAX);
        let idx = guard.attempts.len();
        guard.attempts.push(AttemptBuilder {
            attempt: attempt_num,
            provider: provider.to_string(),
            started_at: Instant::now(),
            request,
            response: None,
            streaming: None,
            error: None,
            duration_ms: None,
        });
        idx
    }

    pub fn record_response<I, K, V>(
        &self,
        status: u16,
        headers: I,
        body_bytes: &[u8],
        content_type: Option<&str>,
    ) where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let body = Some(CapturedHttpBody::from_bytes(
            body_bytes,
            content_type,
            body_bytes.len() as u64,
            false,
        ));
        let response = CapturedHttpResponse::new(status, headers, body, None);
        self.attach_response(response);
    }

    pub fn record_response_omitted<I, K, V>(&self, status: u16, headers: I, body_len: u64)
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let body = Some(CapturedHttpBody::omitted(
            DEBUG_METADATA_BODY_OMITTED_REASON,
            body_len,
        ));
        let response = CapturedHttpResponse::new(status, headers, body, None);
        self.attach_response(response);
    }

    fn attach_response(&self, response: CapturedHttpResponse) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = guard.attempts.last_mut() {
            last.duration_ms = Some(last.elapsed_ms());
            last.streaming = None;
            last.response = Some(response);
        }
    }

    pub fn record_omitted_response<I, K, V>(
        &self,
        status: u16,
        headers: I,
        reason: &str,
        total_bytes: u64,
    ) where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let body = Some(CapturedHttpBody::omitted(reason, total_bytes));
        let response = CapturedHttpResponse::new(status, headers, body, None);

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = guard.attempts.last_mut() {
            last.duration_ms = Some(last.elapsed_ms());
            last.streaming = None;
            last.response = Some(response);
        }
    }

    pub fn record_error(&self, error_msg: &str) {
        let scrubbed = redact_secret_patterns(error_msg);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(last) = guard.attempts.last_mut() {
            last.duration_ms = Some(last.elapsed_ms());
            last.error = Some(scrubbed);
        }
    }

    pub fn begin_streaming_response(&self, status: u16, headers: &HeaderMap) -> usize {
        let pairs = header_map_pairs(headers);
        let content_type = headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let redacted_headers = redact_headers(pairs);

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let need_new_attempt = guard.attempts.last().is_none_or(|last| {
            last.response.is_some() || last.streaming.is_some() || last.error.is_some()
        });
        if need_new_attempt {
            let attempt_num = u32::try_from(guard.attempts.len() + 1).unwrap_or(u32::MAX);
            guard.attempts.push(AttemptBuilder {
                attempt: attempt_num,
                provider: "unknown".to_string(),
                started_at: Instant::now(),
                request: CapturedHttpRequest::new("", "", Vec::<(&str, &str)>::new(), None),
                response: None,
                streaming: None,
                error: None,
                duration_ms: None,
            });
        }
        let idx = guard.attempts.len() - 1;
        guard.attempts[idx].streaming = Some(StreamingResponseAccumulator::new(
            status,
            redacted_headers,
            content_type,
        ));
        idx
    }

    pub fn push_stream_chunk(&self, attempt_idx: usize, chunk: &[u8]) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(attempt) = guard.attempts.get_mut(attempt_idx)
            && let Some(streaming) = attempt.streaming.as_mut()
        {
            streaming.push_chunk(chunk);
        }
    }

    pub fn finalize_streaming_response(&self, attempt_idx: usize, error_msg: Option<&str>) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(attempt) = guard.attempts.get_mut(attempt_idx)
            && let Some(streaming) = attempt.streaming.take()
        {
            attempt.duration_ms = Some(attempt.elapsed_ms());
            attempt.response = Some(streaming.into_response(error_msg));
            if let Some(err) = error_msg {
                attempt.error = Some(redact_secret_patterns(err));
            }
        }
    }

    pub fn snapshot_attempts(&self) -> Vec<DebugAttemptCapture> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut guard.attempts)
            .into_iter()
            .map(AttemptBuilder::into_capture)
            .collect()
    }
}

pub fn header_map_pairs(headers: &HeaderMap) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.to_str().unwrap_or("<non-utf8>")))
        .collect()
}

pub fn is_recording() -> bool {
    ACTIVE_DEBUG_RECORDER.try_with(|_| ()).is_ok()
}

pub fn current_recorder() -> Option<Arc<UpstreamDebugRecorder>> {
    ACTIVE_DEBUG_RECORDER.try_with(Arc::clone).ok()
}

pub fn record_upstream_request<I, K, V>(
    provider: &str,
    method: &str,
    url: &str,
    headers: I,
    body_bytes: &[u8],
    content_type: Option<&str>,
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let _ = ACTIVE_DEBUG_RECORDER.try_with(|recorder| {
        recorder.record_request(provider, method, url, headers, body_bytes, content_type);
    });
}

pub fn record_upstream_request_omitted<I, K, V>(
    provider: &str,
    method: &str,
    url: &str,
    headers: I,
    body_len: u64,
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let _ = ACTIVE_DEBUG_RECORDER.try_with(|recorder| {
        recorder.record_request_omitted(provider, method, url, headers, body_len);
    });
}

pub fn record_upstream_response<I, K, V>(
    status: u16,
    headers: I,
    body_bytes: &[u8],
    content_type: Option<&str>,
) where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let _ = ACTIVE_DEBUG_RECORDER.try_with(|recorder| {
        recorder.record_response(status, headers, body_bytes, content_type);
    });
}

pub fn record_upstream_response_omitted<I, K, V>(status: u16, headers: I, body_len: u64)
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let _ = ACTIVE_DEBUG_RECORDER.try_with(|recorder| {
        recorder.record_response_omitted(status, headers, body_len);
    });
}

pub fn record_upstream_error(error_msg: &str) {
    let _ = ACTIVE_DEBUG_RECORDER.try_with(|recorder| {
        recorder.record_error(error_msg);
    });
}

struct TeeStream<S> {
    inner: Pin<Box<S>>,
    recorder: Arc<UpstreamDebugRecorder>,
    attempt_idx: usize,
    finalized: bool,
}

impl<S, E> Stream for TeeStream<S>
where
    S: Stream<Item = Result<Bytes, E>> + Send,
    E: DebugStreamError,
{
    type Item = Result<Bytes, E>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.finalized {
            return Poll::Ready(None);
        }

        match this.inner.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(bytes))) => {
                this.recorder.push_stream_chunk(this.attempt_idx, &bytes);
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(Some(Err(err))) => {
                let msg = err.format_debug_error();
                this.finalized = true;
                this.recorder
                    .finalize_streaming_response(this.attempt_idx, Some(&msg));
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(None) => {
                this.finalized = true;
                this.recorder
                    .finalize_streaming_response(this.attempt_idx, None);
                Poll::Ready(None)
            }
        }
    }
}

impl<S> Drop for TeeStream<S> {
    fn drop(&mut self) {
        if !self.finalized {
            self.finalized = true;
            self.recorder
                .finalize_streaming_response(self.attempt_idx, None);
        }
    }
}

/// Wraps an upstream response stream without buffering delay (`S4`) when `ACTIVE_DEBUG_RECORDER`
/// is set on the current Tokio task; returns `Box::pin(stream)` directly otherwise.
pub fn tee_upstream_stream<S, E>(
    status: u16,
    headers: &HeaderMap,
    stream: S,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, E>> + Send>>
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: DebugStreamError + 'static,
{
    let Some(recorder) = current_recorder() else {
        return Box::pin(stream);
    };
    tee_upstream_stream_with_recorder(recorder, status, headers, stream)
}

/// Wraps an upstream response stream using an explicit [`UpstreamDebugRecorder`] without
/// buffering delay (`S4`).
pub fn tee_upstream_stream_with_recorder<S, E>(
    recorder: Arc<UpstreamDebugRecorder>,
    status: u16,
    headers: &HeaderMap,
    stream: S,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, E>> + Send>>
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: DebugStreamError + 'static,
{
    let attempt_idx = recorder.begin_streaming_response(status, headers);
    Box::pin(TeeStream {
        inner: Box::pin(stream),
        recorder,
        attempt_idx,
        finalized: false,
    })
}

#[cfg(test)]
mod tests;
