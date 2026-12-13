use std::error::Error as StdError;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::routing::{get, post};
use companion_core::{Clock, FakeClock, WakeDetector};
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

#[test]
fn rotating_http_client_fast_path_reuses_and_cas_rebuilds_exactly_once_per_wake_epoch() {
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let detector = Arc::new(WakeDetector::with_clock(
        Arc::clone(&clock) as Arc<dyn Clock>
    ));
    let build_count = Arc::new(AtomicUsize::new(0));
    let build_count_clone = Arc::clone(&build_count);

    let rotating = RotatingHttpClient::new(Arc::clone(&detector), move || {
        build_count_clone.fetch_add(1, Ordering::SeqCst);
        reqwest::Client::builder().no_proxy().build()
    })
    .expect("init rotating client");

    assert_eq!(build_count.load(Ordering::SeqCst), 1);
    assert_eq!(rotating.wake_epoch(), 0);

    // Fast-path calls with normal awake ticks must reuse the initial client without rebuilding.
    for _ in 0..8 {
        clock.advance_awake(Duration::from_secs(5));
        let _ = rotating.client();
    }
    assert_eq!(build_count.load(Ordering::SeqCst), 1);
    assert_eq!(rotating.wake_epoch(), 0);

    // Trigger a Unix sleep wake (> 3s drift) and hammer client() concurrently from N threads.
    clock.sleep_unix(Duration::from_secs(10));
    const THREADS: usize = 8;
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let rotating = rotating.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let _ = rotating.client();
        }));
    }
    for handle in handles {
        handle.join().expect("worker join");
    }

    // CAS double-check guarantees exactly ONE rebuild for wake epoch 1 across all N threads.
    assert_eq!(rotating.wake_epoch(), 1);
    assert_eq!(build_count.load(Ordering::SeqCst), 2);

    // Subsequent calls in epoch 1 stay on the fast path.
    let _ = rotating.client();
    assert_eq!(build_count.load(Ordering::SeqCst), 2);

    // Second wake epoch triggers exactly one more rebuild.
    clock.sleep_windows_s0ix(Duration::from_secs(200));
    let _ = rotating.client();
    assert_eq!(rotating.wake_epoch(), 2);
    assert_eq!(build_count.load(Ordering::SeqCst), 3);
}

#[derive(Clone, Default)]
struct CapturingWarnSubscriber {
    events: Arc<Mutex<Vec<String>>>,
}

#[derive(Default)]
struct FieldCollector(Vec<String>);

impl tracing::field::Visit for FieldCollector {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        self.0.push(format!("{}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push(format!("{}={value}", field.name()));
    }
}

impl tracing::Subscriber for CapturingWarnSubscriber {
    fn register_callsite(
        &self,
        _metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() <= tracing::Level::WARN {
            let mut collector = FieldCollector::default();
            event.record(&mut collector);
            self.events.lock().unwrap().push(collector.0.join(" "));
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[tokio::test]
async fn is_precommit_connect_retryable_enforces_elapsed_budget_and_error_kind() {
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

    let (fail_base_url, accepted, fail_server) =
        crate::spawn_instant_connect_fail_https_server().await;
    let connect_err = connect_client
        .get(format!("{fail_base_url}/connect"))
        .send()
        .await
        .expect_err("instant-fail TLS server must fail during connect");
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
    assert!(connect_err.is_connect() && !connect_err.is_timeout());
    fail_server.abort();

    // Within <= 2s elapsed and strictly below effective_timeout -> eligible.
    assert!(is_precommit_connect_retryable(
        &connect_err,
        Duration::from_millis(0),
        PRECOMMIT_CONNECT_RETRY_DELAY,
        Duration::from_secs(10),
    ));
    assert!(is_precommit_connect_retryable(
        &connect_err,
        PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED,
        PRECOMMIT_CONNECT_RETRY_DELAY,
        Duration::from_secs(10),
    ));
    // > 2s elapsed -> ineligible.
    assert!(!is_precommit_connect_retryable(
        &connect_err,
        PRECOMMIT_CONNECT_RETRY_MAX_ELAPSED + Duration::from_millis(1),
        PRECOMMIT_CONNECT_RETRY_DELAY,
        Duration::from_secs(10),
    ));
    // Budget guard: attempt1_elapsed + retry_delay >= effective_timeout -> ineligible.
    assert!(!is_precommit_connect_retryable(
        &connect_err,
        Duration::from_millis(500),
        Duration::from_millis(750),
        Duration::from_millis(1_250),
    ));
    assert!(is_precommit_connect_retryable(
        &connect_err,
        Duration::from_millis(500),
        Duration::from_millis(750),
        Duration::from_millis(1_251),
    ));
    assert!(!is_precommit_connect_retryable(
        &connect_err,
        Duration::from_millis(10),
        PRECOMMIT_CONNECT_RETRY_DELAY,
        Duration::from_millis(150),
    ));

    // Timeout errors are NEVER retryable even when elapsed + delay < effective_timeout.
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let router = Router::new().route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(400)).await;
                StatusCode::OK
            }),
        );
        let _ = axum::serve(listener, router).await;
    });

    let timeout_err = timeout_client
        .get(format!("http://{addr}/slow"))
        .send()
        .await
        .expect_err("slow route timeout");
    assert!(timeout_err.is_timeout());
    assert!(!is_precommit_connect_retryable(
        &timeout_err,
        Duration::from_millis(10),
        Duration::from_millis(10),
        Duration::from_secs(10),
    ));

    server.abort();
}

