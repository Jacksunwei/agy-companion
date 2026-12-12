//! Built-in Antigravity model mapping (slice 1).
//!
//! Maps a built-in Antigravity source model (for example `gemini-4-hydrogen`) onto a companion
//! provider target (`<provider>:<model>`) on the CloudCode generation path.
//!
//! Scope of this slice: Gemini-shaped CloudCode payloads only (`request.contents` must be an
//! array). Requests that do not match an enabled mapping are untouched, so an empty map is a
//! byte-for-byte pass-through.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use bytes::Bytes;
use futures_util::Stream;

/// Providers a mapping target may name.
pub use companion_core::config::BUILTIN_MODEL_MAPPING_PROVIDERS;

/// A parsed `<provider>:<model>` mapping target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingTarget {
    pub provider: String,
    pub model: String,
}

impl MappingTarget {
    /// Parses a `<provider>:<model>` string, rejecting unknown providers.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let (provider, model) = raw.trim().split_once(':')?;
        let provider = provider.trim();
        let model = model.trim();
        if !BUILTIN_MODEL_MAPPING_PROVIDERS.contains(&provider) || model.is_empty() {
            return None;
        }
        Some(Self {
            provider: provider.to_string(),
            model: model.to_string(),
        })
    }
}

/// Extracts the inner `GenerateContentRequest` from a CloudCode envelope body.
///
/// Returns `None` when the body is not a Gemini-shaped CloudCode payload, so the caller can fall
/// back to the untouched pass-through path.
#[must_use]
pub fn unwrap_cloudcode_request(body: &[u8]) -> Option<Vec<u8>> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let request = value.get("request")?;
    if !request.get("contents")?.is_array() {
        return None;
    }
    serde_json::to_vec(request).ok()
}

/// Prefix a provider requires on the model segment of the Gemini path, if any.
///
/// OpenCode Go addresses models as `ocgo-<id>`; every other adapter takes the bare id.
#[must_use]
pub fn provider_url_model(provider: &str, model: &str) -> String {
    if provider == "opencode-go" && !model.starts_with(companion_core::OPENCODE_GO_MODEL_PREFIX) {
        format!("{}{model}", companion_core::OPENCODE_GO_MODEL_PREFIX)
    } else {
        model.to_string()
    }
}

/// Builds the upstream path for a mapped target, preserving the generation action and `alt=sse`.
#[must_use]
pub fn mapped_path(original_path_and_query: &str, model: &str) -> String {
    let (path, query) = original_path_and_query
        .split_once('?')
        .map_or((original_path_and_query, ""), |(p, q)| (p, q));
    let action = if path.ends_with(":streamGenerateContent") {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let streaming = query.split('&').any(|pair| pair == "alt=sse");
    let mut out = format!("/v1beta/models/{model}:{action}");
    if streaming {
        out.push_str("?alt=sse");
    }
    out
}

/// Rewrites one SSE payload into a CloudCode `{"response": ...}` frame.
///
/// Non-JSON payloads, `[DONE]`, existing `response` envelopes and error frames pass through
/// unchanged.
fn rewrite_sse_payload(payload: &[u8]) -> Vec<u8> {
    let trimmed = payload.strip_suffix(b"\r").unwrap_or(payload);
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(trimmed) else {
        return payload.to_vec();
    };
    if value.get("response").is_some() || value.get("error").is_some() {
        return payload.to_vec();
    }
    let mut out = Vec::with_capacity(payload.len() + 16);
    out.extend_from_slice(b"data: {\"response\":");
    out.extend_from_slice(trimmed);
    out.push(b'}');
    out
}

fn flush_event(event: &[u8], out: &mut VecDeque<Bytes>) {
    let mut rebuilt: Vec<u8> = Vec::with_capacity(event.len() + 16);
    let mut saw_data = false;
    for raw_line in event.split_inclusive(|b| *b == b'\n') {
        let line = raw_line.strip_suffix(b"\n").unwrap_or(raw_line);
        if let Some(payload) = line.strip_prefix(b"data: ") {
            saw_data = true;
            rebuilt.extend_from_slice(&rewrite_sse_payload(payload));
        } else if let Some(payload) = line.strip_prefix(b"data:") {
            saw_data = true;
            rebuilt.extend_from_slice(&rewrite_sse_payload(payload));
        } else {
            rebuilt.extend_from_slice(line);
        }
        rebuilt.push(b'\n');
    }
    if saw_data {
        rebuilt.push(b'\n');
    }
    out.push_back(Bytes::from(rebuilt));
}

fn drain_events(carry: &mut Vec<u8>, out: &mut VecDeque<Bytes>) {
    while let Some((sep_start, sep_end)) = find_double_newline(carry) {
        let event: Vec<u8> = carry.drain(..sep_start).collect();
        let separator: Vec<u8> = carry.drain(..sep_end - sep_start).collect();
        debug_assert_eq!(separator.len(), sep_end - sep_start);
        flush_event(&event, out);
    }
}

/// Returns `(start_of_separator, end_of_separator)` for the first blank-line boundary.
fn find_double_newline(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, i + 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, i + 4));
        }
        i += 1;
    }
    None
}

