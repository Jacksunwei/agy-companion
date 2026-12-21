use std::error::Error as StdError;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use companion_core::WakeDetector;
use http::HeaderValue;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

/// Maximum `Retry-After` delay (seconds) translated into a `google.rpc.RetryInfo` detail.
/// Larger delays are omitted so downstream retry cutoffs (e.g., `> 240s`) never suppress retries.
pub const MAX_RETRY_INFO_DELAY_SECS: u64 = 120;

/// Maximum accepted byte length for an inbound/outbound `Retry-After` header value.
pub const MAX_RETRY_AFTER_HEADER_BYTES: usize = 128;

/// Maximum TCP/TLS connect timeout for outbound provider and CloudCode HTTP clients.
pub const OUTBOUND_MAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Idle connection pool expiry so half-open NAT/VPN sockets are evicted proactively.
pub const OUTBOUND_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// OS TCP keepalive interval for outbound provider and CloudCode sockets.
pub const OUTBOUND_TCP_KEEPALIVE: Duration = Duration::from_secs(15);

/// Canonical `User-Agent` header sent by all outbound provider and helper HTTP clients.
pub const OUTBOUND_USER_AGENT: &str = concat!("agy-companion/", env!("CARGO_PKG_VERSION"));

/// HTTP/2 PING keepalive interval for outbound ALPN clients (Gemini AI Studio & Codex).
pub const OUTBOUND_H2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// HTTP/2 PING keepalive response timeout for outbound ALPN clients (Gemini AI Studio & Codex).
pub const OUTBOUND_H2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);

/// Backward-compatible alias for [`OUTBOUND_H2_KEEPALIVE_INTERVAL`].
pub const CODEX_H2_KEEPALIVE_INTERVAL: Duration = OUTBOUND_H2_KEEPALIVE_INTERVAL;

/// Backward-compatible alias for [`OUTBOUND_H2_KEEPALIVE_TIMEOUT`].
pub const CODEX_H2_KEEPALIVE_TIMEOUT: Duration = OUTBOUND_H2_KEEPALIVE_TIMEOUT;

/// Maximum Attempt 1 elapsed duration eligible for a bounded pre-commit connect retry.
pub const PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED: Duration = Duration::from_secs(2);

/// Wake-grace delay inserted before Attempt 2 on an eligible pre-commit connect failure.
pub const PRECOMMIT_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(750);

/// Maximum `Error::source()` chain depth walked by [`format_sanitized_error_chain`].
pub const MAX_ERROR_CHAIN_DEPTH: usize = 8;

/// Maximum UTF-8 byte length of the formatted output returned by [`format_sanitized_error_chain`].
pub const MAX_SANITIZED_ERROR_BYTES: usize = 512;

const RETRY_INFO_TYPE_URL: &str = "type.googleapis.com/google.rpc.RetryInfo";

/// Failure returned by [`send_with_connect_retry`] after exhausting the bounded pre-commit
/// connect retry budget (at most 1 retry / 2 attempts).
#[derive(Debug)]
pub struct ConnectRetryError {
    pub error: reqwest::Error,
    pub error_kind: &'static str,
    pub elapsed: Duration,
    pub retried: bool,
}

/// Returns `true` iff a pre-commit `reqwest::Error` is eligible for a single bounded wake-grace
/// connect retry without exceeding `PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED` or `effective_timeout`.
pub fn is_precommit_connect_retryable(
    err: &reqwest::Error,
    attempt1_elapsed: Duration,
    retry_delay: Duration,
    effective_timeout: Duration,
) -> bool {
    err.is_connect()
        && !err.is_timeout()
        && attempt1_elapsed <= PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED
        && attempt1_elapsed.saturating_add(retry_delay) < effective_timeout
}