#[test]
fn send_with_connect_retry_heals_on_attempt_2_with_exact_body_and_zero_warns() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let sub = CapturingWarnSubscriber::default();
    let captured_warns = Arc::clone(&sub.events);
    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    let expected_body =
        Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"wake-heal"}]}]}"#);
    let received_body = Arc::new(Mutex::new(None::<Bytes>));
    let attempts = Arc::new(AtomicUsize::new(0));

    tracing::subscriber::with_default(sub, || {
        tracing::callsite::rebuild_interest_cache();
        rt.block_on(async {
            // Attempt 1 hits an instant-fail TLS loopback server (< 2ms on macOS/Linux/Windows);
            // Attempt 2 hits the healthy mock HTTP server and delivers the untouched Bytes body.
            let (fail_base_url, fail_accepted, fail_server) =
                crate::spawn_instant_connect_fail_https_server().await;

            let ok_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .await
                .expect("bind heal listener");
            let ok_addr = ok_listener.local_addr().expect("heal addr");
            let received_inner = Arc::clone(&received_body);
            let ok_server = tokio::spawn(async move {
                let router = Router::new().route(
                    "/heal",
                    post(move |body: Bytes| {
                        let received_inner = Arc::clone(&received_inner);
                        async move {
                            *received_inner.lock().unwrap() = Some(body);
                            StatusCode::OK
                        }
                    }),
                );
                let _ = axum::serve(ok_listener, router).await;
            });

            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("client");

            let attempts_ref = Arc::clone(&attempts);
            let body_ref = expected_body.clone();
            let fail_url = format!("{fail_base_url}/heal");
            let ok_url = format!("http://{ok_addr}/heal");

            let resp = send_with_connect_retry(
                move || {
                    let attempt_idx = attempts_ref.fetch_add(1, Ordering::SeqCst);
                    let target = if attempt_idx == 0 { &fail_url } else { &ok_url };
                    client.post(target).body(body_ref.clone())
                },
                "gemini",
                "gemini-4-hydrogen",
                3,
                Duration::from_millis(15),
                Duration::from_secs(5),
            )
            .await
            .expect("attempt 2 must heal");

            assert_eq!(resp.status(), reqwest::StatusCode::OK);
            assert_eq!(fail_accepted.load(Ordering::SeqCst), 1);
            fail_server.abort();
            ok_server.abort();
        });
    });

    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        received_body.lock().unwrap().as_ref(),
        Some(&expected_body),
        "Attempt 2 must send untouched Bytes body"
    );
    assert!(
        captured_warns.lock().unwrap().is_empty(),
        "healed Attempt 2 must emit zero WARN logs, got: {:?}",
        captured_warns.lock().unwrap()
    );
}

