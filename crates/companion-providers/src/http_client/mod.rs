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

/// HTTP/2 PING keepalive interval for Codex ALPN clients.
pub const CODEX_H2_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// HTTP/2 PING keepalive response timeout for Codex ALPN clients.
pub const CODEX_H2_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum Attempt 1 elapsed duration eligible for a bounded pre-commit connect retry.
pub const PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED: Duration = Duration::from_secs(2);

/// Wake-grace delay inserted before Attempt 2 on an eligible pre-commit connect failure.
pub const PRECOMMIT_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(750);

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
                tracing::debug!(
                    provider,
                    model = %model,
                    error_kind,
                    elapsed_ms = duration_to_ms_u64(attempt1_elapsed),
                    retry_delay_ms = duration_to_ms_u64(retry_delay),
                    wake_epoch,
                    error = %sanitized,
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
                        let total_elapsed = started_at.elapsed();
                        tracing::warn!(
                            provider,
                            model = %model,
                            error_kind = error_kind2,
                            elapsed_ms = duration_to_ms_u64(total_elapsed),
                            retried = true,
                            wake_epoch,
                            error = %sanitized2,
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
                tracing::warn!(
                    provider,
                    model = %model,
                    error_kind,
                    elapsed_ms = duration_to_ms_u64(attempt1_elapsed),
                    retried = false,
                    wake_epoch,
                    error = %sanitized,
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
                tracing::warn!(
                    error = %err.without_url(),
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

pub(crate) fn current_epoch_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis().max(0)).unwrap_or(0)
}

pub(crate) fn duration_to_ms_u64(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
