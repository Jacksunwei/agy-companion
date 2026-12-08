use std::time::Duration;

use companion_core::{OpenRouterKeyStatusRecord, SecretString};
use http::header::{self, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::provider::{OPENROUTER_HTTP_REFERER, OPENROUTER_X_TITLE};
use crate::ProviderError;
use crate::chat_completions::{read_bounded_body_strict, sanitize_chat_reqwest_error};
use crate::http_client::{
    PRECOMMIT_CONNECT_RETRY_DELAY, RotatingHttpClient, current_epoch_ms, send_with_connect_retry,
};

/// Maximum response body size accepted from `GET <base_url>/key` (128 KiB).
pub const MAX_OPENROUTER_KEY_BODY_BYTES: usize = 128 * 1024;
/// Default request timeout for OpenRouter metadata RPCs (`/key`, `/models`).
pub const DEFAULT_OPENROUTER_METADATA_TIMEOUT: Duration = Duration::from_secs(15);

const MAX_KEY_LABEL_LEN: usize = 128;
const MAX_LIMIT_RESET_LEN: usize = 32;
const MAX_RATE_LIMIT_INTERVAL_LEN: usize = 32;

/// Parsed spend, credit limit, BYOK, and tier status returned by OpenRouter `GET /api/v1/key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenRouterKeyInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_remaining: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_reset: Option<String>,
    pub include_byok_in_limit: bool,
    pub usage: f64,
    pub usage_daily: f64,
    pub usage_weekly: f64,
    pub usage_monthly: f64,
    pub byok_usage: f64,
    pub byok_usage_daily: f64,
    pub byok_usage_weekly: f64,
    pub byok_usage_monthly: f64,
    pub is_free_tier: bool,
    pub is_provisioning_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit_interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_model_daily_requests: Option<u64>,
    pub fetched_at_ms: u64,
}

impl OpenRouterKeyInfo {
    /// Converts this live `/api/v1/key` payload into the persistent pure DTO stored in
    /// `openrouter-quota.db`.
    pub fn to_status_record(&self, next_allowed_poll_at_ms: u64) -> OpenRouterKeyStatusRecord {
        OpenRouterKeyStatusRecord {
            label: self.label.clone(),
            limit_usd: self.limit,
            limit_remaining_usd: self.limit_remaining,
            limit_reset: self.limit_reset.clone(),
            include_byok_in_limit: self.include_byok_in_limit,
            usage_usd: self.usage,
            usage_daily_usd: self.usage_daily,
            usage_weekly_usd: self.usage_weekly,
            usage_monthly_usd: self.usage_monthly,
            byok_usage_usd: self.byok_usage,
            byok_usage_daily_usd: self.byok_usage_daily,
            byok_usage_weekly_usd: self.byok_usage_weekly,
            byok_usage_monthly_usd: self.byok_usage_monthly,
            is_free_tier: self.is_free_tier,
            rate_limit_requests: self.rate_limit_requests,
            rate_limit_interval: self.rate_limit_interval.clone(),
            free_model_daily_requests: self.free_model_daily_requests,
            fetched_at_ms: self.fetched_at_ms,
            next_allowed_poll_at_ms,
            last_error: None,
        }
    }
}

