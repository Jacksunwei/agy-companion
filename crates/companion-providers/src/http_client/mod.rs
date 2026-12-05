use std::error::Error as StdError;
use std::time::Duration;

use http::HeaderValue;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

/// Maximum `Retry-After` delay (seconds) translated into a `google.rpc.RetryInfo` detail.
/// Larger delays are omitted so downstream retry cutoffs (e.g., `> 240s`) never suppress retries.
pub const MAX_RETRY_INFO_DELAY_SECS: u64 = 120;

/// Maximum accepted byte length for an inbound/outbound `Retry-After` header value.
pub const MAX_RETRY_AFTER_HEADER_BYTES: usize = 128;

const RETRY_INFO_TYPE_URL: &str = "type.googleapis.com/google.rpc.RetryInfo";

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
