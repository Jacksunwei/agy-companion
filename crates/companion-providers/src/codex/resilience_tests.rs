use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use companion_core::{
    AUTH_SCHEMA_VERSION, AuthStore, CodexAuthMode, CodexCredentials, DEFAULT_CODEX_MODEL,
    MemoryAuthStore, SecretString,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::auth::{CodexAuth, CodexAuthManager, CodexAuthOptions};
use super::provider::CodexProvider;
use super::translate::{CodexSseTranslator, UnaryGeminiAggregator, sanitize_codex_error_json};
use crate::{BoxFuture, ForwardRequest, ProviderAdapter, ProviderError};

async fn collect_stream(mut stream: crate::ByteStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        out.extend_from_slice(&item.expect("stream chunk"));
    }
    out
}

struct StaticCodexAuth {
    creds: CodexCredentials,
}

impl StaticCodexAuth {
    fn new(token: &str) -> Self {
        Self {
            creds: CodexCredentials {
                schema_version: AUTH_SCHEMA_VERSION,
                auth_mode: CodexAuthMode::ChatGptOAuth,
                access_token: SecretString::new(token.to_string()),
                refresh_token: SecretString::new("refresh-secret-never-log".to_string()),
                id_token: None,
                account_id: "acct_test_12345".to_string(),
                expires_at_ms: u64::MAX,
                plan_type: Some("pro".to_string()),
                email_hint: None,
                last_refresh_utc: "2026-12-05T00:00:00Z".to_string(),
                quota_binding: None,
            },
        }
    }
}

impl CodexAuth for StaticCodexAuth {
    fn valid_credentials(
        &self,
        _force_refresh: bool,
    ) -> BoxFuture<'_, Result<CodexCredentials, ProviderError>> {
        let creds = self.creds.clone();
        Box::pin(async move { Ok(creds) })
    }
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

