use std::sync::Arc;
use std::time::Duration;

use companion_core::{
    AuthStore, OllamaBalanceSnapshot, OllamaConfig, OllamaCredentials, OllamaIncludedUsdBalance,
    OllamaLegacyQuotaWindow,
};
use http::header;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use super::provider::{
    OLLAMA_UNAUTHORIZED_MSG, OllamaAuthSource, OllamaClientCore, build_ollama_endpoint_url,
    read_bounded_body_strict, sanitize_ollama_reqwest_error,
};
use crate::ProviderError;

pub const DEFAULT_OLLAMA_QUOTA_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_OLLAMA_QUOTA_BODY_BYTES: usize = 1024 * 1024;
const MAX_PLAN_TIER_CHARS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OllamaUsageRange {
    #[serde(rename = "24h")]
    Hours24,
    #[serde(rename = "7d")]
    Days7,
    #[serde(rename = "30d")]
    Days30,
}

impl OllamaUsageRange {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OllamaUsageTotals {
    #[serde(default)]
    pub request_count: u64,
    #[serde(default)]
    pub usage_usd: f64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OllamaUsageBucket {
    #[serde(
        default,
        alias = "time",
        alias = "bucket",
        alias = "period",
        skip_serializing_if = "Option::is_none"
    )]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub request_count: u64,
    #[serde(default)]
    pub usage_usd: f64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaUsageSnapshot {
    pub range: OllamaUsageRange,
    pub totals: OllamaUsageTotals,
    #[serde(default)]
    pub buckets: Vec<OllamaUsageBucket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OllamaQuotaError {
    #[error("{0}")]
    NotAuthenticated(String),
    #[error("{0}")]
    AuthStore(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{message}")]
    RateLimited {
        retry_after_ms: Option<u64>,
        message: String,
    },
    #[error("invalid Ollama quota response: {0}")]
    InvalidResponse(String),
    #[error("{message}")]
    Upstream {
        status: Option<u16>,
        message: String,
    },
}

impl OllamaQuotaError {
    pub fn into_provider_error(self) -> ProviderError {
        match self {
            Self::NotAuthenticated(msg) => ProviderError::NotAuthenticated(msg),
            Self::AuthStore(msg) => ProviderError::AuthStore(msg),
            Self::Forbidden(msg)
            | Self::RateLimited { message: msg, .. }
            | Self::Upstream { message: msg, .. } => ProviderError::Upstream(msg),
            Self::InvalidResponse(msg) => {
                ProviderError::Upstream(format!("invalid Ollama quota response: {msg}"))
            }
        }
    }

    pub fn retry_after_ms(&self) -> Option<u64> {
        match self {
            Self::RateLimited { retry_after_ms, .. } => *retry_after_ms,
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct OllamaQuotaClient {
    core: OllamaClientCore,
    timeout: Duration,
}

impl OllamaQuotaClient {
    pub(super) fn from_core(core: OllamaClientCore, timeout: Duration) -> Self {
        Self { core, timeout }
    }

    pub fn from_config(
        config: &OllamaConfig,
        creds: Option<&OllamaCredentials>,
    ) -> Result<Self, ProviderError> {
        let timeout = Duration::from_secs(config.timeout_secs.clamp(1, 10));
        let core = OllamaClientCore::build(
            &config.base_url,
            OllamaAuthSource::from_static_creds(creds)?,
            timeout,
        )?;
        Ok(Self { core, timeout })
    }

    pub fn from_config_and_auth_store(
        config: &OllamaConfig,
        auth_store: Arc<dyn AuthStore>,
    ) -> Result<Self, ProviderError> {
        let timeout = Duration::from_secs(config.timeout_secs.clamp(1, 10));
        let core = OllamaClientCore::build(
            &config.base_url,
            OllamaAuthSource::Store(auth_store),
            timeout,
        )?;
        Ok(Self { core, timeout })
    }

    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let raw_base = base_url.into();
        let auth = OllamaAuthSource::from_raw_api_key(api_key)?;
        let core = OllamaClientCore::build(&raw_base, auth, timeout)?;
        Ok(Self { core, timeout })
    }

    pub async fn fetch_balance(&self) -> Result<OllamaBalanceSnapshot, OllamaQuotaError> {
        self.fetch_balance_at(current_epoch_ms()).await
    }

    pub async fn fetch_balance_at(
        &self,
        now_ms: u64,
    ) -> Result<OllamaBalanceSnapshot, OllamaQuotaError> {
        let url = build_ollama_endpoint_url(
            &self.core.base_url,
            &self.core.normalized_base_url,
            &self.core.normalized_base_path,
            "/api/balance",
            None,
        )
        .map_err(|err| OllamaQuotaError::Upstream {
            status: None,
            message: err.to_string(),
        })?;

        let body = self.get_json_bytes(url, now_ms, "balance check").await?;
        parse_balance_response(&body)
    }

    pub async fn fetch_usage(
        &self,
        range: OllamaUsageRange,
    ) -> Result<OllamaUsageSnapshot, OllamaQuotaError> {
        self.fetch_usage_at(range, current_epoch_ms()).await
    }

    pub async fn fetch_usage_at(
        &self,
        range: OllamaUsageRange,
        now_ms: u64,
    ) -> Result<OllamaUsageSnapshot, OllamaQuotaError> {
        let query = format!("range={}", range.as_str());
        let url = build_ollama_endpoint_url(
            &self.core.base_url,
            &self.core.normalized_base_url,
            &self.core.normalized_base_path,
            "/api/usage",
            Some(&query),
        )
        .map_err(|err| OllamaQuotaError::Upstream {
            status: None,
            message: err.to_string(),
        })?;

        let body = self.get_json_bytes(url, now_ms, "usage check").await?;
        parse_usage_response(range, &body)
    }

    async fn get_json_bytes(
        &self,
        url: url::Url,
        now_ms: u64,
        op_name: &str,
    ) -> Result<Vec<u8>, OllamaQuotaError> {
        let auth_header = self.core.resolve_bearer_header().map_err(|err| match err {
            ProviderError::NotAuthenticated(msg) => OllamaQuotaError::NotAuthenticated(msg),
            ProviderError::AuthStore(msg) => OllamaQuotaError::AuthStore(msg),
            other => OllamaQuotaError::Upstream {
                status: None,
                message: other.to_string(),
            },
        })?;

        let response = self
            .core
            .client
            .get(url)
            .timeout(self.timeout)
            .header(header::AUTHORIZATION, auth_header)
            .header(header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|err| {
                let mapped = sanitize_ollama_reqwest_error(err);
                OllamaQuotaError::Upstream {
                    status: None,
                    message: mapped.to_string(),
                }
            })?;

        let status = response.status().as_u16();
        match status {
            200..300 => read_bounded_body_strict(
                response,
                MAX_OLLAMA_QUOTA_BODY_BYTES,
                "Ollama quota response",
            )
            .await
            .map_err(|err| OllamaQuotaError::InvalidResponse(err.to_string())),
            401 => Err(OllamaQuotaError::NotAuthenticated(
                OLLAMA_UNAUTHORIZED_MSG.to_string(),
            )),
            403 => Err(OllamaQuotaError::Forbidden(
                "Ollama Cloud access denied (HTTP 403)".to_string(),
            )),
            429 => {
                let raw_retry = response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok());
                let retry_after_ms = parse_retry_after_ms(raw_retry, now_ms);
                Err(OllamaQuotaError::RateLimited {
                    retry_after_ms,
                    message: "Ollama Cloud rate limit exceeded (HTTP 429)".to_string(),
                })
            }
            code => Err(OllamaQuotaError::Upstream {
                status: Some(code),
                message: format!("Ollama {op_name} failed with HTTP {code}"),
            }),
        }
    }
}

pub fn parse_balance_response(body: &[u8]) -> Result<OllamaBalanceSnapshot, OllamaQuotaError> {
    let parsed: Value = serde_json::from_slice(body)
        .map_err(|_| OllamaQuotaError::InvalidResponse("response was not valid JSON".into()))?;
    let root = parsed
        .as_object()
        .ok_or_else(|| OllamaQuotaError::InvalidResponse("expected a JSON object".into()))?;

    let included_obj = root.get("included").and_then(Value::as_object);
    let included = if let Some(inc) = included_obj {
        if inc.contains_key("balance_usd") || inc.contains_key("allowance_usd") {
            let balance_usd =
                extract_non_negative_finite_f64(inc.get("balance_usd")).ok_or_else(|| {
                    OllamaQuotaError::InvalidResponse("invalid included.balance_usd".into())
                })?;
            let allowance_usd = extract_non_negative_finite_f64(inc.get("allowance_usd"))
                .ok_or_else(|| {
                    OllamaQuotaError::InvalidResponse("invalid included.allowance_usd".into())
                })?;
            let period_obj = inc.get("period").and_then(Value::as_object);
            let period_from = period_obj
                .and_then(|p| p.get("from"))
                .or_else(|| inc.get("period_from"))
                .and_then(Value::as_str)
                .and_then(sanitize_short_text);
            let period_until = period_obj
                .and_then(|p| p.get("until"))
                .or_else(|| inc.get("period_until"))
                .and_then(Value::as_str)
                .and_then(sanitize_short_text);
            Some(OllamaIncludedUsdBalance {
                balance_usd,
                allowance_usd,
                period_from,
                period_until,
            })
        } else {
            None
        }
    } else {
        None
    };

    let purchased_balance_usd = match root
        .get("purchased")
        .and_then(Value::as_object)
        .and_then(|p| p.get("balance_usd"))
        .or_else(|| root.get("purchased_balance_usd"))
    {
        None | Some(Value::Null) => None,
        Some(val) => Some(extract_non_negative_finite_f64(Some(val)).ok_or_else(|| {
            OllamaQuotaError::InvalidResponse("invalid purchased balance_usd".into())
        })?),
    };

    let session = parse_legacy_window(
        included_obj
            .and_then(|inc| inc.get("session"))
            .or_else(|| root.get("session")),
        "session",
    )?;
    let weekly = parse_legacy_window(
        included_obj
            .and_then(|inc| inc.get("weekly"))
            .or_else(|| root.get("weekly")),
        "weekly",
    )?;

    if included.is_none()
        && purchased_balance_usd.is_none()
        && session.is_none()
        && weekly.is_none()
    {
        return Err(OllamaQuotaError::InvalidResponse(
            "balance response contained no recognized quota or credit fields".to_string(),
        ));
    }

    let plan_tier = root
        .get("plan_tier")
        .or_else(|| root.get("plan"))
        .or_else(|| root.get("tier"))
        .and_then(Value::as_str)
        .and_then(sanitize_short_text);

    Ok(OllamaBalanceSnapshot {
        included,
        purchased_balance_usd,
        session,
        weekly,
        plan_tier,
    })
}

pub fn parse_usage_response(
    range: OllamaUsageRange,
    body: &[u8],
) -> Result<OllamaUsageSnapshot, OllamaQuotaError> {
    #[derive(Deserialize)]
    struct RawUsageResponse {
        #[serde(default)]
        totals: OllamaUsageTotals,
        #[serde(default)]
        buckets: Vec<OllamaUsageBucket>,
    }

    let parsed: RawUsageResponse = serde_json::from_slice(body).map_err(|_| {
        OllamaQuotaError::InvalidResponse("usage response was not valid JSON".into())
    })?;

    if !parsed.totals.usage_usd.is_finite() || parsed.totals.usage_usd < 0.0 {
        return Err(OllamaQuotaError::InvalidResponse(
            "invalid totals.usage_usd".to_string(),
        ));
    }
    for bucket in &parsed.buckets {
        if !bucket.usage_usd.is_finite() || bucket.usage_usd < 0.0 {
            return Err(OllamaQuotaError::InvalidResponse(
                "invalid bucket.usage_usd".to_string(),
            ));
        }
    }

    Ok(OllamaUsageSnapshot {
        range,
        totals: parsed.totals,
        buckets: parsed.buckets,
    })
}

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

fn extract_non_negative_finite_f64(val: Option<&Value>) -> Option<f64> {
    let num = val?.as_f64()?;
    if num.is_finite() {
        Some(num.max(0.0))
    } else {
        None
    }
}

fn parse_legacy_window(
    val: Option<&Value>,
    label: &str,
) -> Result<Option<OllamaLegacyQuotaWindow>, OllamaQuotaError> {
    let Some(val) = val else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let obj = val.as_object().ok_or_else(|| {
        OllamaQuotaError::InvalidResponse(format!("invalid {label} quota window"))
    })?;
    let pct = obj
        .get("remaining_percent")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n.clamp(0.0, 100.0))
        .ok_or_else(|| {
            OllamaQuotaError::InvalidResponse(format!("invalid {label}.remaining_percent"))
        })?;
    let resets_at = obj
        .get("resets_at")
        .and_then(Value::as_str)
        .and_then(sanitize_short_text);
    Ok(Some(OllamaLegacyQuotaWindow {
        remaining_percent: pct,
        resets_at,
    }))
}

fn sanitize_short_text(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PLAN_TIER_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn current_epoch_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis().max(0)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use axum::Router;
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn parses_usd_credit_balance_schema_and_zero_allowance_free_tier() {
        let pro_json = br#"{
            "plan": "pro",
            "included": {
                "balance_usd": 14.25,
                "allowance_usd": 20.0,
                "period": { "from": "2026-12-01T00:00:00Z", "until": "2027-01-01T00:00:00Z" }
            },
            "purchased": { "balance_usd": 5.5 }
        }"#;
        let pro = parse_balance_response(pro_json).expect("pro balance");
        assert_eq!(pro.plan_tier.as_deref(), Some("pro"));
        let inc = pro.included.expect("included");
        assert!((inc.balance_usd - 14.25).abs() < 1e-9);
        assert!((inc.allowance_usd - 20.0).abs() < 1e-9);
        assert_eq!(inc.period_from.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert_eq!(inc.period_until.as_deref(), Some("2027-01-01T00:00:00Z"));
        assert_eq!(pro.purchased_balance_usd, Some(5.5));

        let payg_json = br#"{
            "included": { "balance_usd": 0.0, "allowance_usd": 0.0 },
            "purchased_balance_usd": 15.0
        }"#;
        let payg = parse_balance_response(payg_json).expect("payg");
        assert_eq!(payg.included.as_ref().unwrap().allowance_usd, 0.0);
        assert_eq!(payg.purchased_balance_usd, Some(15.0));
    }

    #[test]
    fn parses_legacy_session_and_weekly_percent_schema() {
        let legacy = br#"{
            "included": {
                "session": { "remaining_percent": 85.0, "resets_at": "2026-12-02T06:00:00Z" },
                "weekly": { "remaining_percent": 120.0 }
            }
        }"#;
        let snap = parse_balance_response(legacy).expect("legacy");
        assert_eq!(snap.session.as_ref().unwrap().remaining_percent, 85.0);
        assert_eq!(snap.weekly.as_ref().unwrap().remaining_percent, 100.0);

        assert!(matches!(
            parse_balance_response(b"{}"),
            Err(OllamaQuotaError::InvalidResponse(_))
        ));
    }

    #[test]
    fn parses_usage_snapshot_for_24h_7d_30d() {
        let json = br#"{
            "totals": {
                "request_count": 12,
                "usage_usd": 1.25,
                "input_tokens": 1000,
                "cached_input_tokens": 400,
                "output_tokens": 250
            },
            "buckets": [
                {
                    "time": "2026-12-02T00:00:00Z",
                    "request_count": 12,
                    "usage_usd": 1.25,
                    "input_tokens": 1000,
                    "cached_input_tokens": 400,
                    "output_tokens": 250
                }
            ]
        }"#;
        let snap = parse_usage_response(OllamaUsageRange::Hours24, json).expect("usage");
        assert_eq!(snap.range, OllamaUsageRange::Hours24);
        assert_eq!(snap.totals.request_count, 12);
        assert_eq!(snap.buckets.len(), 1);
        assert_eq!(
            snap.buckets[0].timestamp.as_deref(),
            Some("2026-12-02T00:00:00Z")
        );

        let neg = br#"{"totals":{"usage_usd":-0.1}}"#;
        assert!(matches!(
            parse_usage_response(OllamaUsageRange::Days7, neg),
            Err(OllamaQuotaError::InvalidResponse(_))
        ));
    }

