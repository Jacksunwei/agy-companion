use std::time::Duration;

use companion_core::{SecretString, is_placeholder_api_key, validate_custom_endpoint_api_key};
use http::header::{self, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::is_deepseek_official_host;
use crate::gemini::url::is_loopback_url;
use crate::http_client::{
    OUTBOUND_MAX_CONNECT_TIMEOUT, OUTBOUND_USER_AGENT, current_epoch_ms,
    format_sanitized_reqwest_error,
};

/// Default request timeout for `GET https://api.deepseek.com/user/balance`.
pub const DEFAULT_DEEPSEEK_BALANCE_TIMEOUT: Duration = Duration::from_secs(10);
/// Strict upper bound on DeepSeek `/user/balance` response payload size (64 KiB).
pub const MAX_DEEPSEEK_BALANCE_BODY_BYTES: usize = 64 * 1024;
const MAX_BALANCE_INFOS: usize = 16;
const MAX_CURRENCY_CODE_LEN: usize = 16;
const DEEPSEEK_AUTH_ERROR_MSG: &str = "Authentication failed (HTTP 401) — check DeepSeek API key";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeepSeekCurrencyBalance {
    pub currency: String,
    pub total_balance: f64,
    pub granted_balance: f64,
    pub topped_up_balance: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeepSeekBalanceSnapshot {
    pub endpoint_id: String,
    pub is_available: bool,
    pub balance_infos: Vec<DeepSeekCurrencyBalance>,
    pub fetched_at_ms: i64,
}

/// Derives `https://<host>[:<port>]/user/balance` for an official DeepSeek `base_url`,
/// returning `None` for any non-official, non-HTTPS, or invalid URL.
pub fn deepseek_balance_url(base_url: &str) -> Option<String> {
    if !is_deepseek_official_host(base_url) {
        return None;
    }
    let parsed = Url::parse(base_url.trim()).ok()?;
    let origin = parsed.origin().ascii_serialization();
    let candidate = format!("{origin}/user/balance");
    let reparsed = Url::parse(&candidate).ok()?;
    if reparsed.scheme() != "https"
        || reparsed.host_str() != parsed.host_str()
        || reparsed.port_or_known_default() != parsed.port_or_known_default()
        || !reparsed.username().is_empty()
        || reparsed.password().is_some()
        || reparsed.query().is_some()
        || reparsed.fragment().is_some()
        || reparsed.path() != "/user/balance"
    {
        return None;
    }
    Some(candidate)
}

/// Returns `true` when an error message from [`fetch_deepseek_balance`] represents a terminal
/// HTTP 401 authentication failure.
pub fn is_deepseek_balance_auth_error(err: &str) -> bool {
    err.contains("HTTP 401")
}

fn parse_non_negative_decimal(value: Option<&Value>, field: &str) -> Result<f64, String> {
    let parsed = match value {
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(format!("invalid DeepSeek balance field '{field}'"));
            }
            trimmed
                .parse::<f64>()
                .map_err(|_| format!("invalid DeepSeek balance field '{field}'"))?
        }
        Some(Value::Number(num)) => num
            .as_f64()
            .ok_or_else(|| format!("invalid DeepSeek balance field '{field}'"))?,
        _ => {
            return Err(format!(
                "missing or invalid DeepSeek balance field '{field}'"
            ));
        }
    };
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(format!(
            "DeepSeek balance field '{field}' must be finite and non-negative"
        ));
    }
    Ok(if parsed == 0.0 { 0.0 } else { parsed })
}

fn parse_currency_code(value: Option<&Value>) -> Result<String, String> {
    let raw = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing DeepSeek balance currency".to_string())?;
    if raw.len() > MAX_CURRENCY_CODE_LEN || !raw.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("invalid DeepSeek balance currency".to_string());
    }
    Ok(raw.to_ascii_uppercase())
}

pub(crate) fn parse_deepseek_balance_response(
    body: &[u8],
    endpoint_id: &str,
    fetched_at_ms: i64,
) -> Result<DeepSeekBalanceSnapshot, String> {
    let parsed: Value = serde_json::from_slice(body)
        .map_err(|_| "DeepSeek balance response was not valid JSON".to_string())?;
    let root = parsed
        .as_object()
        .ok_or_else(|| "DeepSeek balance response must be a JSON object".to_string())?;

    let is_available = root
        .get("is_available")
        .and_then(Value::as_bool)
        .ok_or_else(|| "DeepSeek balance response missing boolean 'is_available'".to_string())?;

    let mut balance_infos = Vec::new();
    match root.get("balance_infos") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items.iter().take(MAX_BALANCE_INFOS) {
                let obj = item.as_object().ok_or_else(|| {
                    "DeepSeek balance_infos entries must be JSON objects".to_string()
                })?;
                let currency = parse_currency_code(obj.get("currency"))?;
                let total_balance =
                    parse_non_negative_decimal(obj.get("total_balance"), "total_balance")?;
                let granted_balance =
                    parse_non_negative_decimal(obj.get("granted_balance"), "granted_balance")?;
                let topped_up_balance =
                    parse_non_negative_decimal(obj.get("topped_up_balance"), "topped_up_balance")?;
                balance_infos.push(DeepSeekCurrencyBalance {
                    currency,
                    total_balance,
                    granted_balance,
                    topped_up_balance,
                });
            }
        }
        Some(_) => {
            return Err("DeepSeek balance response field 'balance_infos' must be an array".into());
        }
    }

    Ok(DeepSeekBalanceSnapshot {
        endpoint_id: endpoint_id.to_string(),
        is_available,
        balance_infos,
        fetched_at_ms,
    })
}

