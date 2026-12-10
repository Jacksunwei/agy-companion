use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use bytes::Bytes;
use companion_core::{
    AuthStore, CodexCredentials, CoreError, FileStamp, GeminiCredentials, OllamaCredentials,
    OpenCodeGoConfig, OpenCodeGoCredentials, WakeDetector,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::provider::{
    CATALOG_TTL, CatalogRefresh, CatalogRefreshState, OpenCodeGoProvider, begin_catalog_refresh,
    catalog_refresh_decision, commit_catalog_refresh, opencode_go_models_list,
    parse_gemini_opencode_go_path, parse_opencode_go_usage, session_header_value,
};
use crate::{ByteStream, ForwardRequest, ProviderAdapter, ProviderError};

/// Auth store that counts OpenCode Go key reads and exposes a controllable stamp.
#[derive(Default)]
struct CountingStore {
    loads: AtomicUsize,
    stamp: Mutex<Option<FileStamp>>,
    key: Mutex<Option<OpenCodeGoCredentials>>,
}

impl AuthStore for CountingStore {
    fn auth_dir(&self) -> Option<&std::path::Path> {
        None
    }
    fn load_gemini(&self) -> Result<Option<GeminiCredentials>, CoreError> {
        Ok(None)
    }
    fn save_gemini(&self, _: &GeminiCredentials) -> Result<(), CoreError> {
        Ok(())
    }
    fn clear_gemini(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn load_codex(&self) -> Result<Option<CodexCredentials>, CoreError> {
        Ok(None)
    }
    fn save_codex(&self, _: &CodexCredentials) -> Result<(), CoreError> {
        Ok(())
    }
    fn clear_codex(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn load_ollama(&self) -> Result<Option<OllamaCredentials>, CoreError> {
        Ok(None)
    }
    fn save_ollama(&self, _: &OllamaCredentials) -> Result<(), CoreError> {
        Ok(())
    }
    fn clear_ollama(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn load_openrouter(&self) -> Result<Option<companion_core::OpenRouterCredentials>, CoreError> {
        Ok(None)
    }
    fn save_openrouter(&self, _: &companion_core::OpenRouterCredentials) -> Result<(), CoreError> {
        Ok(())
    }
    fn clear_openrouter(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn load_opencode_go(&self) -> Result<Option<OpenCodeGoCredentials>, CoreError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(self.key.lock().unwrap().clone())
    }
    fn opencode_go_stamp(&self) -> Option<FileStamp> {
        self.stamp.lock().unwrap().clone()
    }
}

fn stamp(len: u64) -> FileStamp {
    FileStamp::Present {
        modified: None,
        len,
        #[cfg(unix)]
        dev: 0,
        #[cfg(unix)]
        ino: 0,
        #[cfg(unix)]
        ctime: 0,
        #[cfg(unix)]
        ctime_nsec: 0,
    }
}

#[tokio::test]
async fn caches_store_key_until_its_stamp_changes() {
    let store = Arc::new(CountingStore::default());
    *store.stamp.lock().unwrap() = Some(stamp(1));
    let provider = OpenCodeGoProvider::from_config_and_auth_store(
        &OpenCodeGoConfig::default(),
        Arc::clone(&store) as Arc<dyn AuthStore>,
        Arc::new(WakeDetector::new()),
    )
    .unwrap();

    assert!(!provider.is_authenticated().await);
    assert!(!provider.is_authenticated().await);
    assert_eq!(
        store.loads.load(Ordering::SeqCst),
        1,
        "unchanged stamp reuses cache"
    );

    *store.key.lock().unwrap() = Some(OpenCodeGoCredentials::parse("sk-new-key").unwrap());
    *store.stamp.lock().unwrap() = Some(stamp(2));
    assert!(provider.is_authenticated().await);
    assert_eq!(
        store.loads.load(Ordering::SeqCst),
        2,
        "changed stamp reloads"
    );
    assert_eq!(provider.bearer_header().await.unwrap(), "Bearer sk-new-key");
    assert_eq!(store.loads.load(Ordering::SeqCst), 2);

    // Stores without change detection are read on every lookup.
    *store.stamp.lock().unwrap() = None;
    assert!(provider.is_authenticated().await);
    assert!(provider.is_authenticated().await);
    assert_eq!(store.loads.load(Ordering::SeqCst), 4);
}

#[test]
fn parses_namespaced_gemini_paths() {
    let (picker, upstream, streaming) =
        parse_gemini_opencode_go_path("/v1beta/models/ocgo-glm-5.4:streamGenerateContent?alt=sse")
            .unwrap();
    assert_eq!(picker, "ocgo-glm-5.4");
    assert_eq!(upstream, "glm-5.4");
    assert!(streaming);
    assert!(
        !parse_gemini_opencode_go_path("/v1beta/models/ocgo-kimi-k3:generateContent")
            .unwrap()
            .2
    );
    assert_eq!(
        parse_gemini_opencode_go_path(
            "/v1beta/models/models/ocgo-glm-5.4:streamGenerateContent?alt=sse"
        )
        .unwrap(),
        ("ocgo-glm-5.4".to_string(), "glm-5.4".to_string(), true)
    );
    assert!(parse_gemini_opencode_go_path("/v1beta/models/glm-5.4:generateContent").is_err());
    assert!(parse_gemini_opencode_go_path("/v1beta/models/ocgo-glm-5.4:countTokens").is_err());
}

#[test]
fn builds_endpoints_and_rejects_insecure_base_urls() {
    let cfg = OpenCodeGoConfig::default();
    let p = OpenCodeGoProvider::from_config_with_credentials(&cfg, None, Duration::from_secs(5))
        .unwrap();
    assert_eq!(
        p.chat.completions_url().as_str(),
        "https://opencode.ai/inference/go/openai/v1/chat/completions"
    );
    assert_eq!(
        p.responses.responses_url().as_str(),
        "https://opencode.ai/inference/go/openai/v1/responses"
    );
    assert_eq!(
        p.usage_url.as_str(),
        "https://opencode.ai/inference/go/v1/usage"
    );
    // Endpoint suffixes on base_url are stripped once for both adapters and helper endpoints.
    for suffixed in [
        "https://opencode.ai/inference/go/openai/v1/responses/",
        "https://opencode.ai/inference/go/openai/v1/chat/completions",
    ] {
        let p_suffixed = OpenCodeGoProvider::from_config_with_credentials(
            &OpenCodeGoConfig {
                base_url: suffixed.into(),
                ..cfg.clone()
            },
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            p_suffixed.chat.completions_url().as_str(),
            "https://opencode.ai/inference/go/openai/v1/chat/completions"
        );
        assert_eq!(
            p_suffixed.responses.responses_url().as_str(),
            "https://opencode.ai/inference/go/openai/v1/responses"
        );
        assert_eq!(
            p_suffixed.usage_url.as_str(),
            "https://opencode.ai/inference/go/v1/usage"
        );
    }
    // Static credentials resolve without touching a runtime.
    assert_eq!(
        futures_util::FutureExt::now_or_never(p.is_authenticated()),
        Some(false)
    );
    let bad = OpenCodeGoConfig {
        base_url: "http://example.com/go".into(),
        ..cfg
    };
    assert!(
        OpenCodeGoProvider::from_config_with_credentials(&bad, None, Duration::from_secs(5))
            .is_err()
    );
}

#[test]
fn session_header_uses_safe_conversation_ids_only() {
    assert_eq!(
        session_header_value(Some("conv-123_ab")).to_str().unwrap(),
        "conv-123_ab"
    );
    assert!(
        session_header_value(Some("bad id\n"))
            .to_str()
            .unwrap()
            .starts_with("agyc-")
    );
    assert!(
        session_header_value(None)
            .to_str()
            .unwrap()
            .starts_with("agyc-")
    );
}

#[test]
fn parses_usage_windows() {
    let body = br#"{"usage":{"rolling":{"status":"ok","percent":30,"resetsAt":"2026-11-21T15:00:00.000Z"},"weekly":{"status":"rate-limited","percent":100.4},"monthly":{"status":"ok","percent":12}}}"#;
    let usage = parse_opencode_go_usage(body).unwrap();
    assert_eq!(usage.rolling.as_ref().unwrap().percent, 30);
    assert_eq!(
        usage.rolling.unwrap().resets_at.as_deref(),
        Some("2026-11-21T15:00:00.000Z")
    );
    assert_eq!(usage.weekly.as_ref().unwrap().percent, 100);
    assert_eq!(usage.weekly.unwrap().status, "rate-limited");
    assert_eq!(usage.monthly.unwrap().percent, 12);
    assert!(parse_opencode_go_usage(b"nope").is_err());
}

#[test]
fn model_list_is_namespaced() {
    let list = opencode_go_models_list(&["glm-5.4".to_string()]);
    assert_eq!(list.models.len(), 1);
    assert_eq!(list.models[0].name, "models/ocgo-glm-5.4");
    assert_eq!(
        list.models[0].display_name.as_deref(),
        Some("GLM-5.4 (OpenCode Go)")
    );
}

type Seen = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

async fn spawn_mock(seen: Seen) -> String {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_responses = Arc::clone(&seen);
    let router = Router::new()
        .route(
            "/go/openai/v1/responses",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let seen = Arc::clone(&seen_responses);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    let stream = parsed["stream"].as_bool().unwrap_or(false);
                    seen.lock().unwrap().push((headers, parsed));
                    if stream {
                        let sse = concat!(
                            "event: response.reasoning_text.delta\n",
                            "data: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"thinking\"}\n\n",
                            "event: response.output_text.delta\n",
                            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Muse says hi\"}\n\n",
                            "event: response.completed\n",
                            "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"muse-spark-1.3\",\"usage\":{\"input_tokens\":4,\"output_tokens\":3}}}\n\n"
                        );
                        Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap()
                    } else {
                        let unary = json!({
                            "id": "resp_1",
                            "status": "completed",
                            "output": [
                                {
                                    "type": "function_call",
                                    "call_id": "c1",
                                    "name": "call_mcp_tool",
                                    "arguments": "{\"Arguments\":\"{\\\"k\\\":1}\"}"
                                }
                            ],
                            "usage": { "input_tokens": 5, "output_tokens": 2 }
                        });
                        Response::builder()
                            .header("content-type", "application/json")
                            .body(Body::from(serde_json::to_vec(&unary).unwrap()))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/go/openai/v1/chat/completions",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let seen = Arc::clone(&seen);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    let stream = parsed["stream"].as_bool().unwrap_or(false);
                    seen.lock().unwrap().push((headers, parsed));
                    if stream {
                        let sse = concat!(
                            "data: {\"model\":\"glm-5.4\",\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":1}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap()
                    } else {
                        Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .header("content-type", "application/json")
                            .body(Body::from(r#"{"type":"error","error":{"type":"EntitlementError","message":"OpenCode Go subscription required."}}"#))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/go/v1/models",
            get(|headers: HeaderMap| async move {
                assert!(
                    headers.get("authorization").is_none(),
                    "catalog fetch must not send the API key"
                );
                r#"{"object":"list","data":[
                    {"id":"grok-4.7","name":"Grok 4.7","type":"chat",
                     "capabilities":{"reasoning":{"supported":true,"effort":["low","high"]}},
                     "api":{"responses":{}},"recommended_api":"responses"},
                    {"id":"qwen3-embedding-8b","type":"embedding","api":{"embeddings":{}}}
                ]}"#
            }),
        )
        .route(
            "/go/v1/usage",
            get(|| async {
                r#"{"usage":{"rolling":{"status":"ok","percent":7,"resetsAt":"2026-12-07T15:00:00.000Z"}}}"#
            }),
        );
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}/go")
}

fn provider(base_url: String) -> OpenCodeGoProvider {
    let cfg = OpenCodeGoConfig {
        base_url,
        ..OpenCodeGoConfig::default()
    };
    OpenCodeGoProvider::from_config_with_credentials(
        &cfg,
        Some(OpenCodeGoCredentials::parse("sk-test-opencode").unwrap()),
        Duration::from_secs(10),
    )
    .unwrap()
}

#[test]
fn catalog_refresh_bootstraps_per_base_url_then_refreshes_in_background() {
    let now = Instant::now();
    let base = "https://opencode.ai/inference/go";
    let mut state = CatalogRefreshState::new();
    assert_eq!(
        catalog_refresh_decision(&state, base, now),
        CatalogRefresh::Bootstrap
    );

    state.base_url = Some(base.to_string());
    state.next_due = Some(now + CATALOG_TTL);
    assert_eq!(
        catalog_refresh_decision(&state, base, now),
        CatalogRefresh::Skip
    );
    assert_eq!(
        catalog_refresh_decision(&state, base, now + CATALOG_TTL),
        CatalogRefresh::Background,
        "stale catalog is refreshed without blocking"
    );
    assert_eq!(
        catalog_refresh_decision(&state, "http://127.0.0.1:9/go", now),
        CatalogRefresh::Bootstrap,
        "a new base URL never reuses the old host's catalog"
    );

    state.in_flight = true;
    assert_eq!(
        catalog_refresh_decision(&state, base, now + CATALOG_TTL),
        CatalogRefresh::Skip,
        "one fetch at a time for the same host"
    );
    assert_eq!(
        catalog_refresh_decision(&state, "http://127.0.0.1:9/go", now),
        CatalogRefresh::Bootstrap,
        "a new host supersedes an in-flight refresh for the old host"
    );
}

#[test]
fn stale_host_catalog_completion_does_not_overwrite_new_host_state() {
    let now = Instant::now();
    let host_a = "https://host-a.example/go";
    let host_b = "https://host-b.example/go";
    let mut state = CatalogRefreshState::new();

    // Host A starts bootstrapping.
    let (decision_a, gen_a, changed_a) = begin_catalog_refresh(&mut state, host_a, now);
    assert_eq!(decision_a, CatalogRefresh::Bootstrap);
    assert!(changed_a);
    assert!(state.in_flight);
    assert_eq!(state.base_url.as_deref(), Some(host_a));
    assert!(state.next_due.is_none());

    // While Host A is still in flight, base_url switches to Host B.
    let (decision_b, gen_b, changed_b) =
        begin_catalog_refresh(&mut state, host_b, now + Duration::from_secs(1));
    assert_eq!(decision_b, CatalogRefresh::Bootstrap);
    assert!(changed_b);
    assert_ne!(gen_a, gen_b);
    assert!(state.in_flight);
    assert_eq!(state.base_url.as_deref(), Some(host_b));
    assert!(state.next_due.is_none());

    // Host B completes and commits its TTL.
    let b_done_at = now + Duration::from_secs(2);
    assert!(commit_catalog_refresh(
        &mut state,
        host_b,
        gen_b,
        b_done_at,
        CATALOG_TTL
    ));
    let expected_b_due = state.next_due;

    // Host A finishes late: commit must be rejected and Host B's state untouched.
    assert!(!commit_catalog_refresh(
        &mut state,
        host_a,
        gen_a,
        now + Duration::from_secs(3),
        CATALOG_TTL
    ));
    assert_eq!(state.base_url.as_deref(), Some(host_b));
    assert_eq!(state.next_due, expected_b_due);
    assert_eq!(state.generation, gen_b);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetches_public_model_catalog_without_api_key() {
    let base = spawn_mock(Arc::default()).await;
    let catalog = provider(base).fetch_catalog().await.unwrap();
    assert!(catalog.live);
    let ids: Vec<&str> = catalog.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["grok-4.7"]);
    assert!(catalog.models[0].responses_api);

    let missing = provider("http://127.0.0.1:9/go".to_string())
        .with_connect_retry_delay(Duration::from_millis(1))
        .fetch_catalog()
        .await;
    assert!(missing.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_translated_gemini_sse_and_sends_required_headers() {
    let seen: Seen = Arc::default();
    let p = provider(spawn_mock(Arc::clone(&seen)).await);
    let req = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-glm-5.4:streamGenerateContent?alt=sse".into(),
        body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#),
        content_type: Some("application/json".into()),
        api_key_override: Some("AIza-must-not-leak".into()),
        conversation_id: Some("conv-42".into()),
    };
    let resp = p.forward_gemini(req).await.unwrap();
    assert_eq!(resp.status, 200);
    let text = resp.stream.next_body().await;
    assert!(text.contains("\"text\":\"Hi\""), "{text}");
    assert!(text.contains("\"finishReason\":\"STOP\""), "{text}");
    assert!(text.contains("\"promptTokenCount\":9"), "{text}");
    assert!(text.contains("\"responseId\":\"agyc-ocgo-"), "{text}");

    let (headers, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(headers["authorization"], "Bearer sk-test-opencode");
    assert_eq!(headers["x-opencode-session"], "conv-42");
    assert!(
        headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("agy-companion/")
    );
    assert!(!format!("{headers:?}").contains("AIza"));
    assert_eq!(body["model"], "glm-5.4");
    assert_eq!(
        body["messages"][0],
        json!({ "role": "user", "content": "hello" })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routes_responses_only_models_through_responses_adapter() {
    let seen: Seen = Arc::default();
    let p = provider(spawn_mock(Arc::clone(&seen)).await);
    let req = ForwardRequest {
        path_and_query:
            "/v1beta/models/ocgo-muse-spark-1.3-contributor:streamGenerateContent?alt=sse".into(),
        body: Bytes::from(
            r#"{"systemInstruction":{"parts":[{"text":"sys"}]},"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"temperature":0.2}}"#,
        ),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: Some("conv-7".into()),
    };
    let resp = p.forward_gemini(req).await.unwrap();
    assert_eq!(resp.status, 200);
    let text = resp.stream.next_body().await;
    assert!(text.contains("\"thought\":true"), "{text}");
    assert!(text.contains("\"text\":\"Muse says hi\""), "{text}");
    assert!(text.contains("\"promptTokenCount\":4"), "{text}");

    let (headers, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(headers["authorization"], "Bearer sk-test-opencode");
    assert_eq!(headers["x-opencode-session"], "conv-7");
    assert_eq!(body["model"], "muse-spark-1.3-contributor");
    assert_eq!(body["instructions"], "sys");
    assert_eq!(body["temperature"], json!(0.2));
    assert_eq!(body["input"][0]["content"][0]["text"], "hello");
    assert!(body.get("messages").is_none());

    // Unary Responses call also repairs stringified MCP tool arguments.
    let unary_req = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-muse-spark-1.3-contributor:generateContent".into(),
        body: Bytes::from(
            r#"{"contents":[{"role":"user","parts":[{"text":"run"}]}],"tools":[{"functionDeclarations":[{"name":"call_mcp_tool","parameters":{"type":"object","properties":{"Arguments":{}}}}]}]}"#,
        ),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: Some("conv-8".into()),
    };
    let unary_resp = p.forward_gemini(unary_req).await.unwrap();
    assert_eq!(unary_resp.status, 200);
    let unary_json: Value = serde_json::from_str(&unary_resp.stream.next_body().await).unwrap();
    assert_eq!(
        unary_json["candidates"][0]["content"]["parts"][0]["functionCall"]["args"]["Arguments"],
        json!({ "k": 1 })
    );
}

async fn forward_and_capture(path: &str, body: &str) -> Value {
    let seen: Seen = Arc::default();
    let p = provider(spawn_mock(Arc::clone(&seen)).await);
    let req = ForwardRequest {
        path_and_query: path.into(),
        body: Bytes::from(body.to_string()),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: None,
    };
    let resp = p.forward_gemini(req).await.unwrap();
    assert_eq!(resp.status, 200);
    let _ = resp.stream.next_body().await;
    let (_, sent) = seen.lock().unwrap().pop().unwrap();
    sent
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forwards_selected_reasoning_effort() {
    let max_level = r#"{"contents":[{"role":"user","parts":[{"text":"x"}]}],"generationConfig":{"thinkingConfig":{"includeThoughts":true,"thinkingLevel":6}}}"#;
    let plain = r#"{"contents":[{"role":"user","parts":[{"text":"x"}]}]}"#;

    // Effort from Antigravity's thinkingLevel (picker variant).
    let sent = forward_and_capture(
        "/v1beta/models/ocgo-deepseek-v4.1-flash:streamGenerateContent?alt=sse",
        max_level,
    )
    .await;
    assert_eq!(sent["model"], "deepseek-v4.1-flash");
    assert_eq!(sent["reasoning_effort"], "max");

    // Effort from a `-<effort>` suffix in the model ID (CLI / custom model URLs).
    let sent = forward_and_capture(
        "/v1beta/models/ocgo-deepseek-v4.1-flash-low:streamGenerateContent?alt=sse",
        plain,
    )
    .await;
    assert_eq!(sent["model"], "deepseek-v4.1-flash");
    assert_eq!(sent["reasoning_effort"], "low");

    // No selection: upstream default, no parameter sent.
    let sent = forward_and_capture(
        "/v1beta/models/ocgo-deepseek-v4.1-flash:streamGenerateContent?alt=sse",
        plain,
    )
    .await;
    assert!(sent.get("reasoning_effort").is_none());

    // Responses API models get `reasoning.effort`, clamped to what the model supports.
    let sent = forward_and_capture(
        "/v1beta/models/ocgo-muse-spark-1.3-contributor:streamGenerateContent?alt=sse",
        max_level,
    )
    .await;
    assert_eq!(sent["reasoning"], json!({ "effort": "xhigh" }));
    assert!(sent.get("reasoning_effort").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maps_entitlement_errors_and_reads_usage() {
    let p = provider(spawn_mock(Arc::default()).await);
    let req = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-kimi-k3:generateContent".into(),
        body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"x"}]}]}"#),
        content_type: None,
        api_key_override: None,
        conversation_id: None,
    };
    let resp = p.forward_gemini(req).await.unwrap();
    assert_eq!(resp.status, 403);
    let body = resp.stream.next_body().await;
    assert!(body.contains("subscription is required"), "{body}");

    let usage = p.fetch_usage().await.unwrap();
    assert_eq!(usage.rolling.unwrap().percent, 7);
    assert!(p.health_check().await.is_ok());
}

async fn spawn_usage_mock(status: StatusCode, body: String) -> String {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new().route(
        "/go/v1/usage",
        get(move || {
            let body = body.clone();
            async move {
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap()
            }
        }),
    );
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}/go")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_usage_handles_401_429_500_and_body_size_cap() {
    // 401 -> ProviderError::AuthExpired
    let base_401 = spawn_usage_mock(
        StatusCode::UNAUTHORIZED,
        r#"{"error":{"message":"invalid key sk-secret"}}"#.to_string(),
    )
    .await;
    let err_401 = provider(base_401).fetch_usage().await.unwrap_err();
    assert!(
        matches!(err_401, ProviderError::AuthExpired(_)),
        "expected AuthExpired for 401, got {err_401:?}"
    );
    assert!(!err_401.to_string().contains("sk-secret"));

    // 429 -> ProviderError::Upstream with sanitized rate-limit message
    let base_429 = spawn_usage_mock(
        StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"message":"rate limit hit for sk-secret"}}"#.to_string(),
    )
    .await;
    let err_429 = provider(base_429).fetch_usage().await.unwrap_err();
    assert!(
        matches!(err_429, ProviderError::Upstream(_)),
        "expected Upstream for 429, got {err_429:?}"
    );
    assert!(
        err_429.to_string().to_ascii_lowercase().contains("limit"),
        "expected rate-limit wording, got {err_429}"
    );
    assert!(!err_429.to_string().contains("sk-secret"));

    // 500 -> ProviderError::Upstream
    let base_500 = spawn_usage_mock(
        StatusCode::INTERNAL_SERVER_ERROR,
        r#"{"error":{"message":"internal boom"}}"#.to_string(),
    )
    .await;
    let err_500 = provider(base_500).fetch_usage().await.unwrap_err();
    assert!(
        matches!(err_500, ProviderError::Upstream(_)),
        "expected Upstream for 500, got {err_500:?}"
    );

    // >64 KiB body -> ProviderError::Upstream size limit error
    let oversized = "x".repeat(64 * 1024 + 1);
    let base_oversized = spawn_usage_mock(StatusCode::OK, oversized).await;
    let err_cap = provider(base_oversized).fetch_usage().await.unwrap_err();
    assert!(
        matches!(err_cap, ProviderError::Upstream(ref msg) if msg.contains("size limit")),
        "expected size limit error for >64 KiB body, got {err_cap:?}"
    );
}

trait NextBody {
    async fn next_body(self) -> String;
}
impl NextBody for ByteStream {
    async fn next_body(mut self) -> String {
        let mut out = Vec::new();
        while let Some(c) = self.next().await {
            out.extend_from_slice(&c.unwrap());
        }
        String::from_utf8(out).unwrap()
    }
}
