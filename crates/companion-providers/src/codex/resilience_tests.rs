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
use super::translate::{UnaryGeminiAggregator, sanitize_codex_error_json};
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

    let closed_port = crate::alloc_test_loopback_port();
    let secret_tok = "codex-access-secret-never-log";
    let auth = Arc::new(StaticCodexAuth::new(secret_tok));
    let provider =
        CodexProvider::new(format!("http://127.0.0.1:{closed_port}"), auth, 5).expect("provider");

    tracing::subscriber::with_default(sub, || {
        rt.block_on(async {
            let err = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: format!("/v1beta/models/{DEFAULT_CODEX_MODEL}:generateContent"),
                    body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect_err("closed port must fail");
            assert!(matches!(err, ProviderError::Upstream(_)));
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
    assert!(line.contains("error_kind=connect"), "line: {line}");
    assert!(line.contains("elapsed_ms="), "line: {line}");
    assert!(line.contains("retried=false"), "line: {line}");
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
