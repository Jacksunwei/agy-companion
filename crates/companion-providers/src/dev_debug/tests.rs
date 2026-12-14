use companion_core::dev_debug::CapturedBodyFormat;
use futures_util::StreamExt;
use http::HeaderValue;

use super::*;

#[tokio::test]
async fn helpers_are_no_op_when_task_local_unset() {
    assert!(!is_recording());
    assert!(current_recorder().is_none());
    record_upstream_request(
        "gemini",
        "POST",
        "https://example.com/v1beta?key=secret",
        [(
            "x-goog-api-key",
            concat!("AIza", "12345678901234567890123456789012345"),
        )],
        b"{}",
        Some("application/json"),
    );
    record_upstream_response(200, [("content-type", "application/json")], b"{}", None);
    record_upstream_error("Bearer token_123456789012345678");

    let headers = HeaderMap::new();
    let input = futures_util::stream::iter(vec![
        Ok::<Bytes, ProviderError>(Bytes::from_static(b"hello ")),
        Ok(Bytes::from_static(b"world")),
    ]);
    let mut teed = tee_upstream_stream(200, &headers, input);
    let mut out = Vec::new();
    while let Some(chunk) = teed.next().await {
        out.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(out, b"hello world");
}

#[tokio::test]
async fn records_attempts_redacts_secrets_and_finalizes_on_drop() {
    let recorder = Arc::new(UpstreamDebugRecorder::new());
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        "x-sidecar-token",
        HeaderValue::from_static("top-secret-token"),
    );

    ACTIVE_DEBUG_RECORDER
        .scope(Arc::clone(&recorder), async move {
            record_upstream_request(
                "gemini",
                "POST",
                concat!(
                    "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse&key=",
                    "AIza",
                    "SySecretKey123456789012345678901234"
                ),
                [
                    (
                        "x-goog-api-key",
                        concat!("AIza", "SySecretKey123456789012345678901234"),
                    ),
                    ("authorization", "Bearer super_secret_bearer_token_1234"),
                ],
                br#"{"contents":[{"parts":[{"text":"hi"}]}]}"#,
                Some("application/json"),
            );

            let input = futures_util::stream::iter(vec![
                Ok::<Bytes, ProviderError>(Bytes::from_static(b"data: {\"ok\":1}\n\n")),
                Ok(Bytes::from_static(b"data: {\"ok\":2}\n\n")),
            ]);
            let mut teed = tee_upstream_stream(200, &headers, input);
            let first = teed.next().await.unwrap().unwrap();
            assert_eq!(first, Bytes::from_static(b"data: {\"ok\":1}\n\n"));
            // Drop before EOF to verify Drop finalization.
            drop(teed);
        })
        .await;

    let attempts = recorder.snapshot_attempts();
    assert_eq!(attempts.len(), 1);
    let attempt = &attempts[0];
    assert_eq!(attempt.attempt, 1);
    assert_eq!(attempt.provider, "gemini");
    assert!(attempt.request.url.contains("alt=sse"));
    assert!(attempt.request.url.contains("key=<redacted>"));
    assert!(!attempt.request.url.contains("AIzaSy"));
    assert_eq!(
        attempt
            .request
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        attempt
            .request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer <redacted>")
    );

    let resp = attempt.response.as_ref().expect("finalized response");
    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.headers.get("x-sidecar-token").map(String::as_str),
        Some("<redacted>")
    );
    let body = resp.body.as_ref().unwrap();
    assert_eq!(body.format, CapturedBodyFormat::Sse);
    assert!(!body.truncated);
    assert_eq!(body.events.as_ref().unwrap().len(), 1);
}

#[tokio::test]
async fn truncates_streaming_capture_at_limit_while_forwarding_all_bytes() {
    let recorder = Arc::new(UpstreamDebugRecorder::new());
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain"),
    );

    let chunk = Bytes::from(vec![b'a'; 1024 * 1024]);
    let chunks: Vec<Result<Bytes, ProviderError>> = (0..5).map(|_| Ok(chunk.clone())).collect();

    let forwarded = ACTIVE_DEBUG_RECORDER
        .scope(Arc::clone(&recorder), async move {
            record_upstream_request(
                "gemini",
                "POST",
                "https://example.com",
                Vec::<(&str, &str)>::new(),
                b"{}",
                Some("application/json"),
            );
            let mut teed = tee_upstream_stream(200, &headers, futures_util::stream::iter(chunks));
            let mut total = 0usize;
            while let Some(res) = teed.next().await {
                total += res.unwrap().len();
            }
            total
        })
        .await;

    assert_eq!(forwarded, 5 * 1024 * 1024);
    let attempts = recorder.snapshot_attempts();
    let body = attempts[0]
        .response
        .as_ref()
        .unwrap()
        .body
        .as_ref()
        .unwrap();
    assert!(body.truncated);
    assert_eq!(body.total_bytes, (5 * 1024 * 1024) as u64);
    assert_eq!(body.text.as_ref().unwrap().len(), MAX_DEBUG_CAPTURE_BYTES);
}

#[derive(Clone)]
struct TestMessagesDialect;

impl crate::anthropic_messages::AnthropicMessagesDialect for TestMessagesDialect {
    type AuthContext = ();