/// Wraps an upstream Gemini SSE byte stream so every event carries a CloudCode `response` envelope.
pub struct CloudCodeRewrapStream<S> {
    inner: S,
    carry: Vec<u8>,
    pending: VecDeque<Bytes>,
    done: bool,
}

impl<S> CloudCodeRewrapStream<S> {
    /// Wraps `inner`.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            carry: Vec::new(),
            pending: VecDeque::new(),
            done: false,
        }
    }
}

impl<S, E> Stream for CloudCodeRewrapStream<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    type Item = Result<Bytes, E>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(chunk) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(chunk)));
            }
            if this.done {
                return Poll::Ready(None);
            }
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    this.carry.extend_from_slice(&chunk);
                    drain_events(&mut this.carry, &mut this.pending);
                }
                Poll::Ready(Some(Err(err))) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(err)));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    if !this.carry.is_empty() {
                        let remainder = std::mem::take(&mut this.carry);
                        flush_event(&remainder, &mut this.pending);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[test]
    fn parses_known_provider() {
        let target = MappingTarget::parse("opencode-go:deepseek-v4.1-flash").expect("parsed");
        assert_eq!(target.provider, "opencode-go");
        assert_eq!(target.model, "deepseek-v4.1-flash");
    }

    #[test]
    fn rejects_unknown_provider() {
        assert!(MappingTarget::parse("nope:model").is_none());
        assert!(MappingTarget::parse("opencode-go:").is_none());
        assert!(MappingTarget::parse("no-separator").is_none());
    }

    #[test]
    fn unwraps_gemini_shaped_envelope() {
        let body = br#"{"model":"gemini-4-hydrogen","request":{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}}"#;
        let inner = unwrap_cloudcode_request(body).expect("unwrapped");
        let value: serde_json::Value = serde_json::from_slice(&inner).expect("json");
        assert!(value.get("contents").is_some());
        assert!(value.get("model").is_none());
    }

    #[test]
    fn rejects_non_gemini_envelope() {
        let body = br#"{"model":"claude-sonnet-5-5","request":{"messages":[]}}"#;
        assert!(unwrap_cloudcode_request(body).is_none());
    }

    #[test]
    fn keeps_action_and_streaming_flag() {
        assert_eq!(
            mapped_path(
                "/v1internal:streamGenerateContent?alt=sse",
                "ocgo-deepseek-v4.1-flash"
            ),
            "/v1beta/models/ocgo-deepseek-v4.1-flash:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            mapped_path("/v1internal:generateContent", "glm-5.3"),
            "/v1beta/models/glm-5.3:generateContent"
        );
        assert_eq!(
            provider_url_model("opencode-go", "deepseek-v4.1-flash"),
            "ocgo-deepseek-v4.1-flash"
        );
        assert_eq!(provider_url_model("ollama", "glm-5.3"), "glm-5.3");
    }

    #[test]
    fn wraps_sse_payload() {
        assert_eq!(
            String::from_utf8(rewrite_sse_payload(br#"{"candidates":[]}"#)).expect("utf8"),
            "data: {\"response\":{\"candidates\":[]}}"
        );
        assert_eq!(
            String::from_utf8(rewrite_sse_payload(b"[DONE]")).expect("utf8"),
            "[DONE]"
        );
        let already = br#"{"response":{"candidates":[]}}"#;
        assert_eq!(rewrite_sse_payload(already), already.to_vec());
    }

    #[tokio::test]
    async fn rewraps_stream_in_events() {
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"data: {\"a\":1}\n\ndata: {\"b\":")),
            Ok(Bytes::from_static(b"2}\n\n")),
        ];
        let inner = futures_util::stream::iter(chunks);
        let mut stream = CloudCodeRewrapStream::new(inner);
        let mut collected = Vec::new();
        while let Some(chunk) = stream.next().await {
            collected.extend_from_slice(&chunk.expect("chunk"));
        }
        let text = String::from_utf8(collected).expect("utf8");
        assert_eq!(
            text,
            "data: {\"response\":{\"a\":1}}\n\ndata: {\"response\":{\"b\":2}}\n\n"
        );
    }
}