fn sanitize_optional_text(raw: Option<&Value>, max_len: usize) -> Option<String> {
    let text = raw?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect();
    if cleaned.trim().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn finite_non_negative_opt(val: Option<&Value>) -> Option<f64> {
    let raw = match val? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if raw.is_finite() && raw >= 0.0 {
        Some(raw)
    } else {
        None
    }
}

fn finite_non_negative_or_zero(val: Option<&Value>) -> f64 {
    finite_non_negative_opt(val).unwrap_or(0.0)
}

/// Defensively parses an OpenRouter `GET /api/v1/key` JSON response (`{ "data": { ... } }`),
/// sanitizing all floats so `NaN`/infinite/negative values never poison SQLite or JSON.
pub fn parse_openrouter_key_info(
    body: &[u8],
    fetched_at_ms: u64,
) -> Result<OpenRouterKeyInfo, ProviderError> {
    let parsed: Value = serde_json::from_slice(body).map_err(|_| {
        ProviderError::Upstream("OpenRouter /key response contained invalid JSON".to_string())
    })?;
    let data = parsed
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ProviderError::Upstream("OpenRouter /key response missing 'data' object".to_string())
        })?;

    let is_free_tier = data
        .get("is_free_tier")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_provisioning_key = data
        .get("is_provisioning_key")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_byok_in_limit = data
        .get("include_byok_in_limit")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let rate_limit_obj = data.get("rate_limit").and_then(Value::as_object);
    let rate_limit_requests = rate_limit_obj
        .and_then(|rl| rl.get("requests"))
        .and_then(Value::as_u64);
    let rate_limit_interval = sanitize_optional_text(
        rate_limit_obj.and_then(|rl| rl.get("interval")),
        MAX_RATE_LIMIT_INTERVAL_LEN,
    );

    let free_model_daily_requests = data
        .get("free_model_daily_requests")
        .and_then(Value::as_u64)
        .or(if is_free_tier { Some(50) } else { None });

    Ok(OpenRouterKeyInfo {
        label: sanitize_optional_text(data.get("label"), MAX_KEY_LABEL_LEN),
        limit: finite_non_negative_opt(data.get("limit")),
        limit_remaining: finite_non_negative_opt(data.get("limit_remaining")),
        limit_reset: sanitize_optional_text(data.get("limit_reset"), MAX_LIMIT_RESET_LEN),
        include_byok_in_limit,
        usage: finite_non_negative_or_zero(data.get("usage")),
        usage_daily: finite_non_negative_or_zero(data.get("usage_daily")),
        usage_weekly: finite_non_negative_or_zero(data.get("usage_weekly")),
        usage_monthly: finite_non_negative_or_zero(data.get("usage_monthly")),
        byok_usage: finite_non_negative_or_zero(data.get("byok_usage")),
        byok_usage_daily: finite_non_negative_or_zero(data.get("byok_usage_daily")),
        byok_usage_weekly: finite_non_negative_or_zero(data.get("byok_usage_weekly")),
        byok_usage_monthly: finite_non_negative_or_zero(data.get("byok_usage_monthly")),
        is_free_tier,
        is_provisioning_key,
        rate_limit_requests,
        rate_limit_interval,
        free_model_daily_requests,
        fetched_at_ms,
    })
}

/// Fetches OpenRouter API key metadata, spend, and credit limits from `GET <base_url>/key`
/// using header-only Bearer authentication, bounded `128 KiB` body read, and a single transient
/// pre-commit connect retry (S3).
pub async fn fetch_openrouter_key_info(
    client: &RotatingHttpClient,
    key_url: &Url,
    api_key: &SecretString,
    timeout: Duration,
) -> Result<OpenRouterKeyInfo, ProviderError> {
    fetch_openrouter_key_info_with_retry_delay(
        client,
        key_url,
        api_key,
        timeout,
        PRECOMMIT_CONNECT_RETRY_DELAY,
    )
    .await
}

pub(crate) async fn fetch_openrouter_key_info_with_retry_delay(
    client: &RotatingHttpClient,
    key_url: &Url,
    api_key: &SecretString,
    timeout: Duration,
    retry_delay: Duration,
) -> Result<OpenRouterKeyInfo, ProviderError> {
    let mut auth_header =
        HeaderValue::from_str(&format!("Bearer {}", api_key.expose())).map_err(|_| {
            ProviderError::InvalidConfig(
                "OpenRouter API key contains invalid header chars".to_string(),
            )
        })?;
    auth_header.set_sensitive(true);

    let effective_timeout = timeout.min(DEFAULT_OPENROUTER_METADATA_TIMEOUT);
    let wake_epoch = client.wake_detector().check_and_advance();

    let response = send_with_connect_retry(
        || {
            client
                .client()
                .get(key_url.clone())
                .timeout(effective_timeout)
                .header(header::AUTHORIZATION, auth_header.clone())
                .header(header::ACCEPT, "application/json")
                .header("HTTP-Referer", OPENROUTER_HTTP_REFERER)
                .header("X-Title", OPENROUTER_X_TITLE)
        },
        "openrouter",
        "key-info",
        wake_epoch,
        retry_delay,
        effective_timeout,
    )
    .await
    .map_err(|err| sanitize_chat_reqwest_error(err.error, "OpenRouter"))?;

    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        return match code {
            401 | 403 => Err(ProviderError::AuthExpired(
                "OpenRouter API key was rejected — check your key in Antigravity Companion settings"
                    .to_string(),
            )),
            429 => Err(ProviderError::Upstream(
                "OpenRouter rate limit exceeded while checking API key status".to_string(),
            )),
            _ => Err(ProviderError::Upstream(format!(
                "OpenRouter /key request failed with HTTP {code}"
            ))),
        };
    }

    let body = read_bounded_body_strict(
        response,
        MAX_OPENROUTER_KEY_BODY_BYTES,
        "OpenRouter",
        "/key response",
    )
    .await?;

    parse_openrouter_key_info(&body, current_epoch_ms())
}