#[test]
fn sanitize_codex_error_json_normalizes_5xx_and_unary_fallback_to_503() {
    let cases = [
        (500, 503, "UNAVAILABLE"),
        (501, 501, "UNIMPLEMENTED"),
        (502, 503, "UNAVAILABLE"),
        (503, 503, "UNAVAILABLE"),
        (504, 504, "DEADLINE_EXCEEDED"),
        (505, 503, "UNAVAILABLE"),
        (599, 503, "UNAVAILABLE"),
        (408, 408, "DEADLINE_EXCEEDED"),
        (302, 503, "UNAVAILABLE"),
    ];

    for (upstream_status, expected_status, expected_rpc) in cases {
        let (mapped, body) = sanitize_codex_error_json(upstream_status, b"upstream secret body");
        assert_eq!(
            mapped, expected_status,
            "upstream status {upstream_status} mapped status"
        );
        assert_eq!(body["error"]["code"], expected_status);
        assert_eq!(body["error"]["status"], expected_rpc);
        assert!(!body.to_string().contains("upstream secret body"));
    }

    let mut agg = UnaryGeminiAggregator::new();
    agg.push_chunk(json!({"error": {"message": "synthetic error without code"}}))
        .expect("push error chunk");
    let (status, _) = agg.finish().expect("finish");
    assert_eq!(status, 503);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_forward_gemini_normalizes_5xx_and_attaches_bounded_retry_info() {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");

    let router = Router::new().route(
        "/responses",
        post(|body: Bytes| async move {
            let parsed: Value = serde_json::from_slice(&body).unwrap_or_default();
            let prompt = parsed["input"][0]["content"][0]["text"]
                .as_str()
                .unwrap_or("");
            let (status, retry_after): (StatusCode, Option<HeaderValue>) = match prompt {
                "500" => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Some(HeaderValue::from_static("15")),
                ),
                "501" => (
                    StatusCode::NOT_IMPLEMENTED,
                    Some(HeaderValue::from_static("15")),
                ),
                "502" => (StatusCode::BAD_GATEWAY, None),
                "504" => (StatusCode::GATEWAY_TIMEOUT, None),
                "429-bounded" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Some(HeaderValue::from_static("45")),
                ),
                "503-max" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some(HeaderValue::from_static("120")),
                ),
                "429-too-large" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Some(HeaderValue::from_static("240")),
                ),
                "503-bad-header" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some(HeaderValue::from_bytes(b"20\tbad").expect("tab header")),
                ),
                _ => (StatusCode::BAD_REQUEST, None),
            };
            let mut builder = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(ra) = retry_after {
                builder = builder.header(header::RETRY_AFTER, ra);
            }
            builder
                .body(Body::from(r#"{"error":{"message":"codex-secret-body"}}"#))
                .expect("response")
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let auth = Arc::new(StaticCodexAuth::new("codex-test-access-token"));
    let provider = CodexProvider::new(format!("http://{addr}"), auth, 10).expect("provider");

    let send = |prompt: &str| {
        let provider = provider.clone();
        let prompt = prompt.to_string();
        async move {
            let resp = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: format!("/v1beta/models/{DEFAULT_CODEX_MODEL}:generateContent"),
                    body: Bytes::from(
                        json!({"contents": [{"role": "user", "parts": [{"text": prompt}]}]})
                            .to_string(),
                    ),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect("forward response");
            let status = resp.status;
            let retry_after = resp.retry_after.clone();
            let raw = collect_stream(resp.stream).await;
            let body: Value = serde_json::from_slice(&raw).expect("json error body");
            (status, retry_after, body)
        }
    };

    // 500 -> 503 UNAVAILABLE with Retry-After + RetryInfo
    let (status, ra, body) = send("500").await;
    assert_eq!(status, 503);
    assert_eq!(ra.as_deref(), Some("15"));
    assert_eq!(body["error"]["code"], 503);
    assert_eq!(body["error"]["status"], "UNAVAILABLE");
    assert_eq!(
        body["error"]["details"],
        json!([{
            "@type": "type.googleapis.com/google.rpc.RetryInfo",
            "retryDelay": "15s",
        }])
    );

    // 502 -> 503 UNAVAILABLE
    let (status, ra, body) = send("502").await;
    assert_eq!(status, 503);
    assert_eq!(ra, None);
    assert_eq!(body["error"]["code"], 503);
    assert_eq!(body["error"]["status"], "UNAVAILABLE");

    // 501 -> 501 UNIMPLEMENTED (no RetryInfo, no Retry-After)
    let (status, ra, body) = send("501").await;
    assert_eq!(status, 501);
    assert_eq!(ra, None);
    assert_eq!(body["error"]["code"], 501);
    assert_eq!(body["error"]["status"], "UNIMPLEMENTED");
    assert!(body["error"].get("details").is_none());

    // 504 -> 504 DEADLINE_EXCEEDED
    let (status, ra, body) = send("504").await;
    assert_eq!(status, 504);
    assert_eq!(ra, None);
    assert_eq!(body["error"]["code"], 504);
    assert_eq!(body["error"]["status"], "DEADLINE_EXCEEDED");

    // 429 with Retry-After: 45 -> RetryInfo 45s
    let (status, ra, body) = send("429-bounded").await;
    assert_eq!(status, 429);
    assert_eq!(ra.as_deref(), Some("45"));
    assert_eq!(body["error"]["details"][0]["retryDelay"], json!("45s"));

    // 503 with Retry-After: 120 -> RetryInfo 120s
    let (status, ra, body) = send("503-max").await;
    assert_eq!(status, 503);
    assert_eq!(ra.as_deref(), Some("120"));
    assert_eq!(body["error"]["details"][0]["retryDelay"], json!("120s"));

    // 429 with Retry-After: 240 (> 120s) -> header preserved, RetryInfo omitted
    let (status, ra, body) = send("429-too-large").await;
    assert_eq!(status, 429);
    assert_eq!(ra.as_deref(), Some("240"));
    assert!(body["error"].get("details").is_none());

    // 503 with control char in Retry-After -> rejected/stripped
    let (status, ra, body) = send("503-bad-header").await;
    assert_eq!(status, 503);
    assert_eq!(ra, None);
    assert!(body["error"].get("details").is_none());

    server.abort();
}

#[test]
fn codex_preheader_connect_error_emits_single_redacted_warn() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let sub = CapturingWarnSubscriber::default();
    let captured = Arc::clone(&sub.events);
    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    let secret_tok = "codex-access-secret-never-log";
    let auth = Arc::new(StaticCodexAuth::new(secret_tok));

    tracing::subscriber::with_default(sub, || {
        rt.block_on(async {
            let (fail_base_url, accepted, fail_server) =
                crate::spawn_instant_connect_fail_https_server().await;
            let provider = CodexProvider::new(fail_base_url, auth, 5)
                .expect("provider")
                .with_connect_retry_delay(Duration::from_millis(15));

            let err = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: format!("/v1beta/models/{DEFAULT_CODEX_MODEL}:generateContent"),
                    body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect_err("instant-fail TLS server must fail");
            assert!(matches!(err, ProviderError::Upstream(_)));
            assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 2);
            fail_server.abort();
        });
    });

    let logged = captured.lock().unwrap();
    assert_eq!(logged.len(), 1, "expected exactly 1 warn, got: {logged:?}");
    let line = &logged[0];
    assert!(line.contains("provider=openai-codex"), "line: {line}");
    assert!(
        line.contains(&format!("model={DEFAULT_CODEX_MODEL}")),
        "line: {line}"
    );
    assert!(
        line.contains("error_kind=tls") || line.contains("error_kind=connect"),
        "line: {line}"
    );
    assert!(line.contains("elapsed_ms="), "line: {line}");
    assert!(line.contains("retried=true"), "line: {line}");
    assert!(line.contains("wake_epoch=0"), "line: {line}");
    assert!(!line.contains(secret_tok), "secret leaked: {line}");
    assert!(!line.contains("/responses"), "URL leaked: {line}");
}

