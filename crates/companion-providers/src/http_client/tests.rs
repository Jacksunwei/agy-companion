use std::error::Error as StdError;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use serde_json::json;
use tokio::net::TcpListener;

use super::*;

#[derive(Debug)]
struct SyntheticError {
    msg: &'static str,
    source: Option<Box<SyntheticError>>,
}

impl fmt::Display for SyntheticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.msg)
    }
}

impl StdError for SyntheticError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source.as_deref().map(|e| e as &dyn StdError)
    }
}

#[test]
fn parse_retry_after_ms_handles_delta_seconds_http_dates_and_invalid_inputs() {
    assert_eq!(parse_retry_after_ms(Some("120"), 1_000), Some(120_000));
    assert_eq!(parse_retry_after_ms(Some("  45  "), 1_000), Some(45_000));
    assert_eq!(parse_retry_after_ms(Some("0"), 1_000), Some(0));
    assert_eq!(
        parse_retry_after_ms(Some(&u64::MAX.to_string()), 0),
        Some(u64::MAX)
    );

    // IMF-fixdate / RFC 2822: Wed, 21 Oct 2015 07:28:00 GMT == 1_445_412_480_000 ms
    assert_eq!(
        parse_retry_after_ms(Some("Wed, 21 Oct 2015 07:28:00 GMT"), 1_445_412_420_000),
        Some(60_000)
    );
    assert_eq!(
        parse_retry_after_ms(Some("Wed, 21 Oct 2015 07:28:00 GMT"), 1_500_000_000_000),
        Some(0)
    );

    assert_eq!(parse_retry_after_ms(None, 0), None);
    assert_eq!(parse_retry_after_ms(Some(""), 0), None);
    assert_eq!(parse_retry_after_ms(Some("   "), 0), None);
    assert_eq!(parse_retry_after_ms(Some("-1"), 0), None);
    assert_eq!(parse_retry_after_ms(Some("not-a-date"), 0), None);
}

#[test]
fn validate_retry_after_header_accepts_safe_values_and_rejects_crlf_control_or_oversized() {
    assert_eq!(
        validate_retry_after_header(Some("30")).as_deref(),
        Some("30")
    );
    assert_eq!(
        validate_retry_after_header(Some("  Wed, 21 Oct 2015 07:28:00 GMT  ")).as_deref(),
        Some("Wed, 21 Oct 2015 07:28:00 GMT")
    );

    let max_len_ok = "1".repeat(MAX_RETRY_AFTER_HEADER_BYTES);
    assert_eq!(
        validate_retry_after_header(Some(&max_len_ok)),
        Some(max_len_ok)
    );

    let too_long = "1".repeat(MAX_RETRY_AFTER_HEADER_BYTES + 1);
    assert_eq!(validate_retry_after_header(Some(&too_long)), None);

    for bad in [
        "",
        "   ",
        "10\r\nX-Injected: 1",
        "10\r\n",
        "\n10",
        "10\r",
        "10\0",
        "10\t20",
        "10\x7f",
        "10\u{00A0}",
        "10s🔥",
    ] {
        assert_eq!(
            validate_retry_after_header(Some(bad)),
            None,
            "expected rejection for {bad:?}"
        );
    }
    assert_eq!(validate_retry_after_header(None), None);
}

#[test]
fn attach_retry_info_enforces_1_to_120_second_bounds() {
    let base_err = || {
        json!({
            "error": {
                "code": 429,
                "message": "rate limited",
                "status": "RESOURCE_EXHAUSTED"
            }
        })
    };

    // None and 0ms omit details.
    for omitted in [
        None,
        Some(0),
        Some(MAX_RETRY_INFO_DELAY_SECS * 1_000 + 1),
        Some(300_000),
    ] {
        let mut val = base_err();
        attach_retry_info(&mut val, omitted);
        assert!(
            val["error"].get("details").is_none(),
            "details must be omitted for {omitted:?}"
        );
    }

    // 1ms..=120_000ms attaches rounded-up seconds in 1..=120s.
    for (ms, expected_delay) in [
        (1, "1s"),
        (999, "1s"),
        (1_000, "1s"),
        (1_001, "2s"),
        (30_000, "30s"),
        (MAX_RETRY_INFO_DELAY_SECS * 1_000, "120s"),
    ] {
        let mut val = base_err();
        attach_retry_info(&mut val, Some(ms));
        assert_eq!(
            val["error"]["details"],
            json!([{
                "@type": "type.googleapis.com/google.rpc.RetryInfo",
                "retryDelay": expected_delay,
            }]),
            "unexpected RetryInfo for {ms}ms"
        );
    }
}

#[test]
fn classify_connect_error_chain_distinguishes_dns_tls_and_generic_connect() {
    let dns_nested = SyntheticError {
        msg: "client error (Connect)",
        source: Some(Box::new(SyntheticError {
            msg: "failed to lookup address information: nodename nor servname provided",
            source: None,
        })),
    };
    assert_eq!(classify_connect_error_chain(&dns_nested), "dns");

    let dns_resolve = SyntheticError {
        msg: "dns error: could not resolve host",
        source: None,
    };
    assert_eq!(classify_connect_error_chain(&dns_resolve), "dns");

    let tls_nested = SyntheticError {
        msg: "client error (Connect)",
        source: Some(Box::new(SyntheticError {
            msg: "TLS handshake failed: invalid peer certificate",
            source: None,
        })),
    };
    assert_eq!(classify_connect_error_chain(&tls_nested), "tls");

    let ssl_err = SyntheticError {
        msg: "SSL record layer failure",
        source: None,
    };
    assert_eq!(classify_connect_error_chain(&ssl_err), "tls");

    let tcp_refused = SyntheticError {
        msg: "tcp connect error: Connection refused (os error 61)",
        source: None,
    };
    assert_eq!(classify_connect_error_chain(&tcp_refused), "connect");
}

#[tokio::test]
async fn classify_reqwest_error_kind_classifies_real_connect_timeout_and_status_errors() {
    // Windows loopback TCP connect refusal (`WSAECONNREFUSED`) takes ~2s due to SYN retransmits,
    // so give the connect-refusal client a 5s budget while keeping a short 120ms timeout client
    // for the slow-server test.
    let connect_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("connect client");
    let timeout_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(120))
        .build()
        .expect("timeout client");

    // 1. Closed loopback port -> "connect"
    let closed_port = crate::alloc_test_loopback_port();
    let connect_err = connect_client
        .get(format!("http://127.0.0.1:{closed_port}/dns-tls-trap"))
        .send()
        .await
        .expect_err("closed port must fail");
    assert_eq!(classify_reqwest_error_kind(&connect_err), "connect");

    // 2. Slow server exceeding timeout -> "timeout"
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = Router::new()
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                StatusCode::OK
            }),
        )
        .route("/err", get(|| async { StatusCode::SERVICE_UNAVAILABLE }));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let timeout_err = timeout_client
        .get(format!("http://{addr}/slow"))
        .send()
        .await
        .expect_err("slow route must time out");
    assert_eq!(classify_reqwest_error_kind(&timeout_err), "timeout");

    // 3. HTTP status error via error_for_status -> "status"
    let status_err = connect_client
        .get(format!("http://{addr}/err"))
        .send()
        .await
        .expect("status response")
        .error_for_status()
        .expect_err("503 error_for_status");
    assert_eq!(classify_reqwest_error_kind(&status_err), "status");

    server.abort();
}
