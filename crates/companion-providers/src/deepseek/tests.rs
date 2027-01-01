use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::get;
use companion_core::SecretString;
use tokio::net::TcpListener;

use super::balance::parse_deepseek_balance_response;
use super::{
    deepseek_balance_url, fetch_deepseek_balance, fetch_deepseek_balance_from_url,
    is_deepseek_balance_auth_error, is_deepseek_official_host,
};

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
    let snap2 =
        parse_deepseek_balance_response(unavailable, "deepseek", 42).expect("unavailable balance");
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

    let ok =
        fetch_deepseek_balance_from_url(&format!("http://{addr}/ok"), &key, "deepseek", timeout)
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

    let err_401 =
        fetch_deepseek_balance_from_url(&format!("http://{addr}/401"), &key, "deepseek", timeout)
            .await
            .expect_err("401");
    assert!(is_deepseek_balance_auth_error(&err_401));
    assert!(!err_401.contains(secret));
    assert!(!err_401.contains("RAW_SECRET_BODY_401"));

    let err_429 =
        fetch_deepseek_balance_from_url(&format!("http://{addr}/429"), &key, "deepseek", timeout)
            .await
            .expect_err("429");
    assert!(err_429.contains("429"));
    assert!(!err_429.contains("RAW_SECRET_BODY_429"));

    let err_500 =
        fetch_deepseek_balance_from_url(&format!("http://{addr}/500"), &key, "deepseek", timeout)
            .await
            .expect_err("500");
    assert!(err_500.contains("500"));
    assert!(!err_500.contains("RAW_SECRET_BODY_500"));

    handle.abort();
}

#[test]
fn normalizes_negative_zero_balance_strings_to_positive_zero() {
    let body = br#"{
        "is_available": true,
        "balance_infos": [{
            "currency": "USD",
            "total_balance": "-0.00",
            "granted_balance": "-0.0",
            "topped_up_balance": "-0"
        }]
    }"#;
    let snap = parse_deepseek_balance_response(body, "deepseek", 1).expect("parse -0.00");
    let info = &snap.balance_infos[0];
    assert_eq!(info.total_balance, 0.0);
    assert!(info.total_balance.is_sign_positive());
    assert!(info.granted_balance.is_sign_positive());
    assert!(info.topped_up_balance.is_sign_positive());
    let serialized = serde_json::to_string(&snap).expect("serialize");
    assert!(!serialized.contains("-0.0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_from_url_rejects_oversized_body_and_redirects() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::http::HeaderValue;
    use axum::response::IntoResponse;

    let followed_redirect = Arc::new(AtomicBool::new(false));
    let followed_clone = Arc::clone(&followed_redirect);

    let app = Router::new()
        .route(
            "/oversized",
            get(|| async {
                let pad = "a".repeat(super::MAX_DEEPSEEK_BALANCE_BODY_BYTES + 1024);
                (StatusCode::OK, format!(r#"{{"pad":"{pad}"}}"#))
            }),
        )
        .route(
            "/redirect",
            get(|| async {
                let mut resp = (StatusCode::FOUND, "").into_response();
                resp.headers_mut()
                    .insert(header::LOCATION, HeaderValue::from_static("/target"));
                resp
            }),
        )
        .route(
            "/target",
            get(move || {
                let followed = Arc::clone(&followed_clone);
                async move {
                    followed.store(true, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        r#"{"is_available":true,"balance_infos":[]}"#,
                    )
                }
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

    let key = SecretString::new("sk-deepseek-s3-test-key".to_string());
    let timeout = Duration::from_secs(5);

    let oversized_err = fetch_deepseek_balance_from_url(
        &format!("http://{addr}/oversized"),
        &key,
        "deepseek",
        timeout,
    )
    .await
    .expect_err("oversized body must be rejected");
    assert!(oversized_err.contains("exceeded"));

    let redirect_err = fetch_deepseek_balance_from_url(
        &format!("http://{addr}/redirect"),
        &key,
        "deepseek",
        timeout,
    )
    .await
    .expect_err("302 redirect must be rejected");
    assert!(redirect_err.contains("302"));
    assert!(
        !followed_redirect.load(Ordering::SeqCst),
        "Policy::none() must never follow redirects"
    );

    handle.abort();
}
