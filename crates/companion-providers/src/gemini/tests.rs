use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::OriginalUri;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::{any, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use companion_core::{ApiKey, DEFAULT_TIMEOUT_SECS, GeminiConfig};
use futures_util::{StreamExt, stream};
use tokio::sync::{Mutex, mpsc};

use super::*;

struct MockServer {
    base_url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_mock_server(router: Router) -> MockServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("local_addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;
    MockServer {
        base_url: format!("http://{addr}"),
        handle,
    }
}

fn config_for(base_url: &str, timeout_secs: u64) -> GeminiConfig {
    GeminiConfig {
        base_url: base_url.to_string(),
        timeout_secs,
        ..GeminiConfig::default()
    }
}

fn provider_for(base_url: &str, api_key: Option<&str>, env_key: Option<&str>) -> GeminiProvider {
    GeminiProvider::build(
        base_url.to_string(),
        api_key.map(str::to_owned),
        Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        EnvKeySource::Fixed(env_key.map(str::to_owned)),
    )
    .expect("construct test provider")
}

async fn collect_stream(mut response: ForwardResponse) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = response.stream.next().await {
        out.extend_from_slice(&chunk.expect("stream chunk"));
    }
    out
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    uri: String,
    api_key_header: Option<String>,
    content_type: Option<String>,
    body: Bytes,
}

// 1. Task 2 Core: deterministic BTreeMap canonical JSON + N->N+1 prefix stability + cachedContent/tools untouched + x-goog-api-key + ?key= strip
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwards_exact_request_bytes_and_sets_x_goog_api_key_header() {
    let seen_requests = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let seen_clone = Arc::clone(&seen_requests);

    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(
            move |OriginalUri(uri): OriginalUri, headers: HeaderMap, body: Bytes| {
                let seen_requests = Arc::clone(&seen_clone);
                async move {
                    let api_key_header = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let content_type = headers
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    seen_requests.lock().await.push(CapturedRequest {
                        uri: uri.to_string(),
                        api_key_header,
                        content_type,
                        body,
                    });
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(
                            http::header::CONTENT_TYPE,
                            "application/json; charset=UTF-8",
                        )
                        .body(Body::from(
                            r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#,
                        ))
                        .unwrap()
                }
            },
        ),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyTestConfigured1234"), None);

    // Turn 1: unsorted keys + cachedContent + tools[].parameters with Gemini OBJECT/nullable/propertyOrdering
    let turn1_payload = Bytes::from_static(
        b"{\n  \"z_first\": 1,\n  \"cachedContent\": \"cachedContents/abc-123\",\n  \"tools\": [{\"functionDeclarations\": [{\"name\": \"lookup\", \"parameters\": {\"type\": \"OBJECT\", \"nullable\": true, \"propertyOrdering\": [\"b\", \"a\"], \"properties\": {\"b\": {\"type\": \"STRING\"}, \"a\": {\"type\": \"INTEGER\"}}}}]}],\n  \"contents\": [{\"role\": \"user\", \"parts\": [{\"text\": \"hello \xF0\x9F\x8C\x8D\"}]}]\n}\n",
    );

    let resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent?key=LEAK_ME&alt=json"
                .to_string(),
            body: turn1_payload,
            content_type: Some("application/json; charset=utf-8".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("forward_gemini turn 1 should succeed");

    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.content_type.as_deref(),
        Some("application/json; charset=UTF-8")
    );
    let resp_body = collect_stream(resp).await;
    assert_eq!(
        resp_body,
        br#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#
    );

    // Turn 2 (N -> N+1): different whitespace & key order on prefix, plus appended turn
    let turn2_payload = Bytes::from_static(
        b"{\"tools\":[{\"function_declarations\":[{\"parameters\":{\"propertyOrdering\":[\"b\",\"a\"],\"nullable\":true,\"properties\":{\"a\":{\"type\":\"INTEGER\"},\"b\":{\"type\":\"STRING\"}},\"type\":\"OBJECT\"},\"name\":\"lookup\"}]}],\"contents\":[{\"parts\":[{\"text\":\"hello \xF0\x9F\x8C\x8D\"}],\"role\":\"user\"},{\"role\":\"assistant\",\"parts\":[{\"text\":\"ok\"}]},{\"role\":\"user\",\"parts\":[{\"text\":\"next\"}]}],\"cached_content\":\"cachedContents/abc-123\",\"z_first\":1}",
    );
    let resp2 = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent?alt=json".to_string(),
            body: turn2_payload,
            content_type: Some("application/json; charset=utf-8".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("forward_gemini turn 2 should succeed");
    assert_eq!(resp2.status, 200);
    let _ = collect_stream(resp2).await;

    let captured = seen_requests.lock().await;
    assert_eq!(captured.len(), 2);
    let seen1 = &captured[0];
    let seen2 = &captured[1];

    // Deterministic sorted BTreeMap JSON with cachedContent & tools[].parameters untouched
    let expected_turn1 = concat!(
        r#"{"cachedContent":"cachedContents/abc-123","#,
        r#""contents":[{"parts":[{"text":"hello 🌍"}],"role":"user"}],"#,
        r#""tools":[{"functionDeclarations":[{"name":"lookup","parameters":{"nullable":true,"properties":{"a":{"type":"INTEGER"},"b":{"type":"STRING"}},"propertyOrdering":["b","a"],"type":"OBJECT"}}]}],"#,
        r#""z_first":1}"#
    );
    assert_eq!(std::str::from_utf8(&seen1.body).unwrap(), expected_turn1);

    // N -> N+1 prefix byte-stability: everything before the newly appended turn in `contents` matches!
    let turn1_prefix_marker = r#"{"parts":[{"text":"hello 🌍"}],"role":"user"}"#;
    let body1_str = std::str::from_utf8(&seen1.body).unwrap();
    let body2_str = std::str::from_utf8(&seen2.body).unwrap();
    let prefix_end = body1_str.find(turn1_prefix_marker).unwrap() + turn1_prefix_marker.len();
    assert_eq!(&body1_str[..prefix_end], &body2_str[..prefix_end]);
    assert!(body2_str.contains(r#"{"parts":[{"text":"ok"}],"role":"model"}"#));

    assert_eq!(
        seen1.api_key_header.as_deref(),
        Some("AIzaSyTestConfigured1234")
    );
    assert_eq!(
        seen1.content_type.as_deref(),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(
        seen1.uri,
        "/v1beta/models/gemini-4-hydrogen:generateContent?alt=json"
    );
    assert!(!seen1.uri.contains("LEAK_ME"));
    assert!(!seen1.uri.to_ascii_lowercase().contains("key="));
}

// 2. Task 2 Core: true unbuffered SSE streaming proof before EOF
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_sse_chunks_without_mutating_payload() {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let rx_slot = Arc::new(Mutex::new(Some(rx)));

    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move || {
            let rx_slot = Arc::clone(&rx_slot);
            async move {
                let rx = rx_slot.lock().await.take().expect("receiver available");
                let body_stream = stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|item| (item, rx))
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header(
                        http::header::CONTENT_TYPE,
                        "text/event-stream; charset=utf-8",
                    )
                    .body(Body::from_stream(body_stream))
                    .unwrap()
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyStreamKey123456"), None);

    let mut resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse"
                .to_string(),
            body: Bytes::from_static(br#"{"contents":[]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("headers should arrive before stream closes");

    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.content_type.as_deref(),
        Some("text/event-stream; charset=utf-8")
    );

    let chunk1 = Bytes::from_static(b"data: {\"text\":\"part-1\"}\r\n\r\n");
    let chunk2 = Bytes::from_static(
        b"data: {\"text\":\"part-2\",\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":5}}\r\n\r\n",
    );

    // Send chunk1 ONLY while keeping tx open: receiving chunk1 proves unbuffered streaming!
    tx.send(Ok(chunk1.clone())).await.expect("send chunk1");

    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while received.len() < chunk1.len() {
            let next = resp
                .stream
                .next()
                .await
                .expect("stream must stay open")
                .expect("chunk1 ok");
            received.extend_from_slice(&next);
        }
    })
    .await
    .expect("chunk1 must stream immediately before EOF");
    assert_eq!(received, chunk1.as_ref());

    // Now send chunk2 and close stream.
    tx.send(Ok(chunk2.clone())).await.expect("send chunk2");
    drop(tx);

    while let Some(item) = resp.stream.next().await {
        received.extend_from_slice(&item.expect("chunk2 ok"));
    }

    let mut expected = Vec::new();
    expected.extend_from_slice(&chunk1);
    expected.extend_from_slice(&chunk2);
    assert_eq!(received, expected);
}

// 3. Task 2 Core: verbatim upstream error status & body propagation
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn propagates_upstream_error_status_and_body() {
    for status_code in [400u16, 401, 403, 429, 500] {
        let expected_body = format!(
            r#"{{"error":{{"code":{status_code},"message":"upstream error {status_code}"}}}}"#
        );
        let body_for_handler = expected_body.clone();
        let router = Router::new().route(
            "/v1beta/models/{*rest}",
            post(move || {
                let body_for_handler = body_for_handler.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::from_u16(status_code).unwrap())
                        .header(
                            http::header::CONTENT_TYPE,
                            "application/json; charset=UTF-8",
                        )
                        .body(Body::from(body_for_handler))
                        .unwrap()
                }
            }),
        );
        let server = spawn_mock_server(router).await;
        let provider = provider_for(&server.base_url, Some("AIzaSyErrorProp123456"), None);

        let resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("forward_gemini must propagate non-2xx as Ok(ForwardResponse)");

        assert_eq!(resp.status, status_code);
        assert_eq!(
            resp.content_type.as_deref(),
            Some("application/json; charset=UTF-8")
        );
        let body = collect_stream(resp).await;
        assert_eq!(body, expected_body.as_bytes());
    }
}