/// Executes an outbound request with at most **1** bounded pre-commit connect retry (2 attempts
/// total) and emits **one** authoritative redacted `tracing::warn!` on final failure.
pub async fn send_with_connect_retry<F>(
    build_request: F,
    provider: &'static str,
    model: &str,
    wake_epoch: u64,
    retry_delay: Duration,
    effective_timeout: Duration,
) -> Result<reqwest::Response, ConnectRetryError>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let started_at = Instant::now();
    match build_request().send().await {
        Ok(resp) => Ok(resp),
        Err(err) => {
            let attempt1_elapsed = started_at.elapsed();
            if is_precommit_connect_retryable(
                &err,
                attempt1_elapsed,
                retry_delay,
                effective_timeout,
            ) {
                let sanitized = err.without_url();
                let error_kind = classify_reqwest_error_kind(&sanitized);
                let error_detail = format_sanitized_reqwest_error(&sanitized);
                tracing::debug!(
                    provider,
                    model = %model,
                    error_kind,
                    elapsed_ms = duration_to_ms_u64(attempt1_elapsed),
                    retry_delay_ms = duration_to_ms_u64(retry_delay),
                    wake_epoch,
                    error = %error_detail,
                    "pre-commit connect failure eligible for single wake-grace retry"
                );
                if !retry_delay.is_zero() {
                    tokio::time::sleep(retry_delay).await;
                }
                match build_request().send().await {
                    Ok(resp) => Ok(resp),
                    Err(err2) => {
                        let sanitized2 = err2.without_url();
                        let error_kind2 = classify_reqwest_error_kind(&sanitized2);
                        let error_detail2 = format_sanitized_reqwest_error(&sanitized2);
                        let total_elapsed = started_at.elapsed();
                        tracing::warn!(
                            provider,
                            model = %model,
                            error_kind = error_kind2,
                            elapsed_ms = duration_to_ms_u64(total_elapsed),
                            retried = true,
                            wake_epoch,
                            error = %error_detail2,
                            "upstream provider request failed"
                        );
                        Err(ConnectRetryError {
                            error: sanitized2,
                            error_kind: error_kind2,
                            elapsed: total_elapsed,
                            retried: true,
                        })
                    }
                }
            } else {
                let sanitized = err.without_url();
                let error_kind = classify_reqwest_error_kind(&sanitized);
                let error_detail = format_sanitized_reqwest_error(&sanitized);
                tracing::warn!(
                    provider,
                    model = %model,
                    error_kind,
                    elapsed_ms = duration_to_ms_u64(attempt1_elapsed),
                    retried = false,
                    wake_epoch,
                    error = %error_detail,
                    "upstream provider request failed"
                );
                Err(ConnectRetryError {
                    error: sanitized,
                    error_kind,
                    elapsed: attempt1_elapsed,
                    retried: false,
                })
            }
        }
    }
}

type ClientBuilderFn = Box<dyn Fn() -> Result<reqwest::Client, reqwest::Error> + Send + Sync>;

struct RotatingHttpClientInner {
    wake_detector: Arc<WakeDetector>,
    build_client: ClientBuilderFn,
    state: RwLock<(u64, reqwest::Client)>,
}

/// Thread-safe `reqwest::Client` holder that atomically rotates its underlying connection pool
/// whenever the shared [`WakeDetector`] advances to a new sleep/wake epoch.
#[derive(Clone)]
pub struct RotatingHttpClient {
    inner: Arc<RotatingHttpClientInner>,
}

impl fmt::Debug for RotatingHttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RotatingHttpClient")
            .field("wake_epoch", &self.wake_epoch())
            .finish_non_exhaustive()
    }
}

impl RotatingHttpClient {
    /// Initializes a `RotatingHttpClient` by building its initial `reqwest::Client` once.
    pub fn new<F>(wake_detector: Arc<WakeDetector>, build_client: F) -> Result<Self, reqwest::Error>
    where
        F: Fn() -> Result<reqwest::Client, reqwest::Error> + Send + Sync + 'static,
    {
        let initial_epoch = wake_detector.epoch();
        let initial_client = build_client()?;
        Ok(Self {
            inner: Arc::new(RotatingHttpClientInner {
                wake_detector,
                build_client: Box::new(build_client),
                state: RwLock::new((initial_epoch, initial_client)),
            }),
        })
    }

    /// Returns a cloned `reqwest::Client`, rotating the connection pool at most once per wake
    /// epoch via fast-path `read()` and double-checked `write()` CAS.
    pub fn client(&self) -> reqwest::Client {
        let target_epoch = self.inner.wake_detector.check_and_advance();
        {
            let guard = self
                .inner
                .state
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.0 >= target_epoch {
                return guard.1.clone();
            }
        }

        let mut guard = self
            .inner
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.0 >= target_epoch {
            return guard.1.clone();
        }

        match (self.inner.build_client)() {
            Ok(fresh) => {
                *guard = (target_epoch, fresh.clone());
                fresh
            }
            Err(err) => {
                let error_detail = format_sanitized_reqwest_error(&err.without_url());
                tracing::warn!(
                    error = %error_detail,
                    wake_epoch = target_epoch,
                    "failed to rebuild HTTP client after wake; retaining previous pool"
                );
                guard.0 = target_epoch;
                guard.1.clone()
            }
        }
    }

    /// Returns the current wake epoch from the shared [`WakeDetector`].
    pub fn wake_epoch(&self) -> u64 {
        self.inner.wake_detector.epoch()
    }

    /// Returns a reference to the underlying shared [`WakeDetector`].
    pub fn wake_detector(&self) -> &Arc<WakeDetector> {
        &self.inner.wake_detector
    }
}