#[test]
fn send_with_connect_retry_skips_timeout_and_caps_sustained_offline_at_two_attempts() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let sub = CapturingWarnSubscriber::default();
    let captured_warns = Arc::clone(&sub.events);
    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    tracing::subscriber::with_default(sub, || {
        tracing::callsite::rebuild_interest_cache();
        rt.block_on(async {
            // 1. Timeout -> strictly 1 attempt, retried=false, single warn.
            let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            let server = tokio::spawn(async move {
                let router = Router::new().route(
                    "/slow",
                    post(|| async {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        StatusCode::OK
                    }),
                );
                let _ = axum::serve(listener, router).await;
            });

            let timeout_client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(80))
                .build()
                .expect("timeout client");
            let timeout_attempts = Arc::new(AtomicUsize::new(0));
            let ta = Arc::clone(&timeout_attempts);
            let timeout_err = send_with_connect_retry(
                move || {
                    ta.fetch_add(1, Ordering::SeqCst);
                    timeout_client.post(format!("http://{addr}/slow?key=SECRET_TIMEOUT_KEY"))
                },
                "ollama",
                "test-model",
                2,
                Duration::from_millis(15),
                Duration::from_secs(5),
            )
            .await
            .expect_err("slow route must time out");

            assert_eq!(timeout_attempts.load(Ordering::SeqCst), 1);
            assert!(!timeout_err.retried);
            assert_eq!(timeout_err.error_kind, "timeout");
            server.abort();

            // 2. Sustained connect failure -> capped at 2 attempts, retried=true, single redacted warn.
            let (fail_base_url, fail_accepted, fail_server) =
                crate::spawn_instant_connect_fail_https_server().await;
            let offline_client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("offline client");
            let offline_attempts = Arc::new(AtomicUsize::new(0));
            let oa = Arc::clone(&offline_attempts);
            let offline_err = send_with_connect_retry(
                move || {
                    oa.fetch_add(1, Ordering::SeqCst);
                    offline_client.post(format!("{fail_base_url}/offline?key=SECRET_OFFLINE_KEY"))
                },
                "openai-codex",
                "gpt-6.2-sol",
                7,
                Duration::from_millis(15),
                Duration::from_secs(5),
            )
            .await
            .expect_err("sustained connect failure must fail");

            assert_eq!(offline_attempts.load(Ordering::SeqCst), 2);
            assert_eq!(fail_accepted.load(Ordering::SeqCst), 2);
            assert!(offline_err.retried);
            assert!(
                matches!(offline_err.error_kind, "tls" | "connect"),
                "unexpected error_kind: {}",
                offline_err.error_kind
            );
            fail_server.abort();
        });
    });

    let logged = captured_warns.lock().unwrap();
    assert_eq!(
        logged.len(),
        2,
        "expected exactly 1 warn per failed request (2 total), got: {logged:?}"
    );
    assert!(logged[0].contains("provider=ollama"));
    assert!(logged[0].contains("error_kind=timeout"));
    assert!(logged[0].contains("retried=false"));
    assert!(logged[0].contains("wake_epoch=2"));
    assert!(!logged[0].contains("SECRET_TIMEOUT_KEY"));

    assert!(logged[1].contains("provider=openai-codex"));
    assert!(logged[1].contains("model=gpt-6.2-sol"));
    assert!(
        logged[1].contains("error_kind=tls") || logged[1].contains("error_kind=connect"),
        "line: {}",
        logged[1]
    );
    assert!(logged[1].contains("retried=true"));
    assert!(logged[1].contains("wake_epoch=7"));
    assert!(
        logged[1].contains("client error (Connect)"),
        "expected err.source() chain in WARN log: {}",
        logged[1]
    );
    assert!(!logged[1].contains("https://"));
    assert!(!logged[1].contains("127.0.0.1"));
    assert!(!logged[1].contains("SECRET_OFFLINE_KEY"));
    assert!(!logged[1].contains("/offline"));
}