    fn provider_name(&self) -> &'static str {
        "anthropic-test"
    }

    fn provider_display_name(&self) -> &'static str {
        "Anthropic Test"
    }

    fn resolve_model(
        &self,
        url_model: &str,
    ) -> Result<crate::anthropic_messages::ResolvedMessagesModel, ProviderError> {
        Ok(crate::anthropic_messages::ResolvedMessagesModel {
            upstream_model: url_model.to_string(),
            canonical_model: url_model.to_string(),
            effort_override: None,
            caps: crate::anthropic_messages::AnthropicModelCapabilities::default(),
        })
    }

    fn prepare_auth<'a>(
        &'a self,
        _session_id: Option<&'a str>,
        force_refresh: bool,
    ) -> crate::BoxFuture<
        'a,
        Result<crate::responses::PreparedRequestAuth<Self::AuthContext>, ProviderError>,
    > {
        Box::pin(async move {
            let key = if force_refresh {
                "sk-ant-refreshed-secret-123456"
            } else {
                "sk-ant-initial-secret-123456"
            };
            let mut hv = HeaderValue::from_str(key).unwrap();
            hv.set_sensitive(true);
            Ok(crate::responses::PreparedRequestAuth {
                headers: vec![(http::header::HeaderName::from_static("x-api-key"), hv)],
                context: (),
            })
        })
    }

    fn supports_auth_refresh_retry(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn anthropic_messages_adapter_captures_stream_unary_non_2xx_and_401_retry() {
    use axum::Router;
    use axum::body::Body;
    use axum::routing::post;
    use companion_core::WakeDetector;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::net::TcpListener;

    use crate::anthropic_messages::AnthropicMessagesAdapter;
    use crate::{ForwardRequest, ProviderAdapter};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/messages",
        post(move |body: Bytes| {
            let hits = Arc::clone(&hits_clone);
            async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let model = parsed.get("model").and_then(|v| v.as_str()).unwrap_or("");
                let stream = parsed
                    .get("stream")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if model == "claude-401-retry" && hits.fetch_add(1, Ordering::SeqCst) == 0 {
                    return axum::response::Response::builder()
                        .status(http::StatusCode::UNAUTHORIZED)
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"error":{"type":"authentication_error","message":"expired"}}"#))
                        .unwrap();
                }
                if model == "claude-429" {
                    return axum::response::Response::builder()
                        .status(http::StatusCode::TOO_MANY_REQUESTS)
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#))
                        .unwrap();
                }
                if stream {
                    let sse = concat!(
                        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
                        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
                        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
                        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
                    );
                    axum::response::Response::builder()
                        .status(http::StatusCode::OK)
                        .header(http::header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                } else {
                    axum::response::Response::builder()
                        .status(http::StatusCode::OK)
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"id":"msg_u","type":"message","role":"assistant","content":[{"type":"text","text":"unary ok"}],"stop_reason":"end_turn","usage":{"input_tokens":4,"output_tokens":2}}"#))
                        .unwrap()
                }
            }
        }),
    );
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let adapter = AnthropicMessagesAdapter::new(
        &format!("http://{addr}"),
        TestMessagesDialect,
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();

    let gemini_body =
        Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#);

    // 1. Streaming SSE
    let rec_stream = Arc::new(UpstreamDebugRecorder::new());
    ACTIVE_DEBUG_RECORDER
        .scope(Arc::clone(&rec_stream), async {
            let mut resp = adapter
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/claude-sonnet:streamGenerateContent?alt=sse"
                        .to_string(),
                    body: gemini_body.clone(),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .unwrap();
            while let Some(chunk) = resp.stream.next().await {
                let _ = chunk.unwrap();
            }
        })
        .await;
    let stream_attempts = rec_stream.snapshot_attempts();
    assert_eq!(stream_attempts.len(), 1);
    assert_eq!(
        stream_attempts[0]
            .request
            .headers
            .get("x-api-key")
            .map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        stream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Sse
    );

    // 2. Unary 2xx + 401 refresh retry (2 attempts recorded)
    let rec_retry = Arc::new(UpstreamDebugRecorder::new());
    ACTIVE_DEBUG_RECORDER
        .scope(Arc::clone(&rec_retry), async {
            let mut resp = adapter
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/claude-401-retry:generateContent".to_string(),
                    body: gemini_body.clone(),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .unwrap();
            while let Some(chunk) = resp.stream.next().await {
                let _ = chunk.unwrap();
            }
        })
        .await;
    let retry_attempts = rec_retry.snapshot_attempts();
    assert_eq!(retry_attempts.len(), 2);
    assert_eq!(retry_attempts[0].response.as_ref().unwrap().status, 401);
    assert_eq!(retry_attempts[1].response.as_ref().unwrap().status, 200);
    assert_eq!(
        retry_attempts[1]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Json
    );

    // 3. Non-2xx 429
    let rec_err = Arc::new(UpstreamDebugRecorder::new());
    ACTIVE_DEBUG_RECORDER
        .scope(Arc::clone(&rec_err), async {
            let resp = adapter
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/claude-429:generateContent".to_string(),
                    body: gemini_body.clone(),
                    content_type: Some("application/json".to_string()),
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .unwrap();
            assert_eq!(resp.status, 429);
        })
        .await;
    let err_attempts = rec_err.snapshot_attempts();
    assert_eq!(err_attempts.len(), 1);
    assert_eq!(err_attempts[0].response.as_ref().unwrap().status, 429);

    server.abort();
}
