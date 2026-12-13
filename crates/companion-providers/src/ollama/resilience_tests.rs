use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use bytes::Bytes;
use companion_core::DEFAULT_OLLAMA_MODEL;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::{OllamaProvider, sanitize_ollama_error_json};
use crate::{ForwardRequest, ProviderAdapter, ProviderError};

async fn collect_stream(mut stream: crate::ByteStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        out.extend_from_slice(&item.expect("stream chunk"));
    }
    out
}

#[test]
fn sanitize_ollama_error_json_normalizes_5xx_and_timeout_statuses() {
    let cases = [
        (500, 503, "UNAVAILABLE"),
        (501, 501, "UNIMPLEMENTED"),
        (502, 502, "UNAVAILABLE"),
        (503, 503, "UNAVAILABLE"),
        (504, 504, "DEADLINE_EXCEEDED"),
        (505, 503, "UNAVAILABLE"),
        (599, 503, "UNAVAILABLE"),
        (408, 408, "DEADLINE_EXCEEDED"),
        (302, 502, "UNAVAILABLE"),
    ];
    for (upstream_status, expected_status, expected_rpc) in cases {
        let (mapped, body) = sanitize_ollama_error_json(upstream_status, b"raw upstream secret");
        assert_eq!(
            mapped, expected_status,
            "upstream status {upstream_status} mapped status"
        );
        assert_eq!(body["error"]["code"], expected_status);
        assert_eq!(body["error"]["status"], expected_rpc);
        assert!(!body.to_string().contains("raw upstream secret"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_forward_gemini_normalizes_500_501_504_and_attaches_bounded_retry_info() {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");

    let router = Router::new().route(
        "/api/chat",
        post(|body: Bytes| async move {
            let parsed: Value = serde_json::from_slice(&body).unwrap_or_default();
            let prompt = parsed["messages"][0]["content"].as_str().unwrap_or("");
            let (status, retry_after): (StatusCode, Option<HeaderValue>) = match prompt {
                "500" => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Some(HeaderValue::from_static("10")),
                ),
                "501" => (
                    StatusCode::NOT_IMPLEMENTED,
                    Some(HeaderValue::from_static("10")),
                ),
                "504" => (StatusCode::GATEWAY_TIMEOUT, None),
                "429-bounded" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Some(HeaderValue::from_static("30")),
                ),
                "503-max" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some(HeaderValue::from_static("120")),
                ),
                "429-too-large" => (
                    StatusCode::TOO_MANY_REQUESTS,
                    Some(HeaderValue::from_static("121")),
                ),
                "503-bad-header" => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some(HeaderValue::from_bytes(b"10\tbad").expect("tab header")),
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
                .body(Body::from(r#"{"error":"upstream-secret-body"}"#))
                .expect("response")
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let provider = OllamaProvider::new(
        format!("http://{addr}"),
        Some("test-ollama-api-key".to_string()),
        10,
    )
    .expect("provider");

    let send = |prompt: &str| {
        let provider = provider.clone();
        let prompt = prompt.to_string();
        async move {
            let resp = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: format!(
                        "/v1beta/models/{DEFAULT_OLLAMA_MODEL}:generateContent"
                    ),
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
    assert_eq!(ra.as_deref(), Some("10"));
    assert_eq!(body["error"]["code"], 503);
    assert_eq!(body["error"]["status"], "UNAVAILABLE");
    assert_eq!(
        body["error"]["details"],
        json!([{
            "@type": "type.googleapis.com/google.rpc.RetryInfo",
            "retryDelay": "10s",
        }])
    );

    // 501 -> 501 UNIMPLEMENTED (no RetryInfo, no Retry-After forwarded)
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

    // 429 with Retry-After: 30 -> RetryInfo 30s
    let (status, ra, body) = send("429-bounded").await;
    assert_eq!(status, 429);
    assert_eq!(ra.as_deref(), Some("30"));
    assert_eq!(body["error"]["details"][0]["retryDelay"], json!("30s"));

    // 503 with Retry-After: 120 (upper bound inclusive) -> RetryInfo 120s
    let (status, ra, body) = send("503-max").await;
    assert_eq!(status, 503);
    assert_eq!(ra.as_deref(), Some("120"));
    assert_eq!(body["error"]["details"][0]["retryDelay"], json!("120s"));

    // 429 with Retry-After: 121 (> 120s) -> header preserved, RetryInfo omitted
    let (status, ra, body) = send("429-too-large").await;
    assert_eq!(status, 429);
    assert_eq!(ra.as_deref(), Some("121"));
    assert!(body["error"].get("details").is_none());

    // 503 with control char in Retry-After -> rejected/stripped
    let (status, ra, body) = send("503-bad-header").await;
    assert_eq!(status, 503);
    assert_eq!(ra, None);
    assert!(body["error"].get("details").is_none());

    server.abort();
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
fn ollama_preheader_connect_error_emits_single_redacted_warn() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let sub = CapturingWarnSubscriber::default();
    let captured = Arc::clone(&sub.events);
    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    let secret_key = "ollama-secret-token-never-log";

    tracing::subscriber::with_default(sub, || {
        rt.block_on(async {
            let (fail_base_url, accepted, fail_server) =
                crate::spawn_instant_connect_fail_https_server().await;
            let provider = OllamaProvider::new(fail_base_url, Some(secret_key.to_string()), 5)
                .expect("provider")
                .with_connect_retry_delay(std::time::Duration::from_millis(15));

            let err = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: format!(
                        "/v1beta/models/{DEFAULT_OLLAMA_MODEL}:generateContent"
                    ),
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
    assert!(line.contains("provider=ollama"), "line: {line}");
    assert!(
        line.contains(&format!("model={DEFAULT_OLLAMA_MODEL}")),
        "line: {line}"
    );
    assert!(
        line.contains("error_kind=tls") || line.contains("error_kind=connect"),
        "line: {line}"
    );
    assert!(line.contains("elapsed_ms="), "line: {line}");
    assert!(line.contains("retried=true"), "line: {line}");
    assert!(line.contains("wake_epoch=0"), "line: {line}");
    assert!(!line.contains(secret_key), "secret leaked: {line}");
    assert!(!line.contains("/api/chat"), "URL leaked: {line}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_forward_gemini_handles_canonical_efforts_duplicate_models_cross_provider_and_legacy()
 {
    let seen_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_ref = Arc::clone(&seen_bodies);

    let router = Router::new().route(
        "/api/chat",
        post(move |body: Bytes| {
            let seen_ref = Arc::clone(&seen_ref);
            async move {
                let parsed: Value = serde_json::from_slice(&body).expect("valid json");
                let model = parsed["model"].as_str().unwrap_or("unknown").to_string();
                let stream = parsed["stream"].as_bool().unwrap_or(false);
                seen_ref.lock().unwrap().push(parsed);
                if stream {
                    let ndjson = format!(
                        "{{\"model\":\"{model}\",\"message\":{{\"role\":\"assistant\",\"content\":\"ok\"}},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":4,\"eval_count\":2}}\n"
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/x-ndjson")],
                        ndjson,
                    )
                        .into_response()
                } else {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({
                            "model": model,
                            "message": { "role": "assistant", "content": "ok" },
                            "done": true,
                            "done_reason": "stop",
                            "prompt_eval_count": 4,
                            "eval_count": 2
                        })
                        .to_string(),
                    )
                        .into_response()
                }
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    tokio::task::yield_now().await;

    let provider =
        OllamaProvider::new(format!("http://{addr}"), Some("ollama_probe_key".into()), 5)
            .expect("provider");

    let plain_body =
        Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#);
    let none_cfg_body = Bytes::from_static(
        br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"thinkingConfig":{"thinkingLevel":"NONE"}}}"#,
    );
    let high_cfg_body = Bytes::from_static(
        br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH"}}}"#,
    );

    let cases: &[(&str, &Bytes)] = &[
        (
            "/v1beta/models/models/ollama--gemma4~c31b~eon:streamGenerateContent?alt=sse",
            &plain_body,
        ),
        (
            "/v1beta/models/ollama--gemma4~c31b~eon:generateContent",
            &none_cfg_body,
        ),
        (
            "/v1beta/models/ollama--gemma4~c31b~eoff:generateContent",
            &high_cfg_body,
        ),
        (
            "/v1beta/models/ollama--gpt-6.2-sol:generateContent",
            &plain_body,
        ),
        (
            "/v1beta/models/models/gemma4:31b:streamGenerateContent?alt=sse",
            &high_cfg_body,
        ),
    ];

    for (path, body) in cases {
        let resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: (*path).to_string(),
                body: (*body).clone(),
                content_type: Some("application/json".to_string()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .unwrap_or_else(|e| panic!("forward failed for {path}: {e:?}"));
        assert_eq!(resp.status, 200, "path={path}");
        let _ = collect_stream(resp.stream).await;
    }

    let sent = seen_bodies.lock().unwrap();
    assert_eq!(sent.len(), 5);
    assert_eq!(sent[0]["model"], "gemma4:31b");
    assert_eq!(sent[0]["think"], json!(true));
    assert_eq!(sent[1]["model"], "gemma4:31b");
    assert_eq!(sent[1]["think"], json!(true));
    assert_eq!(sent[2]["model"], "gemma4:31b");
    assert_eq!(sent[2]["think"], json!(false));
    assert_eq!(sent[3]["model"], "gpt-6.2-sol");
    assert!(sent[3].get("think").is_none());
    assert_eq!(sent[4]["model"], "gemma4:31b");
    assert_eq!(sent[4]["think"], json!(true));
}
