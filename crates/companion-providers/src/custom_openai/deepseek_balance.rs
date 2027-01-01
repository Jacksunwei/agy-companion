use std::time::Duration;

use companion_core::{
    SecretString, is_placeholder_api_key, validate_custom_endpoint_api_key, validate_upstream_url,
};
use http::header::{self, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::{Origin, Url};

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

/// Returns `true` strictly when `base_url` is a valid `https://` URL whose host is
/// `deepseek.com` or a subdomain `*.deepseek.com`, with no embedded credentials.
pub fn is_deepseek_official_host(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    if trimmed.is_empty() || validate_upstream_url(trimmed).is_err() {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !matches!(parsed.origin(), Origin::Tuple(..))
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    host_lower == "deepseek.com" || host_lower.ends_with(".deepseek.com")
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
    Ok(parsed)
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

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use axum::Router;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn host_validation_accepts_only_https_official_deepseek_hosts() {
        assert!(is_deepseek_official_host("https://api.deepseek.com"));
        assert!(is_deepseek_official_host("https://api.deepseek.com/v1"));
        assert!(is_deepseek_official_host("https://deepseek.com/v1"));
        assert!(is_deepseek_official_host(
            "https://API.DEEPSEEK.COM:8443/v1"
        ));
        assert!(is_deepseek_official_host(
            "https://beta.api.deepseek.com/v1"
        ));

        assert!(!is_deepseek_official_host("http://api.deepseek.com/v1"));
        assert!(!is_deepseek_official_host("https://evildeepseek.com/v1"));
        assert!(!is_deepseek_official_host(
            "https://deepseek.com.evil.com/v1"
        ));
        assert!(!is_deepseek_official_host(
            "https://user:pass@api.deepseek.com/v1"
        ));
        assert!(!is_deepseek_official_host("http://127.0.0.1:4000/v1"));
        assert!(!is_deepseek_official_host(""));
        assert!(!is_deepseek_official_host("not-a-url"));
    }

    #[test]
    fn balance_url_derives_origin_plus_user_balance() {
        assert_eq!(
            deepseek_balance_url("https://api.deepseek.com/v1").as_deref(),
            Some("https://api.deepseek.com/user/balance")
        );
        assert_eq!(
            deepseek_balance_url("https://api.deepseek.com:443/v1/chat/completions").as_deref(),
            Some("https://api.deepseek.com/user/balance")
        );
        assert_eq!(
            deepseek_balance_url("https://api.deepseek.com:8443/v1").as_deref(),
            Some("https://api.deepseek.com:8443/user/balance")
        );
        assert_eq!(deepseek_balance_url("http://api.deepseek.com/v1"), None);
        assert_eq!(deepseek_balance_url("https://api.openai.com/v1"), None);
    }

    #[test]
    fn parses_valid_usd_and_cny_balances_and_is_available_false() {
        let body = br#"{
            "is_available": true,
            "balance_infos": [
                {
                    "currency": "CNY",
                    "total_balance": "110.50",
                    "granted_balance": "10.00",
                    "topped_up_balance": "100.50"
                },
                {
                    "currency": "usd",
                    "total_balance": "12.25",
                    "granted_balance": "0.00",
                    "topped_up_balance": "12.25"
                }
            ]
        }"#;
        let snap = parse_deepseek_balance_response(body, "deepseek", 1_700_000_000_000)
            .expect("valid balance");
        assert_eq!(snap.endpoint_id, "deepseek");
        assert!(snap.is_available);
        assert_eq!(snap.fetched_at_ms, 1_700_000_000_000);
        assert_eq!(snap.balance_infos.len(), 2);
        assert_eq!(snap.balance_infos[0].currency, "CNY");
        assert!((snap.balance_infos[0].total_balance - 110.50).abs() < 1e-9);
        assert!((snap.balance_infos[0].granted_balance - 10.00).abs() < 1e-9);
        assert!((snap.balance_infos[0].topped_up_balance - 100.50).abs() < 1e-9);
        assert_eq!(snap.balance_infos[1].currency, "USD");
        assert!((snap.balance_infos[1].total_balance - 12.25).abs() < 1e-9);

        let unavailable = br#"{"is_available": false, "balance_infos": []}"#;
        let snap2 = parse_deepseek_balance_response(unavailable, "deepseek", 42)
            .expect("unavailable balance");
        assert!(!snap2.is_available);
        assert!(snap2.balance_infos.is_empty());
    }

    #[test]
    fn rejects_negative_nan_and_malformed_balance_fields() {
        let neg = br#"{
            "is_available": true,
            "balance_infos": [{
                "currency": "USD",
                "total_balance": "-1.00",
                "granted_balance": "0.00",
                "topped_up_balance": "0.00"
            }]
        }"#;
        assert!(parse_deepseek_balance_response(neg, "deepseek", 1).is_err());

        let nan = br#"{
            "is_available": true,
            "balance_infos": [{
                "currency": "USD",
                "total_balance": "NaN",
                "granted_balance": "0.00",
                "topped_up_balance": "0.00"
            }]
        }"#;
        assert!(parse_deepseek_balance_response(nan, "deepseek", 1).is_err());

        let inf = br#"{
            "is_available": true,
            "balance_infos": [{
                "currency": "USD",
                "total_balance": "inf",
                "granted_balance": "0.00",
                "topped_up_balance": "0.00"
            }]
        }"#;
        assert!(parse_deepseek_balance_response(inf, "deepseek", 1).is_err());

        assert!(parse_deepseek_balance_response(b"{}", "deepseek", 1).is_err());
        assert!(parse_deepseek_balance_response(b"not-json", "deepseek", 1).is_err());
    }

    #[tokio::test]
    async fn fetch_rejects_non_deepseek_host_without_network_call() {
        let key = SecretString::new("sk-deepseek-secret-never-sent".to_string());
        let err = fetch_deepseek_balance("https://api.openai.com/v1", &key, "openai")
            .await
            .expect_err("non-deepseek host must be rejected");
        assert!(err.contains("deepseek.com"));
        assert!(!err.contains("sk-deepseek-secret-never-sent"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_from_url_handles_200_401_429_500_and_redacts_secrets() {
        let secret = "sk-deepseek-live-secret-9999";
        let app = Router::new()
            .route(
                "/ok",
                get(move |headers: HeaderMap| async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    assert_eq!(auth, Some("Bearer sk-deepseek-live-secret-9999"));
                    let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok());
                    assert_eq!(accept, Some("application/json"));
                    (
                        StatusCode::OK,
                        r#"{"is_available":true,"balance_infos":[{"currency":"USD","total_balance":"12.50","granted_balance":"2.50","topped_up_balance":"10.00"}]}"#,
                    )
                }),
            )
            .route(
                "/unavailable",
                get(|| async {
                    (
                        StatusCode::OK,
                        r#"{"is_available":false,"balance_infos":[{"currency":"CNY","total_balance":"0.00","granted_balance":"0.00","topped_up_balance":"0.00"}]}"#,
                    )
                }),
            )
            .route(
                "/401",
                get(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        r#"{"error":"RAW_SECRET_BODY_401 sk-deepseek-live-secret-9999"}"#,
                    )
                }),
            )
            .route(
                "/429",
                get(|| async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        r#"{"error":"RAW_SECRET_BODY_429"}"#,
                    )
                }),
            )
            .route(
                "/500",
                get(|| async {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        r#"{"error":"RAW_SECRET_BODY_500"}"#,
                    )
                }),
            );

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        tokio::task::yield_now().await;

        let key = SecretString::new(secret.to_string());
        let timeout = Duration::from_secs(5);

        let ok = fetch_deepseek_balance_from_url(
            &format!("http://{addr}/ok"),
            &key,
            "deepseek",
            timeout,
        )
        .await
        .expect("200 ok");
        assert!(ok.is_available);
        assert_eq!(ok.endpoint_id, "deepseek");
        assert_eq!(ok.balance_infos.len(), 1);
        assert_eq!(ok.balance_infos[0].currency, "USD");
        assert!((ok.balance_infos[0].total_balance - 12.50).abs() < 1e-9);
        assert!(ok.fetched_at_ms > 0);

        let unavail = fetch_deepseek_balance_from_url(
            &format!("http://{addr}/unavailable"),
            &key,
            "deepseek",
            timeout,
        )
        .await
        .expect("200 unavailable");
        assert!(!unavail.is_available);
        assert_eq!(unavail.balance_infos[0].currency, "CNY");

        let err_401 = fetch_deepseek_balance_from_url(
            &format!("http://{addr}/401"),
            &key,
            "deepseek",
            timeout,
        )
        .await
        .expect_err("401");
        assert!(is_deepseek_balance_auth_error(&err_401));
        assert!(!err_401.contains(secret));
        assert!(!err_401.contains("RAW_SECRET_BODY_401"));

        let err_429 = fetch_deepseek_balance_from_url(
            &format!("http://{addr}/429"),
            &key,
            "deepseek",
            timeout,
        )
        .await
        .expect_err("429");
        assert!(err_429.contains("429"));
        assert!(!err_429.contains("RAW_SECRET_BODY_429"));

        let err_500 = fetch_deepseek_balance_from_url(
            &format!("http://{addr}/500"),
            &key,
            "deepseek",
            timeout,
        )
        .await
        .expect_err("500");
        assert!(err_500.contains("500"));
        assert!(!err_500.contains("RAW_SECRET_BODY_500"));

        handle.abort();
    }
}