#[test]
fn codex_refresh_body_read_transport_error_maps_to_upstream_with_redacted_warn() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let sub = CapturingWarnSubscriber::default();
    let captured = Arc::clone(&sub.events);
    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    let secret_refresh = "refresh-token-top-secret-9999";

    tracing::subscriber::with_default(sub, || {
        rt.block_on(async {
            let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .await
                .expect("bind raw tcp");
            let addr = listener.local_addr().expect("addr");
            let server = tokio::spawn(async move {
                if let Ok((mut socket, _)) = listener.accept().await {
                    let mut req_buf = [0u8; 2048];
                    let _ = socket.read(&mut req_buf).await;
                    // Send HTTP 200 claiming 4096 bytes then drop the TCP socket mid-body.
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n{\"access_token\":\"part",
                        )
                        .await;
                    let _ = socket.shutdown().await;
                }
            });

            let store = Arc::new(MemoryAuthStore::default());
            store
                .save_codex(&CodexCredentials {
                    schema_version: AUTH_SCHEMA_VERSION,
                    auth_mode: CodexAuthMode::ChatGptOAuth,
                    access_token: SecretString::new("expired-access-token".to_string()),
                    refresh_token: SecretString::new(secret_refresh.to_string()),
                    id_token: None,
                    account_id: "acct_refresh_test".to_string(),
                    expires_at_ms: 1,
                    plan_type: Some("pro".to_string()),
                    email_hint: None,
                    last_refresh_utc: "2026-12-05T00:00:00Z".to_string(),
                    quota_binding: None,
                })
                .expect("seed creds");

            let mgr = CodexAuthManager::with_options(
                store,
                CodexAuthOptions {
                    oauth_issuer: format!("http://{addr}"),
                    request_timeout: Duration::from_secs(5),
                    ..Default::default()
                },
            )
            .expect("auth manager");

            let err = mgr
                .valid_credentials(true)
                .await
                .expect_err("truncated body must fail");
            assert!(
                matches!(err, ProviderError::Upstream(_)),
                "body read transport error during refresh must map to ProviderError::Upstream, got: {err:?}"
            );

            server.abort();
        });
    });

    let logged = captured.lock().unwrap();
    assert_eq!(logged.len(), 1, "expected exactly 1 warn, got: {logged:?}");
    let line = &logged[0];
    assert!(line.contains("provider=openai-codex"), "line: {line}");
    assert!(line.contains("model=oauth-refresh"), "line: {line}");
    assert!(line.contains("error_kind=transport"), "line: {line}");
    assert!(line.contains("elapsed_ms="), "line: {line}");
    assert!(line.contains("retried=false"), "line: {line}");
    assert!(line.contains("wake_epoch=0"), "line: {line}");
    assert!(
        !line.contains(secret_refresh),
        "refresh token leaked: {line}"
    );
    assert!(!line.contains("/oauth/token"), "URL leaked: {line}");
}