// 4. Task 2 Core: rejects path traversal & non-/v1beta/models/ paths
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_path_traversal_in_model_path() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let router = Router::new().fallback(any(move || {
        let hits = Arc::clone(&hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    }));
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyTraversalTest123"), None);

    let bad_paths = [
        "/v1beta/models/../../etc/passwd",
        "/v1beta/models/../secret",
        "/v1beta/models/.",
        "/v1beta/models/..",
        "/v1beta/models/gemini/../../admin",
        "/v1beta/models/foo/./bar",
        "/v1beta/other/endpoint",
        "/v1/models/gemini-4-hydrogen:generateContent",
        "/v1beta/models",
        "/v1beta/models/",
        "/v1beta/models/?alt=sse",
        "/V1BETA/models/gemini-4-hydrogen:generateContent",
        "//v1beta/models/gemini-4-hydrogen:generateContent",
        "https://evil.example/v1beta/models/gemini-4-hydrogen:generateContent",
        "",
    ];

    for bad in bad_paths {
        let with_secret_query = format!("{bad}?key=SUPER_SECRET_NEVER_ECHO");
        for candidate in [bad, with_secret_query.as_str()] {
            let err = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: candidate.to_string(),
                    body: Bytes::from_static(b"{}"),
                    content_type: None,
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect_err(&format!("must reject path: {candidate:?}"));
            assert!(
                matches!(err, ProviderError::InvalidPath(_)),
                "expected InvalidPath for {candidate:?}, got {err:?}"
            );
            assert!(
                !err.to_string().contains("SUPER_SECRET_NEVER_ECHO"),
                "error leaked query secret for {candidate:?}: {err}"
            );
            assert!(
                !format!("{err:?}").contains("SUPER_SECRET_NEVER_ECHO"),
                "debug error leaked query secret for {candidate:?}: {err:?}"
            );
        }
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

// 5. Base URL normalization matrix & config validation
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn normalizes_base_url_with_and_without_v1beta_and_trailing_slashes() {
    let cases = [
        (
            "https://generativelanguage.googleapis.com",
            "https://generativelanguage.googleapis.com",
        ),
        (
            "https://generativelanguage.googleapis.com/",
            "https://generativelanguage.googleapis.com",
        ),
        (
            "https://generativelanguage.googleapis.com///",
            "https://generativelanguage.googleapis.com",
        ),
        (
            "https://generativelanguage.googleapis.com/v1beta",
            "https://generativelanguage.googleapis.com",
        ),
        (
            "https://generativelanguage.googleapis.com/v1beta/",
            "https://generativelanguage.googleapis.com",
        ),
        (
            "https://generativelanguage.googleapis.com:443/v1beta",
            "https://generativelanguage.googleapis.com",
        ),
        (
            "http://127.0.0.1:4141/custom/v1beta",
            "http://127.0.0.1:4141/custom",
        ),
        (
            "http://127.0.0.1:4141/custom/v1beta/",
            "http://127.0.0.1:4141/custom",
        ),
        (
            "http://127.0.0.1:4141/custom//v1beta",
            "http://127.0.0.1:4141/custom",
        ),
        (
            "http://127.0.0.1:4141/v1beta/v1beta",
            "http://127.0.0.1:4141",
        ),
        (
            "http://127.0.0.1:4141/v1beta/v1beta/",
            "http://127.0.0.1:4141",
        ),
        (
            "http://127.0.0.1:4141/myv1beta",
            "http://127.0.0.1:4141/myv1beta",
        ),
        (
            "http://127.0.0.1:4141/v1beta/custom",
            "http://127.0.0.1:4141/v1beta/custom",
        ),
        ("https://[::1]:8443/v1beta/", "https://[::1]:8443"),
        ("HTTP://LOCALHOST:8080/v1beta", "http://localhost:8080"),
    ];

    for (raw, expected) in cases {
        let p = GeminiProvider::new(raw, Some("AIzaSyNormTest123456".to_string()), 60)
            .unwrap_or_else(|err| panic!("valid base_url {raw:?} failed: {err:?}"));
        assert_eq!(p.normalized_base_url(), expected, "raw={raw}");
        assert_eq!(p.timeout(), Duration::from_secs(60));
        // Idempotence check
        let p2 = GeminiProvider::new(
            p.normalized_base_url(),
            Some("AIzaSyNormTest123456".to_string()),
            60,
        )
        .expect("normalized base_url must remain valid");
        assert_eq!(p2.normalized_base_url(), expected);
    }

    // Invalid base_urls and timeout_secs == 0
    for bad_url in [
        "",
        "http://example.com",
        "http://127.0.0.1:0",
        "https://user:pass@generativelanguage.googleapis.com",
        "https://generativelanguage.googleapis.com?key=1",
        "https://generativelanguage.googleapis.com/v1beta/%252e%252e/evil",
    ] {
        let err = GeminiProvider::new(bad_url, None, 60)
            .expect_err(&format!("must reject base_url: {bad_url}"));
        assert!(matches!(err, ProviderError::InvalidConfig(_)));
    }
    let err = GeminiProvider::new("http://127.0.0.1:4141", None, 0)
        .expect_err("must reject timeout_secs == 0");
    assert!(matches!(err, ProviderError::InvalidConfig(_)));
    let err = GeminiProvider::new_with_timeout("http://127.0.0.1:4141", None, Duration::ZERO)
        .expect_err("must reject Duration::ZERO");
    assert!(matches!(err, ProviderError::InvalidConfig(_)));
    let err = GeminiProvider::from_config_with_timeout(
        &config_for("http://127.0.0.1:4141", 30),
        None,
        Duration::ZERO,
    )
    .expect_err("must reject from_config_with_timeout Duration::ZERO");
    assert!(matches!(err, ProviderError::InvalidConfig(_)));
    let sub_sec = GeminiProvider::from_config_with_timeout(
        &config_for("http://127.0.0.1:4141", 30),
        None,
        Duration::from_millis(150),
    )
    .expect("construct sub-second timeout provider");
    assert_eq!(sub_sec.timeout(), Duration::from_millis(150));

    // End-to-end wire URI verification across trailing `/`, `/v1beta`, `/v1beta/`, `/gw/v1beta`, `/myv1beta`
    let seen_uris = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_clone = Arc::clone(&seen_uris);
    let router = Router::new().fallback(any(move |OriginalUri(uri): OriginalUri| {
        let seen = Arc::clone(&seen_clone);
        async move {
            seen.lock().await.push(uri.to_string());
            StatusCode::OK
        }
    }));
    let server = spawn_mock_server(router).await;

    let wire_cases = [
        (
            server.base_url.clone(),
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            "/v1beta/models?pageSize=1",
        ),
        (
            format!("{}/", server.base_url),
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            "/v1beta/models?pageSize=1",
        ),
        (
            format!("{}/v1beta", server.base_url),
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            "/v1beta/models?pageSize=1",
        ),
        (
            format!("{}/v1beta/", server.base_url),
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            "/v1beta/models?pageSize=1",
        ),
        (
            format!("{}/v1beta/v1beta", server.base_url),
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            "/v1beta/models?pageSize=1",
        ),
        (
            format!("{}/gw/v1beta/", server.base_url),
            "/gw/v1beta/models/gemini-4-hydrogen:generateContent",
            "/gw/v1beta/models?pageSize=1",
        ),
        (
            format!("{}/myv1beta", server.base_url),
            "/myv1beta/v1beta/models/gemini-4-hydrogen:generateContent",
            "/myv1beta/v1beta/models?pageSize=1",
        ),
    ];

    for (base, expected_post_uri, expected_health_uri) in wire_cases {
        seen_uris.lock().await.clear();
        let provider = provider_for(&base, Some("AIzaSyWireNorm123456"), None);
        let resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("forward ok");
        assert_eq!(resp.status, 200);
        provider.health_check().await.expect("health_check ok");

        let captured = seen_uris.lock().await.clone();
        assert_eq!(
            captured,
            vec![
                expected_post_uri.to_string(),
                expected_health_uri.to_string()
            ],
            "base={base}"
        );
    }
}

// 6. Query hygiene: strip any key variant, preserve safe params, reject smuggled/malformed queries
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn strips_key_query_params_case_insensitively_and_preserves_alt_sse() {
    let seen_uri = Arc::new(Mutex::new(None::<String>));
    let seen_clone = Arc::clone(&seen_uri);
    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move |OriginalUri(uri): OriginalUri| {
            let seen = Arc::clone(&seen_clone);
            async move {
                *seen.lock().await = Some(uri.to_string());
                StatusCode::OK
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyQueryHygiene12"), None);

    let base_path = "/v1beta/models/gemini-4-hydrogen:streamGenerateContent";
    let accept_cases = [
        ("?alt=sse&key=SECRET_1", format!("{base_path}?alt=sse")),
        ("?key=SECRET_1&alt=sse", format!("{base_path}?alt=sse")),
        ("?KEY=SECRET_1&alt=sse", format!("{base_path}?alt=sse")),
        ("?Key=SECRET_1", base_path.to_string()),
        ("?%6bey=SECRET_1&alt=sse", format!("{base_path}?alt=sse")),
        ("?%4B%45%59=SECRET_1", base_path.to_string()),
        ("?k%65y=SECRET_1&alt=sse", format!("{base_path}?alt=sse")),
        ("?key", base_path.to_string()),
        ("?KEY", base_path.to_string()),
        ("?%6bey", base_path.to_string()),
        ("?+key+=SECRET_1&alt=sse", format!("{base_path}?alt=sse")),
        (
            "?%20key%20=SECRET_1&alt=sse",
            format!("{base_path}?alt=sse"),
        ),
        (
            "?%c2%a0key=SECRET_1&alt=sse",
            format!("{base_path}?alt=sse"),
        ),
        ("?key=SECRET_1&KEY=SECRET_2", base_path.to_string()),
        ("?", base_path.to_string()),
        ("?&&", base_path.to_string()),
        (
            "?alt=sse&foo=1&foo=2",
            format!("{base_path}?alt=sse&foo=1&foo=2"),
        ),
        ("?alt=sse&flag", format!("{base_path}?alt=sse&flag")),
        ("?alt=sse&flag=", format!("{base_path}?alt=sse&flag=")),
        (
            "?alt=sse&filter=50%25",
            format!("{base_path}?alt=sse&filter=50%25"),
        ),
        ("?alt=sse&q=a?b", format!("{base_path}?alt=sse&q=a%3Fb")),
    ];

    for (query, expected_uri) in accept_cases {
        *seen_uri.lock().await = None;
        let resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: format!("{base_path}{query}"),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .unwrap_or_else(|err| panic!("query {query:?} should succeed: {err:?}"));
        assert_eq!(resp.status, 200);
        let actual = seen_uri.lock().await.clone().expect("request captured");
        assert_eq!(actual, expected_uri, "query={query}");
        assert!(!actual.contains("SECRET_1"));
        assert!(!actual.contains("SECRET_2"));
    }

    // Must-reject queries (double-encoded key smuggling, invisible Unicode key, control chars, bad %HH/UTF-8)
    let reject_queries = [
        "?%256bey=SECRET_1",
        "?%25256bey=SECRET_1",
        "?%e2%80%8bkey=SECRET_1",
        "?alt=sse&x=%00",
        "?alt=sse&x=%0d%0a",
        "?alt=sse&x=%7f",
        "?alt=sse&x=%c2%85",
        "?alt=sse&x=%",
        "?alt=sse&x=%2",
        "?alt=sse&x=%ZZ",
        "?alt=sse&x=%FF",
        "?alt=sse&x=%C0%AF",
        "?key=%00",
        "?%00=1",
        "?=val",
        "?alt=sse&=val",
    ];
    for bad_q in reject_queries {
        let err = provider
            .forward_gemini(ForwardRequest {
                path_and_query: format!("{base_path}{bad_q}"),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err(&format!("query must be rejected: {bad_q}"));
        assert!(
            matches!(err, ProviderError::InvalidPath(_)),
            "expected InvalidPath for {bad_q}, got {err:?}"
        );
        assert!(!err.to_string().contains("SECRET_1"));
    }
}

// 7. Hardened path security + exhaustive 256-byte path-segment probe
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_encoded_traversal_matrix_fragment_empty_and_malformed_paths() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let router = Router::new().fallback(any(move || {
        let hits = Arc::clone(&hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    }));
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyPathHardening12"), None);

    let rejected = [
        "/v1beta/models/%2e",
        "/v1beta/models/%2E",
        "/v1beta/models/%2e%2e/admin",
        "/v1beta/models/.%2e/admin",
        "/v1beta/models/%2e%2e%2fadmin",
        "/v1beta/models/%2E%2E%2Fadmin",
        "/v1beta/models/..%2fadmin",
        "/v1beta/models/..%2Fadmin",
        "/v1beta/models/..%5cadmin",
        "/v1beta/models/..%5Cadmin",
        "/v1beta/models/..%252fadmin",
        "/v1beta/models/%252e%252e/admin",
        "/v1beta/models/%25252e%25252e/admin",
        "/v1beta/models/%2525252e%2525252e/admin",
        "/v1beta/models/..;param/admin",
        "/v1beta/models/.;param",
        "/v1beta/models/..%3bparam",
        "/v1beta/models/gemini;v=1",
        "/v1beta/models/gemini%00",
        "/v1beta/models/gemini\0pro",
        "/v1beta/models/gemini%20pro",
        "/v1beta/models/gemini pro",
        "/v1beta/models/gemini%3falt=sse",
        "/v1beta/models/gemini%23frag",
        "/v1beta/models/gemini#frag",
        "/v1beta/models/gemini%",
        "/v1beta/models/gemini%2",
        "/v1beta/models/gemini%ZZ",
        "/v1beta/models/%%32%65",
        "/v1beta/models/gemini\\..\\admin",
        "/v1beta/models/gemini\r\nX-Hdr: 1",
        "/v1beta/models/\u{ff0e}\u{ff0e}/admin",
        "/v1beta/models/gemini\u{200b}",
        "/v1beta/models//gemini-4-hydrogen",
        "/v1beta/models/gemini-4-hydrogen/",
        "/v1beta/models/a//b",
    ];

    for bad in rejected {
        let err = provider
            .forward_gemini(ForwardRequest {
                path_and_query: bad.to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err(&format!("must reject: {bad:?}"));
        assert!(
            matches!(err, ProviderError::InvalidPath(_)),
            "expected InvalidPath for {bad:?}, got {err:?}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Valid paths with `:`, `.`, `-`, `_`, multi-segment, and valid single-pass %HH into safe alphabet
    let valid_paths = [
        "/v1beta/models/gemini-4-hydrogen:generateContent",
        "/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse",
        "/v1beta/models/gemini-4-hydrogen",
        "/v1beta/models/gemma3:4b:generateContent",
        "/v1beta/models/gemini_2.5_pro.v1:countTokens",
        "/v1beta/models/a..b:generateContent",
        "/v1beta/models/gemini%2D2.5-pro:generateContent",
        "/v1beta/models/org/model:generateContent",
    ];
    for ok_path in valid_paths {
        let resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: ok_path.to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .unwrap_or_else(|err| panic!("must accept valid path {ok_path:?}: {err:?}"));
        assert_eq!(resp.status, 200);
    }
    assert_eq!(hits.load(Ordering::SeqCst), valid_paths.len());
}

// 7b. Exhaustive 256-byte path-segment probe (literal + %00..%FF lower & upper hex)
#[test]
fn exhaustive_256_byte_path_segment_probe_matches_rfc3986_closed_set() {
    let provider = GeminiProvider::new(
        "https://generativelanguage.googleapis.com",
        Some("AIzaSyProbeKey123456".to_string()),
        60,
    )
    .expect("construct provider");

    let is_expected_safe = |b: u8| -> bool {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b'='
                    | b':'
                    | b'@'
            )
    };

    let mut safe_count = 0usize;
    for byte in 0u8..=255u8 {
        let expected = is_expected_safe(byte);
        if expected {
            safe_count += 1;
        }

        // Test %xx (lower) and %XX (upper) embedded inside a non-dot segment `a<enc>b`
        for encoded in [format!("%{byte:02x}"), format!("%{byte:02X}")] {
            let candidate = format!("/v1beta/models/a{encoded}b:generateContent");
            let res = provider.build_target_url(&candidate);
            assert_eq!(
                res.is_ok(),
                expected,
                "percent-encoded byte 0x{byte:02X} ({encoded}) mismatch: {res:?}"
            );
        }

        // Test literal ASCII bytes embedded inside `a<char>b` (skipping `/` and `?` which have structural roles)
        if byte <= 0x7F && byte != b'/' && byte != b'?' {
            let ch = byte as char;
            let candidate = format!("/v1beta/models/a{ch}b:generateContent");
            let res = provider.build_target_url(&candidate);
            assert_eq!(
                res.is_ok(),
                expected,
                "literal byte 0x{byte:02X} ({ch:?}) mismatch: {res:?}"
            );
        }
    }
    assert_eq!(
        safe_count, 78,
        "exact RFC 3986 pchar \\ {{';', '%'}} cardinality must be 78"
    );
}

// 8. Edition 2024 zero-unsafe API key precedence & MissingApiKey
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolves_api_key_precedence_and_returns_missing_api_key_without_unsafe() {
    let seen_key = Arc::new(Mutex::new(None::<String>));
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_key);
    let hits_clone = Arc::clone(&hits);
    let router = Router::new().fallback(any(move |headers: HeaderMap| {
        let seen = Arc::clone(&seen_clone);
        let hits = Arc::clone(&hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            *seen.lock().await = headers
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            StatusCode::OK
        }
    }));
    let server = spawn_mock_server(router).await;

    // (1) override beats configured & env
    let p = provider_for(
        &server.base_url,
        Some("AIzaSyConfiguredKey12"),
        Some("AIzaSyEnvFallbackKey1"),
    );
    p.forward_gemini(ForwardRequest {
        path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
        body: Bytes::from_static(b"{}"),
        content_type: None,
        api_key_override: Some("  AIzaSyOverrideKey1234  ".to_string()),
        conversation_id: None,
    })
    .await
    .expect("override should succeed");
    assert_eq!(
        seen_key.lock().await.as_deref(),
        Some("AIzaSyOverrideKey1234")
    );

    // (2) whitespace-only override falls back to configured
    p.forward_gemini(ForwardRequest {
        path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
        body: Bytes::from_static(b"{}"),
        content_type: None,
        api_key_override: Some("   ".to_string()),
        conversation_id: None,
    })
    .await
    .expect("configured fallback should succeed");
    assert_eq!(
        seen_key.lock().await.as_deref(),
        Some("AIzaSyConfiguredKey12")
    );

    // (3) None or whitespace-only configured key falls back to env (trimmed)
    for cfg_key in [None, Some("   ")] {
        let p_env = provider_for(&server.base_url, cfg_key, Some("  AIzaSyEnvOnlyKey12345  "));
        p_env
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("env fallback should succeed");
        assert_eq!(
            seen_key.lock().await.as_deref(),
            Some("AIzaSyEnvOnlyKey12345")
        );
        p_env
            .health_check()
            .await
            .expect("health_check should use env fallback");
        assert_eq!(
            seen_key.lock().await.as_deref(),
            Some("AIzaSyEnvOnlyKey12345")
        );
    }

    // (4) all None / blank (and public `.with_env_fallback(false)` even if host GEMINI_API_KEY is set)
    let hits_before = hits.load(Ordering::SeqCst);
    let p_missing_fixed = provider_for(&server.base_url, Some("   "), Some("   "));
    let p_missing_disabled = GeminiProvider::new(&server.base_url, None, DEFAULT_TIMEOUT_SECS)
        .expect("construct without key")
        .with_env_fallback(false);

    for provider in [&p_missing_fixed, &p_missing_disabled] {
        let err = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err("must return MissingApiKey");
        assert!(matches!(err, ProviderError::MissingApiKey));

        let err = provider
            .health_check()
            .await
            .expect_err("health_check must return MissingApiKey");
        assert!(matches!(err, ProviderError::MissingApiKey));
    }
    assert_eq!(hits.load(Ordering::SeqCst), hits_before);
}

// 9. M1 carry-forward: reject non-ASCII & control-char API keys across all 3 sources without secret echo
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_non_ascii_and_control_api_keys_without_leaking_secret() {
    let bad_keys = [
        "AIzaSySecretNonAscii\u{1F511}1234",
        "AIzaSySecret\r\nX-Injected: 1",
        "AIzaSySecretValid\n",
        "AIzaSySecret\0tail",
        "AIzaSySecret\t1234",
        "AIzaSySecret\u{0085}1234",
        "AIzaSySecret space",
        "\r\n",
    ];

    for bad in bad_keys {
        // Source 1: configured api_key (eager validation in new & ApiKey::parse_from_disk)
        let parse_err =
            ApiKey::parse_from_disk(bad).expect_err(&format!("must reject disk key: {bad:?}"));
        assert!(!parse_err.to_string().contains("AIzaSySecret"));
        assert!(!parse_err.to_string().contains("X-Injected"));
        assert!(!format!("{parse_err:?}").contains("AIzaSySecret"));
        assert!(!format!("{parse_err:?}").contains('\u{1F511}'));

        let err = GeminiProvider::new(
            "http://127.0.0.1:4141",
            Some(bad.to_string()),
            DEFAULT_TIMEOUT_SECS,
        )
        .expect_err(&format!("must reject configured key: {bad:?}"));
        assert!(matches!(err, ProviderError::InvalidConfig(_)));
        assert!(!err.to_string().contains("AIzaSySecret"));
        assert!(!err.to_string().contains("X-Injected"));
        assert!(!format!("{err:?}").contains("AIzaSySecret"));
        assert!(!format!("{err:?}").contains('\u{1F511}'));

        // Source 2: request api_key_override
        let p = provider_for("http://127.0.0.1:4141", Some("AIzaSyGoodKey1234567"), None);
        let err = p
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: Some(bad.to_string()),
                conversation_id: None,
            })
            .await
            .expect_err(&format!("must reject override key: {bad:?}"));
        assert!(matches!(err, ProviderError::InvalidConfig(_)));
        assert!(!err.to_string().contains("AIzaSySecret"));
        assert!(!format!("{err:?}").contains("AIzaSySecret"));

        // Source 3: env key fallback
        let p_env = provider_for("http://127.0.0.1:4141", None, Some(bad));
        let err = p_env
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err(&format!("must reject env key: {bad:?}"));
        assert!(matches!(err, ProviderError::InvalidConfig(_)));
        assert!(!err.to_string().contains("AIzaSySecret"));
        assert!(!format!("{err:?}").contains("AIzaSySecret"));
    }
}

// 10. Custom Debug redaction on GeminiProvider, ForwardRequest, ForwardResponse
#[test]
fn debug_redacts_api_keys_on_gemini_provider_and_forward_request() {
    let key = ApiKey::parse_strict("AIzaSyTopSecretConfigured9999").unwrap();
    let provider = GeminiProvider::from_config(
        &GeminiConfig {
            base_url: "https://generativelanguage.googleapis.com/v1beta/".to_string(),
            timeout_secs: 900,
            ..GeminiConfig::default()
        },
        Some(&key),
    )
    .expect("construct provider from_config")
    .with_env_fallback(true);
    assert_eq!(provider.api_key_hint().as_deref(), Some("AIza...9999"));
    assert_eq!(provider.timeout(), Duration::from_secs(900));

    let provider_dbg = format!("{provider:?}");
    assert!(!provider_dbg.contains("TopSecretConfigured"));
    assert!(!provider_dbg.contains("AIzaSyTopSecretConfigured9999"));
    assert!(provider_dbg.contains("AIza...9999"));
    assert!(provider_dbg.contains("https://generativelanguage.googleapis.com"));

    let req = ForwardRequest {
        path_and_query:
            "/v1beta/models/gemini-4-hydrogen:generateContent?key=QUERY_SECRET_VALUE&alt=sse"
                .to_string(),
        body: Bytes::from_static(b"SUPER_PRIVATE_PROMPT_BODY"),
        content_type: Some("application/json".to_string()),
        api_key_override: Some("AIzaSyTopSecretOverride8888".to_string()),
        conversation_id: None,
    };
    let req_dbg = format!("{req:?}");
    assert!(!req_dbg.contains("TopSecretOverride"));
    assert!(!req_dbg.contains("QUERY_SECRET_VALUE"));
    assert!(!req_dbg.contains("SUPER_PRIVATE_PROMPT_BODY"));
    assert!(req_dbg.contains("AIza...8888"));
    assert!(req_dbg.contains("?<redacted>"));
    assert!(req_dbg.contains("body_len: 25"));

    // Path without query string should not gain a bogus `?<redacted>` suffix
    let req_no_q = ForwardRequest {
        path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
        body: Bytes::new(),
        content_type: None,
        api_key_override: None,
        conversation_id: None,
    };
    let req_no_q_dbg = format!("{req_no_q:?}");
    assert!(!req_no_q_dbg.contains("?<redacted>"));
    assert!(req_no_q_dbg.contains("/v1beta/models/gemini-4-hydrogen:generateContent"));

    // ForwardResponse Debug compiles and formats cleanly
    let resp = ForwardResponse {
        status: 200,
        content_type: Some("application/json".to_string()),
        retry_after: Some("30".to_string()),
        stream: Box::pin(stream::empty()),
        extra_usage: None,
    };
    let resp_dbg = format!("{resp:?}");
    assert!(resp_dbg.contains("<ByteStream>"));
    assert!(resp_dbg.contains("retry_after: Some(\"30\")"));
}

// 11. Content-Type default and invalid header handling
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handles_default_and_invalid_content_type_header() {
    let seen_ct = Arc::new(Mutex::new(None::<String>));
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_ct);
    let hits_clone = Arc::clone(&hits);
    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen_clone);
            let hits = Arc::clone(&hits_clone);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                *seen.lock().await = headers
                    .get(http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                StatusCode::OK
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyCtTestKey12345"), None);

    // None defaults to application/json
    provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("None content_type defaults to application/json");
    assert_eq!(seen_ct.lock().await.as_deref(), Some("application/json"));

    // Valid MIME with parameters is preserved
    provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: Some("application/json; charset=utf-8".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("valid content_type succeeds");
    assert_eq!(
        seen_ct.lock().await.as_deref(),
        Some("application/json; charset=utf-8")
    );

    let hits_before_invalid = hits.load(Ordering::SeqCst);
    let bad_cts = [
        "",
        "   ",
        "application/json\r\nX-Evil: 1",
        "application/json\n",
        "text/plain\0",
        "text/plain\t",
        "application/json\u{1F511}",
    ];
    for bad in bad_cts {
        let err = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: Some(bad.to_string()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err(&format!("must reject bad content_type: {bad:?}"));
        assert!(matches!(err, ProviderError::InvalidConfig(_)));
        assert!(!err.to_string().contains("X-Evil"));
        assert!(!err.to_string().contains('\u{1F511}'));
    }
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_invalid);
}

// 12. health_check: 200 OK, Gemini 400 API_KEY_INVALID, key-reflection resistance (incl. all-caps key), non-2xx, closed port
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_check_succeeds_on_200_and_sanitizes_errors_including_key_reflection() {
    // (a) 200 OK on GET /v1beta/models?pageSize=1 with x-goog-api-key
    let seen = Arc::new(Mutex::new(None::<(String, Option<String>)>));
    let seen_clone = Arc::clone(&seen);
    let ok_server = spawn_mock_server(Router::new().route(
        "/v1beta/models",
        get(move |OriginalUri(uri): OriginalUri, headers: HeaderMap| {
            let seen = Arc::clone(&seen_clone);
            async move {
                let key = headers
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                *seen.lock().await = Some((uri.to_string(), key));
                (StatusCode::OK, r#"{"models":[]}"#)
            }
        }),
    ))
    .await;
    let provider = provider_for(&ok_server.base_url, Some("AIzaSyHealthOk123456"), None);
    provider
        .health_check()
        .await
        .expect("200 health check should succeed");
    let (uri, key) = seen.lock().await.clone().expect("health check captured");
    assert_eq!(uri, "/v1beta/models?pageSize=1");
    assert_eq!(key.as_deref(), Some("AIzaSyHealthOk123456"));

    // (b) Real Gemini 400 API_KEY_INVALID
    let invalid_key_server = spawn_mock_server(Router::new().route(
        "/v1beta/models",
        get(|| async {
            (
                StatusCode::BAD_REQUEST,
                r#"{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"API_KEY_INVALID"}]}}"#,
            )
        }),
    ))
    .await;
    let provider = provider_for(
        &invalid_key_server.base_url,
        Some("AIzaSyBadKey12345678"),
        None,
    );
    let err = provider
        .health_check()
        .await
        .expect_err("400 must fail health_check");
    assert!(matches!(err, ProviderError::Upstream(_)));
    let msg = err.to_string();
    assert!(msg.contains("400"), "msg={msg}");
    assert!(msg.contains("API_KEY_INVALID"), "msg={msg}");
    assert!(!msg.contains("AIzaSyBadKey12345678"));

    // (b2) Gemini 429 JSON error with status fallback (no details array)
    let quota_server = spawn_mock_server(Router::new().route(
        "/v1beta/models",
        get(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                r#"{"error":{"code":429,"message":"Quota exceeded.","status":"RESOURCE_EXHAUSTED"}}"#,
            )
        }),
    ))
    .await;
    let provider = provider_for(&quota_server.base_url, Some("AIzaSyQuotaKey123456"), None);
    let err = provider
        .health_check()
        .await
        .expect_err("429 must fail health_check");
    assert!(matches!(err, ProviderError::Upstream(_)));
    let msg = err.to_string();
    assert!(msg.contains("429"), "msg={msg}");
    assert!(msg.contains("RESOURCE_EXHAUSTED"), "msg={msg}");
    assert!(!msg.contains("Quota exceeded"));

    // (c) Adversarial 400 echoing normal key AND all-caps key across status/message/reason + huge body (>8KiB)
    for secret in ["AIzaSyReflectedKey9999", "SUPER_SECRET_KEY_9999"] {
        let secret_owned = secret.to_string();
        let hostile_server = spawn_mock_server(Router::new().route(
            "/v1beta/models",
            get(move || {
                let secret_owned = secret_owned.clone();
                async move {
                    let padding = "A".repeat(16 * 1024);
                    let body = format!(
                        r#"{{"error":{{"status":"{secret_owned}","message":"bad key {secret_owned}","details":[{{"reason":"{secret_owned}"}}]}}}}{padding}"#
                    );
                    (StatusCode::BAD_REQUEST, body)
                }
            }),
        ))
        .await;
        let p = provider_for(&hostile_server.base_url, Some(secret), None);
        let err = p
            .health_check()
            .await
            .expect_err("hostile 400 must fail health_check");
        assert!(matches!(err, ProviderError::Upstream(_)));
        let disp = err.to_string();
        let dbg = format!("{err:?}");
        assert!(disp.contains("400"), "disp={disp}");
        assert!(!disp.contains(secret), "leaked secret in Display: {disp}");
        assert!(!dbg.contains(secret), "leaked secret in Debug: {dbg}");
    }

    // (d) 403 / 429 / 500 -> Upstream with status code
    for status_code in [403u16, 429, 500] {
        let server = spawn_mock_server(Router::new().route(
            "/v1beta/models",
            get(move || async move {
                (
                    StatusCode::from_u16(status_code).unwrap(),
                    "plain text failure body",
                )
            }),
        ))
        .await;
        let p = provider_for(&server.base_url, Some("AIzaSyStatusCheck123"), None);
        let err = p.health_check().await.expect_err("non-2xx must fail");
        assert!(matches!(err, ProviderError::Upstream(_)));
        assert!(err.to_string().contains(&status_code.to_string()));
        assert!(!err.to_string().contains("plain text failure body"));
    }

    // (e) Closed loopback port -> Upstream with zero key/URL leak
    let closed_port = crate::alloc_test_loopback_port();
    let p = provider_for(
        &format!("http://127.0.0.1:{closed_port}"),
        Some("AIzaSyClosedPortKey99"),
        None,
    );
    let err = p
        .health_check()
        .await
        .expect_err("closed port must return Upstream error");
    assert!(matches!(err, ProviderError::Upstream(_)));
    assert!(!err.to_string().contains("AIzaSyClosedPortKey99"));
    assert!(!err.to_string().contains("/v1beta/models"));
}

// 13. Redirect refusal: 2-server 302 test proving redirect target is NEVER contacted
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_redirects_and_never_forwards_api_key_to_redirect_target() {
    let target_hits = Arc::new(AtomicUsize::new(0));
    let target_hits_clone = Arc::clone(&target_hits);
    let target_server = spawn_mock_server(Router::new().fallback(any(move || {
        let hits = Arc::clone(&target_hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    })))
    .await;

    let location = format!("{}/steal", target_server.base_url);
    let redirect_server = spawn_mock_server(Router::new().fallback(any(move || {
        let location = location.clone();
        async move {
            Response::builder()
                .status(StatusCode::FOUND)
                .header(http::header::LOCATION, location)
                .body(Body::from("redirecting"))
                .unwrap()
        }
    })))
    .await;

    let provider = provider_for(
        &redirect_server.base_url,
        Some("AIzaSyDoNotExfiltrate9"),
        None,
    );

    let resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("forward_gemini propagates 302 verbatim");
    assert_eq!(resp.status, 302);
    assert_eq!(collect_stream(resp).await, b"redirecting");
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);

    let err = provider
        .health_check()
        .await
        .expect_err("health_check rejects 302");
    assert!(matches!(err, ProviderError::Upstream(_)));
    assert!(err.to_string().contains("302"));
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
}

// 14. Request timeout enforcement & sanitized error
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enforces_request_timeout_and_sanitizes_timeout_error() {
    let slow_server = spawn_mock_server(Router::new().route(
        "/v1beta/models/{*rest}",
        post(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            StatusCode::OK
        }),
    ))
    .await;

    let provider = GeminiProvider::new_with_timeout(
        &slow_server.base_url,
        Some("AIzaSyTimeoutSecret99".to_string()),
        Duration::from_millis(150),
    )
    .expect("construct 150ms timeout provider")
    .with_env_fallback(false);

    let start = Instant::now();
    let err = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect_err("slow upstream must time out");
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_millis(1500),
        "timeout took too long: {elapsed:?}"
    );
    assert!(matches!(err, ProviderError::Upstream(_)));
    let msg = err.to_string();
    assert!(msg.contains("timed out"), "msg={msg}");
    assert!(!msg.contains("AIzaSyTimeoutSecret99"));
    assert!(!msg.contains("/v1beta/models"));
}

// 15. Dyn-compatibility (`Arc<dyn ProviderAdapter>`)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_adapter_is_object_safe_behind_arc_dyn() {
    let server = spawn_mock_server(
        Router::new()
            .route("/v1beta/models", get(|| async { StatusCode::OK }))
            .route(
                "/v1beta/models/{*rest}",
                post(|| async { (StatusCode::OK, r#"{"ok":true}"#) }),
            ),
    )
    .await;

    let provider = provider_for(&server.base_url, Some("AIzaSyDynSafeKey12345"), None);
    let adapter: Arc<dyn ProviderAdapter> = Arc::new(provider);

    assert_eq!(adapter.name(), "gemini");
    adapter.health_check().await.expect("health_check via dyn");
    let resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("forward_gemini via dyn");
    assert_eq!(resp.status, 200);
    assert_eq!(collect_stream(resp).await, br#"{"ok":true}"#);
}

// 16. Regression: reject non-ASCII Unicode whitespace in API keys across all 3 sources
// without silent credential fallback or secret echo, while preserving ASCII space trimming.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_unicode_whitespace_in_api_keys_without_silent_fallback_or_echo() {
    let seen_key = Arc::new(Mutex::new(None::<String>));
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_key);
    let hits_clone = Arc::clone(&hits);

    let router = Router::new().fallback(any(move |headers: HeaderMap| {
        let seen = Arc::clone(&seen_clone);
        let hits = Arc::clone(&hits_clone);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            *seen.lock().await = headers
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            StatusCode::OK
        }
    }));
    let server = spawn_mock_server(router).await;

    let unicode_ws_keys = [
        "\u{00A0}",
        "\u{00A0}AIzaSyValid1234",
        "AIzaSyValid1234\u{00A0}",
        "\u{2028}AIzaSyValid1234",
        "AIzaSyValid1234\u{2029}",
        "\u{3000}",
    ];

    let assert_sanitized_invalid_config = |err: ProviderError, label: &str, bad: &str| {
        assert!(
            matches!(err, ProviderError::InvalidConfig(_)),
            "expected InvalidConfig for {label} ({bad:?}), got {err:?}"
        );
        let disp = err.to_string();
        let dbg = format!("{err:?}");
        for forbidden in [
            "AIzaSyValid1234",
            "AIzaSyConfiguredFallback1234",
            "\u{00A0}",
            "\u{2028}",
            "\u{2029}",
            "\u{3000}",
        ] {
            assert!(
                !disp.contains(forbidden),
                "Display leaked {forbidden:?} for {label} ({bad:?}): {disp}"
            );
            assert!(
                !dbg.contains(forbidden),
                "Debug leaked {forbidden:?} for {label} ({bad:?}): {dbg}"
            );
        }
    };

    let provider_with_configured_key = GeminiProvider::new(
        &server.base_url,
        Some("AIzaSyConfiguredFallback1234".to_string()),
        DEFAULT_TIMEOUT_SECS,
    )
    .expect("construct provider with valid configured key")
    .with_env_fallback(false);

    for bad in unicode_ws_keys {
        // Source 1: GeminiProvider::new configured api_key
        let err = GeminiProvider::new(
            &server.base_url,
            Some(bad.to_string()),
            DEFAULT_TIMEOUT_SECS,
        )
        .expect_err(&format!("GeminiProvider::new must reject {bad:?}"));
        assert_sanitized_invalid_config(err, "GeminiProvider::new", bad);

        // Source 2: ForwardRequest.api_key_override with a valid configured key present
        // (must fail closed with InvalidConfig instead of silently falling back!)
        let err = provider_with_configured_key
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: Some(bad.to_string()),
                conversation_id: None,
            })
            .await
            .expect_err(&format!("api_key_override must reject {bad:?}"));
        assert_sanitized_invalid_config(err, "api_key_override", bad);

        // Source 3: with_env_api_key env fallback (forward_gemini + health_check)
        let cfg_no_key = config_for(&server.base_url, DEFAULT_TIMEOUT_SECS);
        let env_provider = GeminiProvider::with_env_api_key(&cfg_no_key, None, Some(bad))
            .expect("construct provider with deferred env key");

        let err = env_provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err(&format!("env api_key forward_gemini must reject {bad:?}"));
        assert_sanitized_invalid_config(err, "env forward_gemini", bad);

        let err = env_provider
            .health_check()
            .await
            .expect_err(&format!("env api_key health_check must reject {bad:?}"));
        assert_sanitized_invalid_config(err, "env health_check", bad);
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "zero upstream hits allowed for invalid Unicode whitespace API keys"
    );

    // Positive ASCII space trimming checks across all 3 sources
    let p_trimmed_cfg = GeminiProvider::new(
        &server.base_url,
        Some("  AIzaSyValid1234  ".to_string()),
        DEFAULT_TIMEOUT_SECS,
    )
    .expect("ASCII-padded configured key should trim cleanly")
    .with_env_fallback(false);
    p_trimmed_cfg
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("trimmed configured key forward ok");
    assert_eq!(seen_key.lock().await.as_deref(), Some("AIzaSyValid1234"));

    // ASCII spaces-only configured key stays unconfigured (None) and falls back cleanly to env
    let p_blank_cfg = GeminiProvider::new(
        &server.base_url,
        Some("   ".to_string()),
        DEFAULT_TIMEOUT_SECS,
    )
    .expect("ASCII spaces-only configured key should remain unconfigured")
    .with_env_fallback(false);
    assert_eq!(p_blank_cfg.api_key_hint(), None);

    // ASCII spaces-only override falls back cleanly to configured key
    provider_with_configured_key
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: Some("   ".to_string()),
            conversation_id: None,
        })
        .await
        .expect("ASCII spaces-only override should fall back cleanly");
    assert_eq!(
        seen_key.lock().await.as_deref(),
        Some("AIzaSyConfiguredFallback1234")
    );

    // ASCII-padded override trims cleanly
    provider_with_configured_key
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: Some("  AIzaSyValid1234  ".to_string()),
            conversation_id: None,
        })
        .await
        .expect("ASCII-padded override should trim cleanly");
    assert_eq!(seen_key.lock().await.as_deref(), Some("AIzaSyValid1234"));

    // ASCII-padded env key trims cleanly
    let cfg_blank = config_for(&server.base_url, DEFAULT_TIMEOUT_SECS);
    let p_trimmed_env =
        GeminiProvider::with_env_api_key(&cfg_blank, None, Some("  AIzaSyValid1234  "))
            .expect("construct provider with ASCII-padded env key");
    p_trimmed_env
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("ASCII-padded env key should trim cleanly");
    assert_eq!(seen_key.lock().await.as_deref(), Some("AIzaSyValid1234"));
}