fn build_bearer_header(api_key: &SecretString) -> Result<HeaderValue, String> {
    let raw = api_key.expose();
    if raw.trim().is_empty() || is_placeholder_api_key(raw) {
        return Err("DeepSeek API key is not configured".to_string());
    }
    let clean = validate_custom_endpoint_api_key(raw).map_err(|err| err.to_string())?;
    let mut hv = HeaderValue::from_str(&format!("Bearer {clean}"))
        .map_err(|_| "DeepSeek API key contains invalid header characters".to_string())?;
    hv.set_sensitive(true);
    Ok(hv)
}

/// Fetches account balance from `GET https://<host>[:<port>]/user/balance` for an official
/// DeepSeek `base_url`. Rejects non-DeepSeek hosts immediately without making any network call.
pub async fn fetch_deepseek_balance(
    base_url: &str,
    api_key: &SecretString,
    endpoint_id: &str,
) -> Result<DeepSeekBalanceSnapshot, String> {
    let url = deepseek_balance_url(base_url).ok_or_else(|| {
        "DeepSeek balance is only supported for official deepseek.com hosts".to_string()
    })?;
    fetch_deepseek_balance_from_url(&url, api_key, endpoint_id, DEFAULT_DEEPSEEK_BALANCE_TIMEOUT)
        .await
}

/// Internal helper that fetches DeepSeek balance from an explicit URL (either official
/// `https://*.deepseek.com` or loopback `http://127.0.0.1` / `http://localhost` for local
/// mock-server tests). Enforces S2/S3 (no redirects, 64 KiB body cap, zero key leakage).
#[doc(hidden)]
pub async fn fetch_deepseek_balance_from_url(
    url: &str,
    api_key: &SecretString,
    endpoint_id: &str,
    timeout: Duration,
) -> Result<DeepSeekBalanceSnapshot, String> {
    if timeout.is_zero() {
        return Err("DeepSeek balance request timeout must be greater than 0".to_string());
    }
    let parsed =
        Url::parse(url.trim()).map_err(|_| "invalid DeepSeek balance request URL".to_string())?;
    let loopback = is_loopback_url(&parsed);
    if !loopback && !is_deepseek_official_host(url) {
        return Err(
            "DeepSeek balance is only supported for official deepseek.com hosts".to_string(),
        );
    }

    let auth_header = build_bearer_header(api_key)?;
    let connect_timeout = timeout.min(OUTBOUND_MAX_CONNECT_TIMEOUT);
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(OUTBOUND_USER_AGENT);
    if loopback {
        builder = builder.no_proxy();
    }
    let client = builder
        .build()
        .map_err(|_| "failed to build DeepSeek balance HTTP client".to_string())?;

    let mut response = client
        .get(parsed)
        .timeout(timeout)
        .header(header::AUTHORIZATION, auth_header)
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|err| {
            format!(
                "DeepSeek balance request failed: {}",
                format_sanitized_reqwest_error(&err.without_url())
            )
        })?;

    let status = response.status().as_u16();
    match status {
        200..300 => {
            if response
                .content_length()
                .is_some_and(|len| len > MAX_DEEPSEEK_BALANCE_BODY_BYTES as u64)
            {
                return Err(format!(
                    "DeepSeek balance response exceeded {MAX_DEEPSEEK_BALANCE_BODY_BYTES}-byte limit"
                ));
            }
            let mut body = Vec::new();
            let mut total_bytes: usize = 0;
            while let Some(chunk) = response.chunk().await.map_err(|err| {
                format!(
                    "DeepSeek balance response stream failed: {}",
                    format_sanitized_reqwest_error(&err.without_url())
                )
            })? {
                total_bytes = total_bytes.saturating_add(chunk.len());
                if total_bytes > MAX_DEEPSEEK_BALANCE_BODY_BYTES {
                    return Err(format!(
                        "DeepSeek balance response exceeded {MAX_DEEPSEEK_BALANCE_BODY_BYTES}-byte limit"
                    ));
                }
                body.extend_from_slice(&chunk);
            }
            let fetched_at_ms = i64::try_from(current_epoch_ms()).unwrap_or(i64::MAX);
            parse_deepseek_balance_response(&body, endpoint_id, fetched_at_ms)
        }
        401 => Err(DEEPSEEK_AUTH_ERROR_MSG.to_string()),
        403 => Err("DeepSeek access denied (HTTP 403)".to_string()),
        429 => Err("DeepSeek rate limit exceeded (HTTP 429)".to_string()),
        code => Err(format!("DeepSeek balance request failed (HTTP {code})")),
    }
}