#[derive(Debug)]
struct OwnedChainError {
    msg: String,
    source: Option<Box<OwnedChainError>>,
}

impl fmt::Display for OwnedChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl StdError for OwnedChainError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source.as_deref().map(|e| e as &dyn StdError)
    }
}

fn chain_from_parts(parts: &[&str]) -> OwnedChainError {
    let mut current: Option<Box<OwnedChainError>> = None;
    for part in parts.iter().rev() {
        current = Some(Box::new(OwnedChainError {
            msg: (*part).to_string(),
            source: current,
        }));
    }
    *current.expect("non-empty error chain")
}

#[test]
fn format_sanitized_error_chain_redacts_deduplicates_and_bounds_depth_and_bytes() {
    let cases: &[(&[&str], &str)] = &[
        (
            &[
                "error sending request for url (https://generativelanguage.googleapis.com/v1beta/models/gemini-4:generateContent?key=AIzaTestKey123456)",
                "client error (Connect)",
                "dns error",
                "failed to lookup address information: nodename nor servname provided, or not known",
            ],
            "error sending request: client error (Connect): dns error: failed to lookup address information: nodename nor servname provided, or not known",
        ),
        (
            &[
                "error sending request for url (http://127.0.0.1:54321/v1?secret_token=topsecret123)",
                "client error (Connect)",
                "tcp connect error: 127.0.0.1:54321: Connection refused (os error 61)",
                "Connection refused (os error 61)",
            ],
            "error sending request: client error (Connect): tcp connect error: <loopback>: Connection refused (os error 61)",
        ),
        (
            &["outer: inner", "", "   ", "inner", "INNER"],
            "outer: inner: INNER",
        ),
        (
            &["uri (https://user:pass@host/p?k=1), \"http://a.b/c\", 'ws://x/y', <wss://z/w>; end"],
            "uri (<redacted-url>), \"<redacted-url>\", '<redacted-url>', <<redacted-url>>; end",
        ),
        (
            &[
                "auth=bearer tok_99999999\r\nkey=AIzaTestKey123456\tother=sk-testkey99\x07\x7f ip=127.0.0.1 and [::1]:8443 and [::1] keep=127.0.0.10 keep2=task-12345678",
            ],
            "auth=<redacted> key=<redacted> other=<redacted> ip=<loopback> and <loopback> and <loopback> keep=127.0.0.10 keep2=task-12345678",
        ),
    ];

    for (parts, expected) in cases {
        let err = chain_from_parts(parts);
        assert_eq!(format_sanitized_error_chain(&err), *expected);
    }

    // Depth bound: MAX_ERROR_CHAIN_DEPTH = 8 links.
    let deep_parts: Vec<String> = (0..10).map(|i| format!("link-{i}")).collect();
    let deep_refs: Vec<&str> = deep_parts.iter().map(String::as_str).collect();
    let deep_err = chain_from_parts(&deep_refs);
    let deep_formatted = format_sanitized_error_chain(&deep_err);
    assert!(deep_formatted.contains("link-7"));
    assert!(!deep_formatted.contains("link-8"));
    assert!(!deep_formatted.contains("link-9"));

    // Byte bound: MAX_SANITIZED_ERROR_BYTES = 512 on UTF-8 char boundary with "...".
    let emoji_err = OwnedChainError {
        msg: "🔥".repeat(200),
        source: None,
    };
    let truncated = format_sanitized_error_chain(&emoji_err);
    assert!(truncated.len() <= MAX_SANITIZED_ERROR_BYTES);
    assert!(truncated.ends_with("..."));
    assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());
}

#[test]
fn outbound_user_agent_matches_package_version_and_is_valid_header() {
    assert_eq!(
        OUTBOUND_USER_AGENT,
        concat!("agy-companion/", env!("CARGO_PKG_VERSION"))
    );
    let hv = HeaderValue::from_static(OUTBOUND_USER_AGENT);
    assert_eq!(hv.to_str().unwrap(), OUTBOUND_USER_AGENT);
}