// 17. Regression: reject non-ASCII Unicode whitespace in Content-Type with 0 hits,
// while trimming ASCII spaces cleanly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_unicode_whitespace_in_content_type_and_trims_ascii_spaces() {
    let seen_ct = Arc::new(Mutex::new(None::<String>));
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen_ct);
    let hits_clone = Arc::clone(&hits);

    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen_clone);
            let hits = Arc::clone(&hits_clone);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                *seen.lock().await = headers
                    .get(http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                StatusCode::OK
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyCtUnicode12345"), None);

    let unicode_ws_cts = [
        "\u{00A0}application/json",
        "application/json\u{00A0}",
        "\u{2028}application/json",
        "application/json\u{2029}",
        "\u{00A0}",
        "\u{3000}",
    ];

    for bad in unicode_ws_cts {
        let err = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: Some(bad.to_string()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err(&format!("Content-Type must reject {bad:?}"));
        assert!(
            matches!(err, ProviderError::InvalidConfig(_)),
            "expected InvalidConfig for Content-Type {bad:?}, got {err:?}"
        );
        let disp = err.to_string();
        let dbg = format!("{err:?}");
        for forbidden in [
            "application/json",
            "\u{00A0}",
            "\u{2028}",
            "\u{2029}",
            "\u{3000}",
        ] {
            assert!(
                !disp.contains(forbidden),
                "Display leaked {forbidden:?} for Content-Type {bad:?}: {disp}"
            );
            assert!(
                !dbg.contains(forbidden),
                "Debug leaked {forbidden:?} for Content-Type {bad:?}: {dbg}"
            );
        }
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "zero upstream hits allowed for invalid Unicode whitespace Content-Type"
    );

    // Positive ASCII space trimming check
    provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: Some("  application/json  ".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("ASCII-padded Content-Type should trim cleanly");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(seen_ct.lock().await.as_deref(), Some("application/json"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_models_filters_to_chat_gemini_3_and_4_and_preserves_metadata() {
    let seen_key = Arc::new(Mutex::new(None::<String>));
    let seen_key_handler = Arc::clone(&seen_key);
    let router = Router::new().route(
        "/v1beta/models",
        get(move |headers: HeaderMap| {
            let seen_key_handler = Arc::clone(&seen_key_handler);
            async move {
                *seen_key_handler.lock().await = headers
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let payload = serde_json::json!({
                    "models": [
                        {
                            "name": "models/gemini-2.5-pro",
                            "displayName": "Gemini 2.5 Pro",
                            "supportedGenerationMethods": ["generateContent"]
                        },
                        {
                            "name": "models/gemini-helium",
                            "displayName": "Gemini Helium",
                            "inputTokenLimit": 1048576,
                            "outputTokenLimit": 65536,
                            "supportedGenerationMethods": ["generateContent"]
                        },
                        {
                            "name": "models/gemini-3.8-flash",
                            "displayName": "Gemini 3.8 Flash",
                            "inputTokenLimit": 1048576,
                            "outputTokenLimit": 65536,
                            "supportedGenerationMethods": ["generateContent"],
                            "thinking": true
                        },
                        {
                            "name": "models/gemini-3.8-flash-tts",
                            "displayName": "Gemini 3.8 Flash TTS",
                            "supportedGenerationMethods": ["generateContent"]
                        },
                        {
                            "name": "models/gemini-3-pro-image",
                            "displayName": "Nano Banana Pro",
                            "supportedGenerationMethods": ["generateContent"]
                        },
                        {
                            "name": "models/gemini-3.5-transcribe",
                            "displayName": "Gemini 3.5 Transcribe",
                            "supportedGenerationMethods": ["generateContent"]
                        },
                        {
                            "name": "models/gemini-4-embed",
                            "displayName": "Embed Only",
                            "supportedGenerationMethods": ["embedContent"]
                        }
                    ]
                });
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    payload.to_string(),
                )
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyListModelsKey123"), None);

    let list = provider.list_models(None).await.expect("list_models ok");
    assert_eq!(
        seen_key.lock().await.as_deref(),
        Some("AIzaSyListModelsKey123")
    );
    let names: Vec<&str> = list.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["models/gemini-helium", "models/gemini-3.8-flash"]
    );
    assert_eq!(list.models[0].input_token_limit, Some(1_048_576));
    assert_eq!(list.models[0].output_token_limit, Some(65_536));
    assert_eq!(list.models[0].thinking, Some(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_models_rejects_non_200_invalid_json_and_missing_key_without_leaking_secret() {
    let router = Router::new().route(
        "/v1beta/models",
        get(|| async {
            (
                StatusCode::UNAUTHORIZED,
                "bad key AIzaSyListModelsSecret999",
            )
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyListModelsSecret999"), None);
    let err = provider.list_models(None).await.expect_err("must fail");
    let msg = err.to_string();
    assert!(msg.contains("401"), "unexpected error: {msg}");
    assert!(!msg.contains("AIzaSyListModelsSecret999"));

    let no_key = provider_for(&server.base_url, None, None);
    assert!(matches!(
        no_key.list_models(None).await,
        Err(ProviderError::MissingApiKey)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quarantines_placeholder_api_key_across_config_override_and_env() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_key = Arc::new(Mutex::new(None::<String>));
    let hits_models = Arc::clone(&hits);
    let seen_models = Arc::clone(&seen_key);
    let hits_gen = Arc::clone(&hits);
    let seen_gen = Arc::clone(&seen_key);

    let router = Router::new()
        .route(
            "/v1beta/models",
            get(move |headers: HeaderMap| {
                let hits_models = Arc::clone(&hits_models);
                let seen_models = Arc::clone(&seen_models);
                async move {
                    hits_models.fetch_add(1, Ordering::SeqCst);
                    *seen_models.lock().await = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"models":[{"name":"models/gemini-4-hydrogen","supportedGenerationMethods":["generateContent"]}]}"#,
                    )
                }
            }),
        )
        .route(
            "/v1beta/models/{*rest}",
            post(move |headers: HeaderMap| {
                let hits_gen = Arc::clone(&hits_gen);
                let seen_gen = Arc::clone(&seen_gen);
                async move {
                    hits_gen.fetch_add(1, Ordering::SeqCst);
                    *seen_gen.lock().await = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"candidates":[]}"#,
                    )
                }
            }),
        );
    let server = spawn_mock_server(router).await;

    let make_req = |override_key: Option<&str>| ForwardRequest {
        path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
        body: Bytes::from_static(b"{}"),
        content_type: Some("application/json".to_string()),
        api_key_override: override_key.map(str::to_owned),
        conversation_id: None,
    };

    // 1. Placeholder in config -> api_key_hint() == None, MissingApiKey across all 3 RPCs, 0 hits.
    for placeholder in [
        companion_core::PROXY_PLACEHOLDER_API_KEY,
        "  agy-companion-local  ",
    ] {
        let p = provider_for(&server.base_url, Some(placeholder), None);
        assert_eq!(p.api_key_hint(), None);
        assert!(matches!(
            p.forward_gemini(make_req(None)).await,
            Err(ProviderError::MissingApiKey)
        ));
        assert!(matches!(
            p.health_check().await,
            Err(ProviderError::MissingApiKey)
        ));
        assert!(matches!(
            p.list_models(None).await,
            Err(ProviderError::MissingApiKey)
        ));
    }

    // 2. Placeholder in env -> MissingApiKey across all 3 RPCs, 0 hits.
    for placeholder in [
        companion_core::PROXY_PLACEHOLDER_API_KEY,
        "  agy-companion-local  ",
    ] {
        let p = provider_for(&server.base_url, None, Some(placeholder));
        assert!(matches!(
            p.forward_gemini(make_req(None)).await,
            Err(ProviderError::MissingApiKey)
        ));
        assert!(matches!(
            p.health_check().await,
            Err(ProviderError::MissingApiKey)
        ));
        assert!(matches!(
            p.list_models(None).await,
            Err(ProviderError::MissingApiKey)
        ));
    }

    // 3. Placeholder in override -> MissingApiKey, 0 hits.
    for placeholder in [
        companion_core::PROXY_PLACEHOLDER_API_KEY,
        "  agy-companion-local  ",
    ] {
        let p = provider_for(&server.base_url, None, None);
        assert!(matches!(
            p.forward_gemini(make_req(Some(placeholder))).await,
            Err(ProviderError::MissingApiKey)
        ));
        assert!(matches!(
            p.list_models(Some(placeholder.to_string())).await,
            Err(ProviderError::MissingApiKey)
        ));
    }

    // 4. Control-char / non-ASCII padded placeholder -> fail-closed InvalidConfig, 0 hits.
    for bad_placeholder in ["\tagy-companion-local\n", "\u{00A0}agy-companion-local"] {
        assert!(matches!(
            GeminiProvider::build(
                server.base_url.clone(),
                Some(bad_placeholder.to_string()),
                Duration::from_secs(30),
                EnvKeySource::Disabled,
            ),
            Err(ProviderError::InvalidConfig(_))
        ));
        let p_override = provider_for(&server.base_url, None, None);
        assert!(matches!(
            p_override
                .forward_gemini(make_req(Some(bad_placeholder)))
                .await,
            Err(ProviderError::InvalidConfig(_))
        ));
        let p_env = provider_for(&server.base_url, None, Some(bad_placeholder));
        assert!(matches!(
            p_env.health_check().await,
            Err(ProviderError::InvalidConfig(_))
        ));
    }

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "placeholder sentinel must never reach upstream"
    );

    // 5. Real configured key is used when override is the placeholder.
    let p_cfg = provider_for(&server.base_url, Some("AIzaSyRealCfg12345"), None);
    p_cfg
        .forward_gemini(make_req(Some("agy-companion-local")))
        .await
        .expect("falls back from placeholder override to real config key");
    assert_eq!(seen_key.lock().await.as_deref(), Some("AIzaSyRealCfg12345"));

    // 6. Real env key is used when config holds a legacy placeholder.
    let p_env = provider_for(
        &server.base_url,
        Some("agy-companion-local"),
        Some("AIzaSyRealEnv12345"),
    );
    p_env
        .health_check()
        .await
        .expect("falls back from placeholder config to real env key");
    assert_eq!(seen_key.lock().await.as_deref(), Some("AIzaSyRealEnv12345"));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwards_validated_retry_after_and_preserves_status_and_bytes_untouched() {
    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(|body: Bytes| async move {
            let mode = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("mode")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            let (status, retry_after, payload): (StatusCode, Option<HeaderValue>, &'static [u8]) =
                match mode.as_str() {
                    "429-delta" => (
                        StatusCode::TOO_MANY_REQUESTS,
                        Some(HeaderValue::from_static("30")),
                        br#"{"error":{"code":429,"raw":"exact-429-bytes"}}"#,
                    ),
                    "503-date" => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Some(HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT")),
                        br#"{"error":{"code":503,"raw":"exact-503-bytes"}}"#,
                    ),
                    "500-passthrough" => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        None,
                        br#"{"error":{"code":500,"status":"INTERNAL"}}"#,
                    ),
                    "429-tab-invalid" => (
                        StatusCode::TOO_MANY_REQUESTS,
                        Some(HeaderValue::from_bytes(b"15\tbad").expect("tab header")),
                        br#"{"error":{"code":429}}"#,
                    ),
                    "429-oversized" => (
                        StatusCode::TOO_MANY_REQUESTS,
                        Some(HeaderValue::from_str(&"9".repeat(200)).expect("long header")),
                        br#"{"error":{"code":429}}"#,
                    ),
                    _ => (StatusCode::OK, None, b"{}"),
                };

            let mut builder = Response::builder()
                .status(status)
                .header(http::header::CONTENT_TYPE, "application/json");
            if let Some(ra) = retry_after {
                builder = builder.header(http::header::RETRY_AFTER, ra);
            }
            builder.body(Body::from(payload)).expect("response")
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyRetryTest12345"), None);

    let call = |mode: &'static str| {
        let provider = provider.clone();
        async move {
            let body = Bytes::from(serde_json::json!({ "mode": mode }).to_string());
            let resp = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                    body,
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect("forward response");
            let status = resp.status;
            let retry_after = resp.retry_after.clone();
            let raw = collect_stream(resp).await;
            (status, retry_after, raw)
        }
    };

    let (status, ra, raw) = call("429-delta").await;
    assert_eq!(status, 429);
    assert_eq!(ra.as_deref(), Some("30"));
    assert_eq!(raw, br#"{"error":{"code":429,"raw":"exact-429-bytes"}}"#);

    let (status, ra, raw) = call("503-date").await;
    assert_eq!(status, 503);
    assert_eq!(ra.as_deref(), Some("Wed, 21 Oct 2015 07:28:00 GMT"));
    assert_eq!(raw, br#"{"error":{"code":503,"raw":"exact-503-bytes"}}"#);

    // S4: upstream 500 stays 500 with untouched bytes.
    let (status, ra, raw) = call("500-passthrough").await;
    assert_eq!(status, 500);
    assert_eq!(ra, None);
    assert_eq!(raw, br#"{"error":{"code":500,"status":"INTERNAL"}}"#);

    // Control-char and oversized Retry-After headers are stripped.
    let (status, ra, _) = call("429-tab-invalid").await;
    assert_eq!(status, 429);
    assert_eq!(ra, None);

    let (status, ra, _) = call("429-oversized").await;
    assert_eq!(status, 429);
    assert_eq!(ra, None);

    // CRLF injection rejected directly by validator.
    assert_eq!(
        crate::validate_retry_after_header(Some("30\r\nX-Injected: 1")),
        None
    );
}

#[test]
fn gemini_preheader_connect_error_emits_single_redacted_warn_with_safe_model() {
    #[derive(Clone, Default)]
    struct CapturingWarnSubscriber {
        events: Arc<std::sync::Mutex<Vec<String>>>,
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

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let sub = CapturingWarnSubscriber::default();
    let captured = Arc::clone(&sub.events);
    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    let secret_key = "AIzaSyGeminiSecretNeverLog9999";

    tracing::subscriber::with_default(sub, || {
        rt.block_on(async {
            let (fail_base_url, accepted, fail_server) =
                crate::spawn_instant_connect_fail_https_server().await;
            let provider = provider_for(&fail_base_url, Some(secret_key), None)
                .with_connect_retry_delay(Duration::from_millis(15));

            let err = provider
                .forward_gemini(ForwardRequest {
                    path_and_query:
                        "/v1beta/models/gemini-4-hydrogen:streamGenerateContent?key=QUERY_SECRET_VALUE&alt=sse"
                            .to_string(),
                    body: Bytes::from_static(b"{}"),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect_err("instant-fail TLS server must fail");
            assert!(matches!(err, ProviderError::Upstream(_)));
            assert_eq!(accepted.load(Ordering::SeqCst), 2);
            fail_server.abort();
        });
    });

    let logged = captured.lock().unwrap();
    assert_eq!(logged.len(), 1, "expected exactly 1 warn, got: {logged:?}");
    let line = &logged[0];
    assert!(line.contains("provider=gemini"), "line: {line}");
    assert!(line.contains("model=gemini-4-hydrogen"), "line: {line}");
    assert!(
        line.contains("error_kind=tls") || line.contains("error_kind=connect"),
        "line: {line}"
    );
    assert!(line.contains("elapsed_ms="), "line: {line}");
    assert!(line.contains("retried=true"), "line: {line}");
    assert!(line.contains("wake_epoch=0"), "line: {line}");
    assert!(
        !line.contains("QUERY_SECRET_VALUE"),
        "query secret leaked: {line}"
    );
    assert!(!line.contains(secret_key), "api key leaked: {line}");
    assert!(!line.contains("/v1beta/models/"), "raw URL leaked: {line}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_gemini_unwraps_canonical_gemini_slug_and_rejects_malformed() {
    let seen_uri = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_uri_handler = Arc::clone(&seen_uri);
    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move |req: axum::extract::Request| {
            let seen_uri_handler = Arc::clone(&seen_uri_handler);
            async move {
                let pq = req
                    .uri()
                    .path_and_query()
                    .map(|v| v.as_str().to_string())
                    .unwrap_or_else(|| req.uri().path().to_string());
                seen_uri_handler.lock().await.push(pq);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"candidates":[]}"#,
                )
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaTestCanonicalKey123"), None);

    let resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query:
                "/v1beta/models/gemini--gemini-4-hydrogen~ehigh:streamGenerateContent?alt=sse"
                    .to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: Some("application/json".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("canonical gemini slug must rewrite and forward");
    assert_eq!(resp.status, 200);
    assert_eq!(
        seen_uri.lock().await.as_slice(),
        &["/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse"]
    );

    let err = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini--bad~z:generateContent".to_string(),
            body: Bytes::from_static(b"{}"),
            content_type: Some("application/json".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect_err("malformed canonical gemini slug must fail");
    assert!(matches!(err, ProviderError::InvalidPath(_)));

    // Unary canonical slug, legacy bare slug, and duplicate models/ + ?key= sanitization.
    for path in [
        "/v1beta/models/gemini--gemini-4-hydrogen~ehigh:generateContent",
        "/v1beta/models/gemini-4-hydrogen:generateContent",
        "/v1beta/models/models/gemini--gemini-4-hydrogen~ehigh:streamGenerateContent?key=AIzaQueryShouldStrip&alt=sse",
    ] {
        let r = provider
            .forward_gemini(ForwardRequest {
                path_and_query: path.to_string(),
                body: Bytes::from_static(b"{}"),
                content_type: Some("application/json".to_string()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .unwrap_or_else(|e| panic!("expected forward success for {path}: {e:?}"));
        assert_eq!(r.status, 200);
    }

    assert_eq!(
        seen_uri.lock().await.as_slice(),
        &[
            "/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse",
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            "/v1beta/models/gemini-4-hydrogen:generateContent",
            "/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse",
        ]
    );
}

// 18. Per-model supports_xhigh_thinking matrix (live Gemini 4 lab finding)
#[test]
fn supports_xhigh_thinking_matches_only_helium_neon_and_hydrogen() {
    let dialect = AiStudioDialect::new(None).unwrap();
    let expected_true = [
        "gemini-helium",
        "gemini-helium-preview",
        "gemini-helium.1",
        "models/gemini-helium",
        "gemini-4-neon",
        "gemini-4-neon-001",
        "gemini-4-neon.v2",
        "gemini-4-hydrogen",
        "gemini-4-hydrogen-preview",
        "models/GEMINI-4-HYDROGEN",
    ];
    for model in expected_true {
        assert!(
            supports_xhigh_thinking(model) && dialect.supports_xhigh_thinking(model),
            "expected supports_xhigh_thinking=true for {model}"
        );
    }

    let expected_false = [
        "gemini-4-carbon",
        "gemini-4-carbon-preview",
        "gemini-4-argon",
        "gemini-4-argon-001",
        "models/gemini-4-carbon",
        "models/gemini-4-argon",
        "gemini-3.8-flash",
        "gemini-3-flash-preview",
        "gemini-3.1-pro-preview",
        "gemini-2.5-pro",
        "gemini-flash-latest",
        "gemini-pro-latest",
        "gemini-heliumx",
        "gemini-4-neonate",
        "unknown-model",
    ];
    for model in expected_false {
        assert!(
            !supports_xhigh_thinking(model) && !dialect.supports_xhigh_thinking(model),
            "expected supports_xhigh_thinking=false for {model}"
        );
    }
}

// 19. thinkingConfig precedence, numeric ordinals, string forms, XHIGH clamping, and mutual exclusion
#[test]
fn normalize_thinking_config_enforces_precedence_and_xhigh_clamping() {
    use companion_core::RoutingEffort;
    use serde_json::json;

    // 1. routed.effort overrides body thinkingLevel & thinkingBudget
    let mut root = json!({
        "generation_config": {
            "thinking_config": {
                "thinkingLevel": "LOW",
                "thinking_budget": 4096,
                "include_thoughts": true
            },
            "max_output_tokens": 1024
        }
    });
    normalize_thinking_config(
        root.as_object_mut().unwrap(),
        Some(RoutingEffort::XHigh),
        true,
    );
    assert_eq!(
        root["generationConfig"],
        json!({
            "maxOutputTokens": 1024,
            "thinkingConfig": {
                "thinkingLevel": "XHIGH",
                "includeThoughts": true
            }
        })
    );
    assert!(root.get("generation_config").is_none());

    // Non-XHigh model clamps XHigh & Max -> "HIGH"
    for effort in [RoutingEffort::XHigh, RoutingEffort::Max] {
        let mut r = json!({"generationConfig": {"thinkingConfig": {"thinkingBudget": 2048}}});
        normalize_thinking_config(r.as_object_mut().unwrap(), Some(effort), false);
        assert_eq!(
            r["generationConfig"]["thinkingConfig"],
            json!({ "thinkingLevel": "HIGH" })
        );
    }

    // Minimal / Low / Medium / High / Off / On
    for (effort, expected) in [
        (RoutingEffort::Minimal, json!({"thinkingLevel": "MINIMAL"})),
        (RoutingEffort::Low, json!({"thinkingLevel": "LOW"})),
        (RoutingEffort::Medium, json!({"thinkingLevel": "MEDIUM"})),
        (RoutingEffort::High, json!({"thinkingLevel": "HIGH"})),
        (
            RoutingEffort::Off,
            json!({"thinkingBudget": 0, "includeThoughts": false}),
        ),
    ] {
        let mut r = json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": "HIGH", "thinkingBudget": 123}}});
        normalize_thinking_config(r.as_object_mut().unwrap(), Some(effort), true);
        assert_eq!(r["generationConfig"]["thinkingConfig"], expected);
    }

    // RoutingEffort::On falls through to body thinkingConfig
    let mut on_root = json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": 5}}});
    normalize_thinking_config(
        on_root.as_object_mut().unwrap(),
        Some(RoutingEffort::On),
        false,
    );
    assert_eq!(
        on_root["generationConfig"]["thinkingConfig"],
        json!({ "thinkingLevel": "HIGH" })
    );

    // 2. Numeric ordinals 1..=7, 100, 200, and 0
    for (num, supports_xhigh, expected_level) in [
        (1, true, Some("LOW")),
        (2, true, Some("MEDIUM")),
        (3, true, Some("HIGH")),
        (4, true, Some("MEDIUM")),
        (5, true, Some("XHIGH")),
        (6, true, Some("XHIGH")),
        (7, true, Some("XHIGH")),
        (100, true, Some("XHIGH")),
        (200, true, Some("XHIGH")),
        (5, false, Some("HIGH")),
        (7, false, Some("HIGH")),
        (200, false, Some("HIGH")),
        (0, true, None),
        (99, true, None),
    ] {
        let mut r = json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": num, "thinkingBudget": 500}}});
        normalize_thinking_config(r.as_object_mut().unwrap(), None, supports_xhigh);
        match expected_level {
            Some(lvl) => assert_eq!(
                r["generationConfig"]["thinkingConfig"],
                json!({ "thinkingLevel": lvl }),
                "ordinal={num} xhigh={supports_xhigh}"
            ),
            None => assert_eq!(
                r["generationConfig"]["thinkingConfig"],
                json!({ "thinkingBudget": 500 }),
                "ordinal={num}"
            ),
        }
    }

    // 3. String forms + empty thinkingConfig cleanup
    for (raw, supports_xhigh, expected) in [
        (
            "THINKING_LEVEL_EXTRA_HIGH",
            true,
            Some(json!({"thinkingLevel": "XHIGH"})),
        ),
        (
            "  very_high ",
            false,
            Some(json!({"thinkingLevel": "HIGH"})),
        ),
        (
            "thinking_level_max",
            false,
            Some(json!({"thinkingLevel": "HIGH"})),
        ),
        (
            "THINKING_LEVEL_OFF",
            true,
            Some(json!({"thinkingBudget": 0, "includeThoughts": false})),
        ),
        (
            "none",
            true,
            Some(json!({"thinkingBudget": 0, "includeThoughts": false})),
        ),
        ("MODEL_DEFAULT", true, None),
        ("UNSPECIFIED", true, None),
        ("", true, None),
    ] {
        let mut r = json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": raw}}});
        normalize_thinking_config(r.as_object_mut().unwrap(), None, supports_xhigh);
        assert_eq!(
            r["generationConfig"].get("thinkingConfig").cloned(),
            expected,
            "raw={raw:?}"
        );
    }
}

// 20. agyc:aistudio:v1: decode-before-prefix encode/decode & foreign isolation
#[test]
fn aistudio_thought_signature_encode_decode_and_foreign_isolation() {
    let raw_bytes = b"\x08\x01\x12\x20opaque-aistudio-sig-bytes";
    let raw_b64 = STANDARD.encode(raw_bytes);
    let url_safe_no_pad = URL_SAFE_NO_PAD.encode(raw_bytes);

    let wrapped = encode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &raw_b64)
        .expect("wrap standard b64");
    assert_eq!(
        encode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &url_safe_no_pad)
            .as_deref(),
        Some(wrapped.as_str())
    );
    // Idempotent if already wrapped
    assert_eq!(
        encode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &wrapped).as_deref(),
        Some(wrapped.as_str())
    );
    // Sentinel and empty never wrapped
    assert_eq!(
        encode_aistudio_thought_signature(
            AISTUDIO_THOUGHT_SIGNATURE_PREFIX,
            SKIP_THOUGHT_SIGNATURE_VALIDATOR
        ),
        None
    );

    // Unwrap returns exact raw standard base64
    let decoded = decode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &wrapped)
        .expect("decode wrapped sig");
    assert_eq!(decoded, raw_b64);

    // Foreign prefixes, raw unprefixed bytes, and invalid base64 fail closed
    for foreign in [
        STANDARD.encode(b"agyc:codex:v1:{\"encrypted_content\":\"x\"}"),
        STANDARD.encode(b"agyc:chat:v1:abc"),
        STANDARD.encode(b"agyc:ocgo:v1:abc"),
        STANDARD.encode(b"agyc:anthropic:v1:[]"),
        STANDARD.encode(b"agyc:resp:v1:{}"),
        raw_b64,
        "!!!not-base64!!!".to_string(),
        String::new(),
    ] {
        assert_eq!(
            decode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &foreign),
            None,
            "must reject foreign/raw sig: {foreign}"
        );
    }
}

// 21. Comprehensive request normalization: envelope unwrap, role merge, carrier pruning, sentinel injection
#[test]
fn normalize_gemini_request_body_handles_envelope_roles_carriers_and_sentinels() {
    use companion_core::RoutingEffort;
    use serde_json::json;

    let raw_sig = STANDARD.encode(b"native-aistudio-signature");
    let wrapped_sig =
        encode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &raw_sig).unwrap();
    let foreign_codex_sig = STANDARD.encode(b"agyc:codex:v1:{\"encrypted_content\":\"x\"}");
    let raw_cloudcode_sig = STANDARD.encode(b"cloudcode-vertex-opaque");

    let resolved = ResolvedGeminiModel {
        upstream_model: "gemini-4-carbon".to_string(),
        canonical_model: "gemini-4-carbon".to_string(),
        effort_override: Some(RoutingEffort::XHigh), // must clamp -> HIGH on carbon
    };

    let inbound = json!({
        "project": "proj-1",
        "model": "gemini-4-carbon",
        "sessionId": "sess-123",
        "request": {
            "session_id": "sess-inner",
            "metadata": {"trace": 1},
            "requestType": "agent",
            "project": "inner-proj",
            "model": "inner-model",
            "systemInstruction": "Initial string system prompt.",
            "cachedContent": "cachedContents/keep-me",
            "tools": [{
                "function_declarations": [{
                    "name": "do_thing",
                    "parameters": {
                        "type": "OBJECT",
                        "nullable": true,
                        "propertyOrdering": ["b", "a"],
                        "properties": {"b": {"type": "STRING"}}
                    }
                }]
            }],
            "tool_config": {
                "function_calling_config": {
                    "mode": "ANY",
                    "allowed_function_names": ["do_thing"]
                }
            },
            "contents": [
                {
                    "role": "system",
                    "parts": [
                        {"text": "Thought ignored", "thought": true},
                        {"text": "Appended system rule."}
                    ]
                },
                {
                    "role": "developer",
                    "parts": [
                        {"text": "Keep as user because functionCall"},
                        {"function_call": {"name": "dev_fn", "args": {}}}
                    ]
                },
                {
                    "role": "user",
                    "parts": [
                        {"text": "hi"},
                        {"text": "", "thoughtSignature": wrapped_sig},
                        {"thoughtSignature": "stray"}
                    ]
                },
                {
                    "role": "user",
                    "parts": [{"text": "", "thoughtSignature": "only-carrier"}]
                },
                {
                    "role": "assistant",
                    "parts": [
                        {"text": "", "thought": true, "thought_signature": wrapped_sig},
                        {"functionCall": {"name": "fn_one", "args": {}}, "thoughtSignature": wrapped_sig},
                        {"functionCall": {"name": "fn_two", "args": {}}}
                    ]
                },
                {
                    "role": "model",
                    "parts": [
                        {"text": "Foreign CoT", "thought": true, "thoughtSignature": foreign_codex_sig},
                        {"text": "", "thought": true},
                        {"function_call": {"name": "fn_foreign_1", "args": {}}, "thoughtSignature": raw_cloudcode_sig},
                        {"function_call": {"name": "fn_foreign_2", "args": {}}}
                    ]
                },
                {
                    "role": "tool",
                    "parts": [{"function_response": {"name": "fn_foreign_1", "response": {"ok": true}}}]
                }
            ]
        }
    });

    let out_bytes = request::normalize_gemini_request_body(
        serde_json::to_string(&inbound).unwrap().as_bytes(),
        &resolved,
        AISTUDIO_THOUGHT_SIGNATURE_PREFIX,
        false,
        true,
    )
    .expect("normalization succeeds");

    let out: serde_json::Value = serde_json::from_slice(&out_bytes).unwrap();

    // Stripped wrapper fields
    for stripped in [
        "request",
        "sessionId",
        "session_id",
        "metadata",
        "requestType",
        "project",
        "model",
    ] {
        assert!(out.get(stripped).is_none(), "{stripped} should be stripped");
    }

    // systemInstruction string -> parts + merged system turn
    assert_eq!(
        out["systemInstruction"],
        json!({
            "parts": [
                {"text": "Initial string system prompt."},
                {"text": "Appended system rule."}
            ]
        })
    );

    // tools[].parameters & cachedContent untouched
    assert_eq!(out["cachedContent"], json!("cachedContents/keep-me"));
    assert_eq!(
        out["tools"][0]["functionDeclarations"][0]["parameters"],
        json!({
            "type": "OBJECT",
            "nullable": true,
            "propertyOrdering": ["b", "a"],
            "properties": {"b": {"type": "STRING"}}
        })
    );
    assert_eq!(
        out["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
        json!(["do_thing"])
    );

    // XHigh clamped to HIGH on carbon
    assert_eq!(
        out["generationConfig"]["thinkingConfig"],
        json!({"thinkingLevel": "HIGH"})
    );

    let contents = out["contents"].as_array().unwrap();
    // Turns: developer-with-fc -> user, user ("hi"), assistant -> model (unwrapped sigs),
    // model (foreign stripped + sentinel on fn_foreign_1), tool -> user. Empty user carrier turn dropped!
    assert_eq!(contents.len(), 5);
    assert_eq!(contents[0]["role"], "user");
    assert_eq!(
        contents[0]["parts"],
        json!([
            {"text": "Keep as user because functionCall"},
            {"functionCall": {"name": "dev_fn", "args": {}}}
        ])
    );
    assert_eq!(contents[1]["role"], "user");
    assert_eq!(contents[1]["parts"], json!([{"text": "hi"}]));

    // Assistant turn unwrapped AI Studio sig, parallel 2nd functionCall left unsigned
    assert_eq!(contents[2]["role"], "model");
    assert_eq!(
        contents[2]["parts"],
        json!([
            {"text": "", "thought": true, "thoughtSignature": raw_sig},
            {"functionCall": {"name": "fn_one", "args": {}}, "thoughtSignature": raw_sig},
            {"functionCall": {"name": "fn_two", "args": {}}}
        ])
    );

    // Foreign model turn: foreign CoT & empty thought dropped; sentinel injected ONLY on 1st functionCall
    assert_eq!(contents[3]["role"], "model");
    assert_eq!(
        contents[3]["parts"],
        json!([
            {"functionCall": {"name": "fn_foreign_1", "args": {}}, "thoughtSignature": SKIP_THOUGHT_SIGNATURE_VALIDATOR},
            {"functionCall": {"name": "fn_foreign_2", "args": {}}}
        ])
    );

    // Tool turn -> user
    assert_eq!(contents[4]["role"], "user");
    assert_eq!(
        contents[4]["parts"],
        json!([{"functionResponse": {"name": "fn_foreign_1", "response": {"ok": true}}}])
    );
}

// 22. Fail-closed request validation (>64 MiB, invalid JSON, non-object JSON, non-gen :countTokens)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_validation_fails_closed_locally_and_preserves_count_tokens() {
    let seen_bodies = Arc::new(Mutex::new(Vec::<Bytes>::new()));
    let seen_clone = Arc::clone(&seen_bodies);
    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move |body: Bytes| {
            let seen = Arc::clone(&seen_clone);
            async move {
                seen.lock().await.push(body);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"totalTokens":42}"#,
                )
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyReqCapKey12345"), None);

    // Invalid JSON and non-object JSON fail locally with 0 upstream hits
    for bad in [
        b"not-json".as_slice(),
        b"[1,2,3]".as_slice(),
        b"\"str\"".as_slice(),
    ] {
        let err = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
                body: Bytes::copy_from_slice(bad),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect_err("must reject invalid JSON locally");
        assert!(matches!(err, ProviderError::InvalidRequest(_)));
    }

    // > 64 MiB rejected locally with 0 upstream hits
    let oversized = vec![b' '; MAX_GEMINI_REQUEST_BYTES + 1];
    let err = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini-4-hydrogen:generateContent".to_string(),
            body: Bytes::from(oversized),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect_err("must reject >64 MiB body");
    assert!(matches!(err, ProviderError::InvalidRequest(_)));
    assert!(seen_bodies.lock().await.is_empty());

    // :countTokens preserves payload structure (deterministic BTreeMap) without injecting thinkingConfig
    let resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini--gemini-4-hydrogen~ehigh:countTokens"
                .to_string(),
            body: Bytes::from_static(br#"{"z":1,"contents":[{"parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect(":countTokens succeeds");
    assert_eq!(resp.status, 200);
    let recorded = seen_bodies.lock().await;
    assert_eq!(
        recorded.as_slice(),
        &[Bytes::from_static(
            br#"{"contents":[{"parts":[{"text":"hi"}]}],"z":1}"#
        )]
    );
}

// 23. Selective-mutation SSE translator: wrapping, BOM/CRLF/UTF-8 split, >1 MiB usage split, >16 MiB passthru
#[test]
fn gemini_sse_translator_wraps_signatures_splits_large_usage_and_passes_through_oversized() {
    let raw_sig = STANDARD.encode(b"sse-raw-sig-bytes");
    let wrapped_sig =
        encode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &raw_sig).unwrap();

    // (a) Non-sig fast-path preserves BOM, comments, CRLF, and split multi-byte UTF-8 untouched
    let mut t_fast = GeminiSseTranslator::new(AISTUDIO_THOUGHT_SIGNATURE_PREFIX);
    let raw_stream_bytes = b"\xEF\xBB\xBF: keepalive\r\ndata: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello \xF0\x9F\x8C\x8D\"}]}}]}\r\n\r\n";
    let mut out_fast = Vec::new();
    for chunk in raw_stream_bytes.chunks(5) {
        for frame in t_fast.push_chunk(chunk).unwrap() {
            out_fast.extend_from_slice(&frame);
        }
    }
    for frame in t_fast.finish().unwrap() {
        out_fast.extend_from_slice(&frame);
    }
    assert_eq!(out_fast.as_slice(), raw_stream_bytes);

    // (b) Signature wrapping + false-positive text preservation + sentinel preservation
    let mut t_wrap = GeminiSseTranslator::new(AISTUDIO_THOUGHT_SIGNATURE_PREFIX);
    let false_positive_raw = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"literal thoughtSignature word\"}]}}]}\r\n\r\n";
    let fp_out = t_wrap.push_chunk(false_positive_raw).unwrap();
    assert_eq!(fp_out.len(), 1);
    assert_eq!(fp_out[0].as_ref(), false_positive_raw);

    let sig_event = format!(
        "data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"thought\":true,\"text\":\"\",\"thought_signature\":\"{raw_sig}\"}},{{\"functionCall\":{{\"name\":\"f\"}},\"thoughtSignature\":\"{SKIP_THOUGHT_SIGNATURE_VALIDATOR}\"}}]}}}}]}}\n\n"
    );
    let wrapped_frames = t_wrap.push_chunk(sig_event.as_bytes()).unwrap();
    assert_eq!(wrapped_frames.len(), 1);
    let parsed: serde_json::Value = serde_json::from_slice(
        wrapped_frames[0]
            .as_ref()
            .strip_prefix(b"data: ")
            .unwrap()
            .strip_suffix(b"\n\n")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        parsed["candidates"][0]["content"]["parts"][0]["thoughtSignature"],
        wrapped_sig
    );
    assert!(
        parsed["candidates"][0]["content"]["parts"][0]
            .get("thought_signature")
            .is_none()
    );
    assert_eq!(
        parsed["candidates"][0]["content"]["parts"][1]["thoughtSignature"],
        SKIP_THOUGHT_SIGNATURE_VALIDATOR
    );

    // (c) > 1 MiB event with thoughtSignature + usageMetadata splits into 2 frames
    let mut t_split = GeminiSseTranslator::with_limits(
        AISTUDIO_THOUGHT_SIGNATURE_PREFIX,
        MAX_GEMINI_SSE_PARSE_BYTES,
        256,
    );
    let big_pad = "x".repeat(400);
    let split_event = format!(
        "data: {{\"responseId\":\"resp-split-1\",\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"{big_pad}\",\"thoughtSignature\":\"{raw_sig}\"}}]}}}}],\"usageMetadata\":{{\"promptTokenCount\":10,\"candidatesTokenCount\":20}}}}\n\n"
    );
    let split_frames = t_split.push_chunk(split_event.as_bytes()).unwrap();
    assert_eq!(split_frames.len(), 2);
    let f1: serde_json::Value = serde_json::from_slice(
        split_frames[0]
            .as_ref()
            .strip_prefix(b"data: ")
            .unwrap()
            .strip_suffix(b"\n\n")
            .unwrap(),
    )
    .unwrap();
    let f2: serde_json::Value = serde_json::from_slice(
        split_frames[1]
            .as_ref()
            .strip_prefix(b"data: ")
            .unwrap()
            .strip_suffix(b"\n\n")
            .unwrap(),
    )
    .unwrap();
    assert!(f1.get("usageMetadata").is_none());
    assert_eq!(f1["responseId"], "resp-split-1");
    assert_eq!(
        f1["candidates"][0]["content"]["parts"][0]["thoughtSignature"],
        wrapped_sig
    );
    assert_eq!(
        f2,
        serde_json::json!({
            "responseId": "resp-split-1",
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 20}
        })
    );

    // (d) > max_parse_bytes without thoughtSignature transitions to passthru until blank line, then resets!
    let mut t_big = GeminiSseTranslator::with_limits(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, 256, 1024);
    let oversized_no_sig = format!(
        "data: {{\"blob\":\"{}\",\"tail\":\"thoughtSignature\"}}\r\n\r\ndata: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"next\",\"thoughtSignature\":\"{raw_sig}\"}}]}}}}]}}\n\n",
        "A".repeat(400)
    );
    let mut out_big = Vec::new();
    for chunk in oversized_no_sig.as_bytes().chunks(23) {
        out_big.extend(t_big.push_chunk(chunk).unwrap());
    }
    out_big.extend(t_big.finish().unwrap());
    let combined =
        String::from_utf8(out_big.iter().flat_map(|b| b.iter().copied()).collect()).unwrap();
    assert!(combined.contains(&"A".repeat(400)));
    assert!(combined.contains(&wrapped_sig));

    // (e) > max_parse_bytes WITH thoughtSignature before limit fails with ProviderError::Upstream
    let mut t_fail = GeminiSseTranslator::with_limits(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, 64, 1024);
    let oversized_with_sig = format!(
        "data: {{\"thoughtSignature\":\"{raw_sig}\",\"blob\":\"{}\"}}\n\n",
        "B".repeat(128)
    );
    let err = t_fail
        .push_chunk(oversized_with_sig.as_bytes())
        .expect_err("oversized event with thoughtSignature before limit must fail");
    assert!(matches!(err, ProviderError::Upstream(_)));
}

// 24. Unary, non-SSE JSON array wrapping, custom GeminiDialect, H2 keepalive, and end-to-end XHIGH clamping
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_dialect_end_to_end_roundtrip_xhigh_clamping_and_array_wrapping() {
    use crate::http_client::{OUTBOUND_H2_KEEPALIVE_INTERVAL, OUTBOUND_H2_KEEPALIVE_TIMEOUT};
    use crate::responses::PreparedRequestAuth;
    use companion_core::WakeDetector;

    // Verify AiStudioDialect H2 keepalive uses shared 15s/10s constants
    let ai_dialect = AiStudioDialect::new(None).unwrap();
    assert_eq!(
        ai_dialect.http2_keep_alive(),
        Some((
            OUTBOUND_H2_KEEPALIVE_INTERVAL,
            OUTBOUND_H2_KEEPALIVE_TIMEOUT
        ))
    );
    assert_eq!(OUTBOUND_H2_KEEPALIVE_INTERVAL, Duration::from_secs(15));
    assert_eq!(OUTBOUND_H2_KEEPALIVE_TIMEOUT, Duration::from_secs(10));

    let raw_sig = STANDARD.encode(b"upstream-gemini-sig");
    let expected_wrapped =
        encode_aistudio_thought_signature(AISTUDIO_THOUGHT_SIGNATURE_PREFIX, &raw_sig).unwrap();

    let seen_requests = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
    let seen_clone = Arc::clone(&seen_requests);
    let raw_sig_resp = raw_sig.clone();

    let router = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move |OriginalUri(uri): OriginalUri, body: Bytes| {
            let seen = Arc::clone(&seen_clone);
            let raw_sig_resp = raw_sig_resp.clone();
            async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
                seen.lock().await.push((uri.to_string(), parsed));
                if uri.to_string().contains("streamGenerateContent") {
                    // Non-SSE JSON array response (:streamGenerateContent without alt=sse)
                    let array_resp = serde_json::json!([
                        {"candidates":[{"content":{"parts":[{"text":"part1"}]}}]},
                        {"candidates":[{"content":{"parts":[{"text":"","thought":true,"thoughtSignature":raw_sig_resp}]}}]}
                    ]);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        array_resp.to_string(),
                    )
                } else {
                    let unary_resp = serde_json::json!({
                        "candidates":[{"content":{"parts":[{"functionCall":{"name":"tool"},"thoughtSignature":raw_sig_resp}]}}]
                    });
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        unary_resp.to_string(),
                    )
                }
            }
        }),
    );
    let server = spawn_mock_server(router).await;
    let provider = provider_for(&server.base_url, Some("AIzaSyRoundTrip12345"), None);

    // 1. ~exhigh on gemini-4-carbon clamps to HIGH & wraps JSON array thoughtSignature
    let resp1 = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini--gemini-4-carbon~exhigh:streamGenerateContent"
                .to_string(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("carbon array response ok");
    let body1: serde_json::Value = serde_json::from_slice(&collect_stream(resp1).await).unwrap();
    assert_eq!(
        body1[1]["candidates"][0]["content"]["parts"][0]["thoughtSignature"],
        expected_wrapped
    );

    // 2. ~exhigh on gemini-4-hydrogen emits XHIGH & unwraps Turn 1 agyc:aistudio:v1: back to raw_sig
    let turn2_body = serde_json::json!({
        "contents": [
            {"role":"user","parts":[{"text":"hi"}]},
            {"role":"model","parts":[{"text":"","thought":true,"thoughtSignature":expected_wrapped}]},
            {"role":"user","parts":[{"text":"next"}]}
        ]
    });
    let resp2 = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gemini--gemini-4-hydrogen~exhigh:generateContent"
                .to_string(),
            body: Bytes::from(turn2_body.to_string()),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("hydrogen unary response ok");
    let body2: serde_json::Value = serde_json::from_slice(&collect_stream(resp2).await).unwrap();
    assert_eq!(
        body2["candidates"][0]["content"]["parts"][0]["thoughtSignature"],
        expected_wrapped
    );

    {
        let captured = seen_requests.lock().await;
        assert_eq!(captured.len(), 2);
        assert_eq!(
            captured[0].1["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        assert_eq!(
            captured[1].1["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "XHIGH"
        );
        assert_eq!(
            captured[1].1["contents"][1]["parts"][0]["thoughtSignature"],
            raw_sig
        );
    }

    // 3. Verify custom GeminiDialect works via GeminiAdapter::with_dialect
    #[derive(Clone, Debug)]
    struct TestCustomDialect;
    impl GeminiDialect for TestCustomDialect {
        type AuthContext = ();
        fn provider_name(&self) -> &'static str {
            "custom-gemini"
        }
        fn provider_display_name(&self) -> &'static str {
            "Custom Gemini"
        }
        fn supports_xhigh_thinking(&self, _upstream_model: &str) -> bool {
            false
        }
        fn resolve_model(&self, slug_or_model: &str) -> Result<ResolvedGeminiModel, ProviderError> {
            Ok(ResolvedGeminiModel {
                upstream_model: slug_or_model.to_string(),
                canonical_model: slug_or_model.to_string(),
                effort_override: None,
            })
        }
        fn prepare_auth<'a>(
            &'a self,
            _api_key_override: Option<&'a str>,
        ) -> crate::BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>>
        {
            Box::pin(async {
                Ok(PreparedRequestAuth {
                    headers: vec![(
                        GEMINI_API_KEY_HEADER,
                        HeaderValue::from_static("custom-dialect-key"),
                    )],
                    context: (),
                })
            })
        }
    }

    let custom_adapter = GeminiAdapter::with_dialect(
        &server.base_url,
        TestCustomDialect,
        Duration::from_secs(30),
        Arc::new(WakeDetector::new()),
    )
    .expect("construct custom GeminiAdapter");
    assert_eq!(custom_adapter.name(), "custom-gemini");
    assert_eq!(
        custom_adapter.dialect().provider_display_name(),
        "Custom Gemini"
    );
    let custom_resp = custom_adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/custom-model:generateContent".to_string(),
            body: Bytes::from_static(br#"{"contents":[]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("custom dialect forward ok");
    assert_eq!(custom_resp.status, 200);
}

// 25. Regression: gemini-4-helium supports XHIGH thinking per live Gemini 4 lab finding
#[test]
fn supports_xhigh_thinking_allows_gemini_4_helium_and_request_preserves_xhigh() {
    use companion_core::RoutingEffort;

    let dialect = AiStudioDialect::new(None).unwrap();
    for model in [
        "gemini-4-helium",
        "models/gemini-4-helium",
        "gemini-4-helium-preview",
        "gemini-4-helium.1",
    ] {
        assert!(
            supports_xhigh_thinking(model) && dialect.supports_xhigh_thinking(model),
            "expected supports_xhigh_thinking=true for {model}"
        );
    }

    let resolved = dialect
        .resolve_model("gemini--gemini-4-helium~exhigh")
        .expect("resolve gemini-4-helium~exhigh");
    let out = request::normalize_gemini_request_body(
        br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
        &resolved,
        AISTUDIO_THOUGHT_SIGNATURE_PREFIX,
        dialect.supports_xhigh_thinking(&resolved.upstream_model),
        true,
    )
    .expect("normalize gemini-4-helium request");
    let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(resolved.effort_override, Some(RoutingEffort::XHigh));
    assert_eq!(
        parsed["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "XHIGH"
    );
}