    #[test]
    fn parse_retry_after_ms_handles_integer_seconds_and_http_date() {
        assert_eq!(parse_retry_after_ms(Some("120"), 1_000), Some(120_000));
        assert_eq!(parse_retry_after_ms(Some("0"), 1_000), Some(0));
        assert_eq!(
            parse_retry_after_ms(Some("Wed, 21 Oct 2015 07:28:00 GMT"), 1_445_412_420_000),
            Some(60_000)
        );
        assert_eq!(
            parse_retry_after_ms(Some("Wed, 21 Oct 2015 07:28:00 GMT"), 1_500_000_000_000),
            Some(0)
        );
        assert_eq!(parse_retry_after_ms(Some("invalid"), 0), None);
        assert_eq!(parse_retry_after_ms(Some("-1"), 0), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_balance_extracts_429_retry_after_and_401_without_string_parsing() {
        let app = Router::new()
            .route(
                "/api/balance",
                get(|| async {
                    let mut resp = (StatusCode::TOO_MANY_REQUESTS, r#"{"error":"rate limited"}"#)
                        .into_response();
                    resp.headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("90"));
                    resp
                }),
            )
            .route(
                "/api/usage",
                get(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        r#"{"error":"invalid credentials"}"#,
                    )
                }),
            );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let client = OllamaQuotaClient::new(
            format!("http://{addr}"),
            Some("ollama_test_key".to_string()),
            Duration::from_secs(5),
        )
        .unwrap();

        let err = client.fetch_balance_at(10_000).await.unwrap_err();
        assert_eq!(err.retry_after_ms(), Some(90_000));

        let err2 = client
            .fetch_usage_at(OllamaUsageRange::Hours24, 10_000)
            .await
            .unwrap_err();
        assert!(matches!(err2, OllamaQuotaError::NotAuthenticated(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_balance_parses_200_and_http_date_429() {
        let mode = Arc::new(std::sync::Mutex::new("ok"));
        let mode_ref = mode.clone();

        let app = Router::new().route(
            "/api/balance",
            get(move || {
                let mode_ref = mode_ref.clone();
                async move {
                    match *mode_ref.lock().unwrap() {
                        "ok" => (
                            StatusCode::OK,
                            r#"{"included":{"balance_usd":12.5,"allowance_usd":20.0},"purchased":{"balance_usd":3.0}}"#,
                        )
                            .into_response(),
                        _ => {
                            let mut resp = (
                                StatusCode::TOO_MANY_REQUESTS,
                                r#"{"error":"slow down"}"#,
                            )
                                .into_response();
                            resp.headers_mut().insert(
                                header::RETRY_AFTER,
                                HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
                            );
                            resp
                        }
                    }
                }
            }),
        );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        tokio::task::yield_now().await;

        let client = OllamaQuotaClient::new(
            format!("http://{addr}"),
            Some("ollama_test_key".to_string()),
            Duration::from_secs(5),
        )
        .unwrap();

        let snap = client.fetch_balance_at(1_445_412_400_000).await.unwrap();
        assert_eq!(snap.included.unwrap().balance_usd, 12.5);
        assert_eq!(snap.purchased_balance_usd, Some(3.0));

        *mode.lock().unwrap() = "429-date";
        let err = client
            .fetch_balance_at(1_445_412_420_000)
            .await
            .unwrap_err();
        assert_eq!(err.retry_after_ms(), Some(60_000));
    }
}