/// Parses an HTTP `Retry-After` header (delta-seconds or RFC 2822 / IMF-fixdate HTTP-date)
/// into a relative delay in milliseconds from `now_ms`.
pub fn parse_retry_after_ms(raw: Option<&str>, now_ms: u64) -> Option<u64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs.saturating_mul(1_000));
    }

    let dt = chrono::DateTime::parse_from_rfc2822(trimmed)
        .ok()
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(trimmed, "%a, %d %b %Y %H:%M:%S GMT")
                .ok()
                .map(|naive| naive.and_utc().fixed_offset())
        })?;
    let target_ms = u64::try_from(dt.timestamp_millis().max(0)).unwrap_or(u64::MAX);
    Some(target_ms.saturating_sub(now_ms))
}

/// Validates an upstream `Retry-After` header value before forwarding or parsing.
///
/// Rejects empty values, values exceeding `MAX_RETRY_AFTER_HEADER_BYTES`, control characters
/// (`\r`, `\n`, `\0`, `\t`, DEL), non-printable ASCII, or values rejected by `http::HeaderValue`.
pub fn validate_retry_after_header(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    if !companion_core::is_printable_ascii_with_space(raw.as_bytes()) {
        return None;
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() || trimmed.len() > MAX_RETRY_AFTER_HEADER_BYTES {
        return None;
    }
    HeaderValue::from_str(trimmed).ok()?;
    Some(trimmed.to_string())
}

/// Attaches a bounded `google.rpc.RetryInfo` detail onto a canonical Google `APIError` JSON
/// envelope when `retry_after_ms` is within `1..=MAX_RETRY_INFO_DELAY_SECS * 1000` ms.
///
/// Omits `details` when `retry_after_ms` is `None`, `Some(0)`, or exceeds `120_000` ms.
pub fn attach_retry_info(err_json: &mut Value, retry_after_ms: Option<u64>) {
    let Some(ms) = retry_after_ms else {
        return;
    };
    let max_ms = MAX_RETRY_INFO_DELAY_SECS.saturating_mul(1_000);
    if ms == 0 || ms > max_ms {
        return;
    }
    let secs = ms.div_ceil(1_000);
    if let Some(err_obj) = err_json.get_mut("error").and_then(Value::as_object_mut) {
        err_obj.insert(
            "details".to_string(),
            json!([{
                "@type": RETRY_INFO_TYPE_URL,
                "retryDelay": format!("{secs}s"),
            }]),
        );
    }
}

/// Classifies a `reqwest::Error` into a fixed low-cardinality `error_kind` label for redacted
/// observability without parsing URLs or leaking hostnames.
pub fn classify_reqwest_error_kind(err: &reqwest::Error) -> &'static str {
    if err.is_timeout() {
        return "timeout";
    }
    if err.is_connect() {
        return err.source().map_or("connect", classify_connect_error_chain);
    }
    if err.is_status() {
        return "status";
    }
    "transport"
}

fn classify_connect_error_chain(err: &dyn StdError) -> &'static str {
    let mut current: Option<&dyn StdError> = Some(err);
    while let Some(source) = current {
        let lower = source.to_string().to_ascii_lowercase();
        if lower.contains("dns") || lower.contains("resolve") || lower.contains("lookup") {
            return "dns";
        }
        if lower.contains("tls")
            || lower.contains("ssl")
            || lower.contains("certificate")
            || lower.contains("handshake")
        {
            return "tls";
        }
        current = source.source();
    }
    "connect"
}

/// Formats a `reqwest::Error` and its bounded `Error::source()` chain with C1/S2/S3/S9
/// redaction (no URLs, query secrets, bearer/API tokens, loopback IP:port literals, or controls).
pub fn format_sanitized_reqwest_error(err: &reqwest::Error) -> String {
    format_sanitized_error_chain(err)
}

/// Formats an arbitrary error and its `Error::source()` chain (up to [`MAX_ERROR_CHAIN_DEPTH`])
/// into a single-line, deduplicated, redacted diagnostic string capped at
/// [`MAX_SANITIZED_ERROR_BYTES`] bytes.
pub fn format_sanitized_error_chain(err: &(dyn StdError + 'static)) -> String {
    let mut segments: Vec<String> = Vec::new();
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);
    let mut depth = 0usize;

    while let Some(link) = current
        && depth < MAX_ERROR_CHAIN_DEPTH
    {
        depth += 1;
        let segment = sanitize_error_segment(&link.to_string());
        if !segment.is_empty()
            && !segments
                .last()
                .is_some_and(|prev| prev == &segment || prev.ends_with(&segment))
        {
            segments.push(segment);
        }
        current = link.source();
    }

    truncate_utf8_with_ellipsis(segments.join(": "), MAX_SANITIZED_ERROR_BYTES)
}

fn sanitize_error_segment(raw: &str) -> String {
    let normalized = normalize_whitespace_and_controls(raw);
    let without_for_url = strip_for_url_clauses(&normalized);
    let without_urls = redact_urls(&without_for_url);
    let without_tokens = redact_secret_tokens(&without_urls);
    let without_loopback = redact_loopback_ips(&without_tokens);
    normalize_whitespace_and_controls(&without_loopback)
}