async fn collect_stream_items(
    mut stream: crate::ByteStream,
) -> (Vec<String>, Option<ProviderError>) {
    let mut frames = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(bytes) => frames.push(String::from_utf8_lossy(&bytes).into_owned()),
            Err(err) => return (frames, Some(err)),
        }
    }
    (frames, None)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_streaming_aborts_on_premature_eof_done_without_completed_and_error_events() {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");

    let router = Router::new().route(
        "/responses",
        post(|body: Bytes| async move {
            let parsed: Value = serde_json::from_slice(&body).unwrap_or_default();
            let mode = parsed["input"][0]["content"][0]["text"]
                .as_str()
                .unwrap_or("");
            let sse_body: &'static str = match mode {
                "premature-eof" => {
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n"
                }
                "done-without-completed" => concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
                    "data: [DONE]\n\n"
                ),
                "response-failed" => concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"upstream boom\"}}}\n\n"
                ),
                "error-event" => {
                    "data: {\"type\":\"error\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"quota boom\"}}\n\n"
                }
                "trailing-failed-eof" => {
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\"}}}"
                }
                "completed" => concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ok\"}}\n\n"
                ),
                "incomplete" => concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"cut\"}\n\n",
                    "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_inc\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"}}}\n\n"
                ),
                _ => "",
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse_body))
                .expect("sse response")
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let auth = Arc::new(StaticCodexAuth::new("codex-stream-test-token"));
    let provider = CodexProvider::new(format!("http://{addr}"), auth, 10).expect("provider");

    let send_stream = |mode: &str| {
        let provider = provider.clone();
        let mode = mode.to_string();
        async move {
            let resp = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: format!(
                        "/v1beta/models/{DEFAULT_CODEX_MODEL}:streamGenerateContent?alt=sse"
                    ),
                    body: Bytes::from(
                        json!({"contents": [{"role": "user", "parts": [{"text": mode}]}]})
                            .to_string(),
                    ),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect("stream forward response");
            assert_eq!(resp.status, 200);
            collect_stream_items(resp.stream).await
        }
    };

    // 1. Premature EOF without response.completed -> Err(ProviderError::Upstream)
    let (frames, err) = send_stream("premature-eof").await;
    assert!(
        matches!(err, Some(ProviderError::Upstream(_))),
        "premature EOF must abort stream with Upstream error, got: {err:?}"
    );
    assert!(
        frames.iter().all(|f| !f.contains("\"error\"")),
        "must not emit JSON error frame on premature EOF: {frames:?}"
    );

    // 2. [DONE] without response.completed -> still Err(ProviderError::Upstream)
    let (frames, err) = send_stream("done-without-completed").await;
    assert!(
        matches!(err, Some(ProviderError::Upstream(_))),
        "[DONE] without response.completed must abort stream, got: {err:?}"
    );
    assert!(frames.iter().all(|f| !f.contains("\"error\"")));

    // 3. response.failed -> Err(ProviderError::Upstream) with ZERO "error" SSE JSON frame
    let (frames, err) = send_stream("response-failed").await;
    assert!(
        matches!(err, Some(ProviderError::Upstream(_))),
        "response.failed must abort stream, got: {err:?}"
    );
    assert!(
        frames.iter().all(|f| !f.contains("\"error\"")),
        "response.failed must not emit an error SSE JSON frame: {frames:?}"
    );

    // 4. error event -> Err(ProviderError::Upstream) with ZERO "error" SSE JSON frame
    let (frames, err) = send_stream("error-event").await;
    assert!(
        matches!(err, Some(ProviderError::Upstream(_))),
        "error event must abort stream, got: {err:?}"
    );
    assert!(
        frames.is_empty(),
        "error event must emit zero frames before aborting: {frames:?}"
    );

    // 5. Unterminated trailing response.failed line at EOF -> Err(ProviderError::Upstream), zero error frame
    let (frames, err) = send_stream("trailing-failed-eof").await;
    assert!(
        matches!(err, Some(ProviderError::Upstream(_))),
        "trailing response.failed at EOF must abort stream, got: {err:?}"
    );
    assert!(
        frames.is_empty(),
        "trailing response.failed must emit zero frames: {frames:?}"
    );

    // 6. Normal response.completed -> Ok, no error
    let (frames, err) = send_stream("completed").await;
    assert!(err.is_none(), "completed stream must succeed, got: {err:?}");
    let joined = frames.join("");
    assert!(joined.contains("hello") && joined.contains("STOP"));

    // 7. Normal response.incomplete -> Ok, no error
    let (frames, err) = send_stream("incomplete").await;
    assert!(
        err.is_none(),
        "incomplete stream must succeed, got: {err:?}"
    );
    let joined = frames.join("");
    assert!(joined.contains("cut") && joined.contains("MAX_TOKENS"));

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_unary_preserves_response_failed_statuses_and_rejects_premature_eof() {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");

    let router = Router::new().route(
        "/responses",
        post(|body: Bytes| async move {
            let parsed: Value = serde_json::from_slice(&body).unwrap_or_default();
            let mode = parsed["input"][0]["content"][0]["text"]
                .as_str()
                .unwrap_or("");
            let sse_body: &'static str = match mode {
                "fail-400" => {
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"context_length_exceeded\"}}}\n\n"
                }
                "fail-401" => {
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"authentication_error\"}}}\n\n"
                }
                "fail-404" => {
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"model_not_found\"}}}\n\n"
                }
                "fail-429" => {
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\"}}}\n\n"
                }
                "fail-503" => {
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\"}}}\n\n"
                }
                "premature-eof" => {
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n"
                }
                "done-only" => concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
                    "data: [DONE]\n\n"
                ),
                _ => "",
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(sse_body))
                .expect("sse response")
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let auth = Arc::new(StaticCodexAuth::new("codex-unary-test-token"));
    let provider = CodexProvider::new(format!("http://{addr}"), auth, 10).expect("provider");

    let send_unary = |mode: &str| {
        let provider = provider.clone();
        let mode = mode.to_string();
        async move {
            provider
                .forward_gemini(ForwardRequest {
                    path_and_query: format!("/v1beta/models/{DEFAULT_CODEX_MODEL}:generateContent"),
                    body: Bytes::from(
                        json!({"contents": [{"role": "user", "parts": [{"text": mode}]}]})
                            .to_string(),
                    ),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
        }
    };

    for (mode, expected_status) in [
        ("fail-400", 400_u16),
        ("fail-401", 401_u16),
        ("fail-404", 404_u16),
        ("fail-429", 429_u16),
        ("fail-503", 503_u16),
    ] {
        let resp = send_unary(mode)
            .await
            .unwrap_or_else(|e| panic!("unary {mode} must return Ok(ForwardResponse), got {e:?}"));
        assert_eq!(resp.status, expected_status, "mode {mode}");
        let raw = collect_stream(resp.stream).await;
        let body: Value = serde_json::from_slice(&raw).expect("error json");
        assert_eq!(body["error"]["code"], expected_status, "mode {mode}");
    }

    // Premature EOF without response.completed or error frame -> Err(ProviderError::Upstream)
    for mode in ["premature-eof", "done-only"] {
        let err = send_unary(mode)
            .await
            .expect_err(&format!("unary {mode} must fail with Upstream error"));
        assert!(
            matches!(err, ProviderError::Upstream(_)),
            "unary {mode} expected Upstream error, got: {err:?}"
        );
    }

    // Direct check of UnaryGeminiAggregator::has_error_frame() + CodexSseTranslator::finish()
    let mut agg = UnaryGeminiAggregator::new();
    assert!(!agg.has_error_frame());
    let mut tr = CodexSseTranslator::new();
    let chunks = tr
        .push_chunk(
            b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\"}}}\n\n",
        )
        .expect("push failed event");
    for c in chunks {
        agg.push_chunk(c).expect("agg push");
    }
    assert!(agg.has_error_frame());
    assert!(tr.finish().is_ok());

    server.abort();
}

#[tokio::test]
async fn codex_health_check_does_not_sleep_or_retry_on_closed_port() {
    let (fail_base_url, accepted, fail_server) =
        crate::spawn_instant_connect_fail_https_server().await;
    let auth = Arc::new(StaticCodexAuth::new("codex-health-check-token"));
    // Keep production 750ms connect_retry_delay to verify health_check() bypasses Layer 3 retry.
    let provider = CodexProvider::new(fail_base_url, auth, 10).expect("provider");

    let started = std::time::Instant::now();
    let err = provider
        .health_check()
        .await
        .expect_err("instant-fail TLS server must fail health check");
    let elapsed = started.elapsed();

    assert!(matches!(err, ProviderError::Upstream(_)));
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "health_check must issue strictly 1 connect attempt"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "health_check must fail fast without 750ms connect-retry sleep, elapsed={elapsed:?}"
    );
    fail_server.abort();
}