fn normalize_whitespace_and_controls(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_ascii_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn strip_for_url_clauses(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let match_start = if rest.starts_with("for url (") {
            Some((0, "for url (".len()))
        } else {
            rest.find(" for url (").map(|idx| (idx, " for url (".len()))
        };
        let Some((idx, prefix_len)) = match_start else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..idx]);
        let after_open = &rest[idx + prefix_len..];
        let mut depth = 1usize;
        let mut consumed = after_open.len();
        for (byte_idx, ch) in after_open.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        consumed = byte_idx + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &after_open[consumed..];
    }
    out
}

fn is_url_or_token_delim(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ')' | '"' | '\'' | '>' | ',' | ';')
}

fn match_url_scheme(s: &str) -> Option<usize> {
    for scheme in ["https://", "http://", "wss://", "ws://"] {
        if s.len() >= scheme.len()
            && s.is_char_boundary(scheme.len())
            && s[..scheme.len()].eq_ignore_ascii_case(scheme)
        {
            return Some(scheme.len());
        }
    }
    None
}

fn redact_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        if let Some(scheme_len) = match_url_scheme(&input[i..]) {
            let after_scheme = &input[i + scheme_len..];
            let rel_end = after_scheme
                .char_indices()
                .find(|&(_, ch)| is_url_or_token_delim(ch))
                .map_or(after_scheme.len(), |(idx, _)| idx);
            out.push_str("<redacted-url>");
            i += scheme_len + rel_end;
        } else {
            let ch = input[i..].chars().next().expect("valid UTF-8 char");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_api_key_body_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn redact_secret_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        let prev_is_alnum = i > 0 && bytes[i - 1].is_ascii_alphanumeric();

        // Case-insensitive `Bearer <token>`
        if !prev_is_alnum
            && input.len() - i > 7
            && input.is_char_boundary(i + 7)
            && input[i..i + 7].eq_ignore_ascii_case("bearer ")
        {
            let after_bearer = &input[i + 7..];
            let rel_end = after_bearer
                .char_indices()
                .find(|&(_, ch)| is_url_or_token_delim(ch) || ch == ']')
                .map_or(after_bearer.len(), |(idx, _)| idx);
            if rel_end > 0 {
                out.push_str("<redacted>");
                i += 7 + rel_end;
                continue;
            }
        }

        // `AIza[0-9A-Za-z_-]{8,}`
        if input[i..].starts_with("AIza") {
            let body_len = bytes[i + 4..]
                .iter()
                .take_while(|&&b| is_api_key_body_byte(b))
                .count();
            if body_len >= 8 {
                out.push_str("<redacted>");
                i += 4 + body_len;
                continue;
            }
        }

        // `sk-[0-9A-Za-z_-]{8,}`
        if !prev_is_alnum && input[i..].starts_with("sk-") {
            let body_len = bytes[i + 3..]
                .iter()
                .take_while(|&&b| is_api_key_body_byte(b))
                .count();
            if body_len >= 8 {
                out.push_str("<redacted>");
                i += 3 + body_len;
                continue;
            }
        }

        let ch = input[i..].chars().next().expect("valid UTF-8 char");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_loopback_ips(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        if input[i..].starts_with("127.0.0.1") {
            let prev_ok = i == 0 || (!bytes[i - 1].is_ascii_digit() && bytes[i - 1] != b'.');
            let after_ip = i + "127.0.0.1".len();
            let next_ok = bytes
                .get(after_ip)
                .is_none_or(|&b| !b.is_ascii_digit() && b != b'.');
            if prev_ok && next_ok {
                let end = consume_optional_port(bytes, after_ip);
                out.push_str("<loopback>");
                i = end;
                continue;
            }
        }

        if input[i..].starts_with("[::1]") {
            let after_ip = i + "[::1]".len();
            let end = consume_optional_port(bytes, after_ip);
            out.push_str("<loopback>");
            i = end;
            continue;
        }

        let ch = input[i..].chars().next().expect("valid UTF-8 char");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn consume_optional_port(bytes: &[u8], after_ip: usize) -> usize {
    if bytes.get(after_ip) == Some(&b':') && bytes.get(after_ip + 1).is_some_and(u8::is_ascii_digit)
    {
        let digits = bytes[after_ip + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        after_ip + 1 + digits
    } else {
        after_ip
    }
}

fn truncate_utf8_with_ellipsis(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let keep = max_bytes.saturating_sub(3).min(text.len());
    let mut end = keep;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("...");
    text
}

pub(crate) fn current_epoch_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis().max(0)).unwrap_or(0)
}

pub(crate) fn duration_to_ms_u64(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
