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

use super::dialect::{
    OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX, OpenCodeGoDialect, OpenCodeGoResponsesDialect,
    clamp_tool_choice_with_supported,
};
use super::provider::{
    AuthSource, CATALOG_TTL, CatalogRefresh, CatalogRefreshState, OpenCodeGoProvider,
    begin_catalog_refresh, catalog_refresh_decision, commit_catalog_refresh,
    opencode_go_models_list, parse_gemini_opencode_go_path, parse_opencode_go_usage,
    session_header_value,
};
use crate::chat_completions::{
    CHAT_THOUGHT_SIGNATURE_PREFIX, ChatCompletionDialect, ChatCompletionSseTranslator,
    decode_reasoning_details_signature, encode_reasoning_details_signature,
    translate_chat_completion_unary_response, translate_gemini_to_chat_completions_request,
};
use crate::responses::{ResponsesDialect, translate_gemini_to_responses_request};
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
                            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Grok says hi\"}\n\n",
                            "event: response.completed\n",
                            "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"grok-4.7\",\"usage\":{\"input_tokens\":4,\"output_tokens\":3}}}\n\n"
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
    assert_eq!(
        catalog.models[0].api,
        companion_core::OpenCodeGoApi::Responses
    );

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
        path_and_query: "/v1beta/models/ocgo-grok-4.7:streamGenerateContent?alt=sse".into(),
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
    assert!(text.contains("\"text\":\"Grok says hi\""), "{text}");
    assert!(text.contains("\"promptTokenCount\":4"), "{text}");

    let (headers, body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(headers["authorization"], "Bearer sk-test-opencode");
    assert_eq!(headers["x-opencode-session"], "conv-7");
    assert_eq!(body["model"], "grok-4.7");
    assert_eq!(body["instructions"], "sys");
    assert_eq!(body["temperature"], json!(0.2));
    assert_eq!(body["input"][0]["content"][0]["text"], "hello");
    assert!(body.get("messages").is_none());

    // Unary Responses call also repairs stringified MCP tool arguments.
    let unary_req = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-grok-4.7:generateContent".into(),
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
        "/v1beta/models/ocgo-grok-4.7:streamGenerateContent?alt=sse",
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

fn test_opencode_go_dialect() -> OpenCodeGoDialect {
    OpenCodeGoDialect::new(AuthSource::Static(Some(
        OpenCodeGoCredentials::parse("sk-test-opencode").unwrap(),
    )))
}

fn test_opencode_go_responses_dialect() -> OpenCodeGoResponsesDialect {
    OpenCodeGoResponsesDialect::new(AuthSource::Static(Some(
        OpenCodeGoCredentials::parse("sk-test-opencode").unwrap(),
    )))
}

#[test]
fn iceman_roundtrips_reasoning_details_in_streaming_and_unary_and_isolates_prefixes() {
    let dialect = test_opencode_go_dialect();
    assert_eq!(
        dialect.thought_signature_prefix(),
        OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX
    );
    assert!(dialect.supports_reasoning_details_roundtrip("iceman-contributor-free"));
    assert!(!dialect.supports_reasoning_details_roundtrip("glm-5.4"));
    assert_eq!(
        dialect.reasoning_text_echo_field("glm-5.4"),
        Some("reasoning_content")
    );
    assert_eq!(
        dialect.reasoning_text_echo_field("iceman-contributor-free"),
        None
    );

    let iceman_resolved = dialect
        .resolve_model("ocgo-iceman-contributor-free")
        .unwrap();

    // 1. Unary response with reasoning_details (text + encrypted) + tool_calls -> thoughtSignature.
    let unary_upstream = json!({
        "id": "chatcmpl_1",
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": null,
                "reasoning_details": [
                    { "type": "reasoning.text", "text": "checking tool" },
                    { "type": "reasoning.encrypted", "data": "enc_unary_blob", "id": "rs_u1" }
                ],
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "lookup", "arguments": "{\"q\":\"x\"}" }
                }]
            }
        }]
    });
    let (status, unary_gemini) = translate_chat_completion_unary_response(
        &dialect,
        &iceman_resolved,
        &serde_json::to_vec(&unary_upstream).unwrap(),
    )
    .unwrap();
    assert_eq!(status, 200);
    let unary_parts = unary_gemini["candidates"][0]["content"]["parts"]
        .as_array()
        .unwrap();
    let unary_sig = unary_parts[0]["thoughtSignature"].as_str().unwrap();
    assert!(
        decode_reasoning_details_signature(OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX, unary_sig)
            .is_some()
    );
    assert!(decode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, unary_sig).is_none());

    // Feed unary model turn back -> reasoning_details (with encrypted) + tool_calls preserved.
    let req_with_unary_turn = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "find x" }] },
            { "role": "model", "parts": unary_parts },
            { "role": "user", "parts": [{ "functionResponse": { "id": "call_1", "name": "lookup", "response": { "ok": true } } }] }
        ]
    });
    let replayed = translate_gemini_to_chat_completions_request(
        &dialect,
        &iceman_resolved,
        &serde_json::to_vec(&req_with_unary_turn).unwrap(),
        false,
    )
    .unwrap();
    let assistant_msg = &replayed["messages"][1];
    assert_eq!(assistant_msg["role"], "assistant");
    assert_eq!(assistant_msg["tool_calls"][0]["id"], "call_1");
    let replayed_details = assistant_msg["reasoning_details"].as_array().unwrap();
    assert_eq!(replayed_details.len(), 2);
    assert_eq!(replayed_details[0]["type"], "reasoning.text");
    assert_eq!(replayed_details[1]["type"], "reasoning.encrypted");
    assert_eq!(replayed_details[1]["data"], "enc_unary_blob");

    // 2. Streaming SSE with encrypted-only reasoning_details + tool_calls -> thoughtSignature -> round-trip.
    let mut sse = ChatCompletionSseTranslator::from_dialect(&dialect, &iceman_resolved);
    let stream_bytes = concat!(
        "data: {\"id\":\"chatcmpl_2\",\"choices\":[{\"delta\":{\"reasoning_details\":[{\"type\":\"reasoning.encrypted\",\"data\":\"enc_sse_blob\",\"id\":\"rs_s1\"}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl_2\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_2\",\"type\":\"function\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"q\\\":\\\"y\\\"}\"}}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl_2\",\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let mut frames = sse.push_chunk(stream_bytes.as_bytes()).unwrap();
    frames.extend(sse.finish().unwrap());
    let terminal_parts = frames
        .iter()
        .find_map(|f| {
            f.pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
        })
        .unwrap();
    let sse_sig = terminal_parts[0]["thoughtSignature"].as_str().unwrap();
    assert!(
        decode_reasoning_details_signature(OPENCODE_GO_THOUGHT_SIGNATURE_PREFIX, sse_sig).is_some()
    );
    assert!(decode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, sse_sig).is_none());

    let req_with_sse_turn = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "find y" }] },
            { "role": "model", "parts": terminal_parts },
            { "role": "user", "parts": [{ "functionResponse": { "id": "call_2", "name": "lookup", "response": { "ok": true } } }] }
        ]
    });
    let replayed_sse = translate_gemini_to_chat_completions_request(
        &dialect,
        &iceman_resolved,
        &serde_json::to_vec(&req_with_sse_turn).unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(
        replayed_sse["messages"][1]["reasoning_details"][0]["data"],
        "enc_sse_blob"
    );
    assert_eq!(replayed_sse["messages"][1]["tool_calls"][0]["id"], "call_2");

    // 3. Isolation: glm-5.4 ignores agyc:ocgo:v1: signatures, and iceman ignores OpenRouter agyc:chat:v1:.
    let glm_resolved = dialect.resolve_model("ocgo-glm-5.4").unwrap();
    let glm_replayed = translate_gemini_to_chat_completions_request(
        &dialect,
        &glm_resolved,
        &serde_json::to_vec(&req_with_sse_turn).unwrap(),
        false,
    )
    .unwrap();
    assert!(
        glm_replayed["messages"][1]
            .get("reasoning_details")
            .is_none()
    );

    let foreign_sig = encode_reasoning_details_signature(
        CHAT_THOUGHT_SIGNATURE_PREFIX,
        &[json!({ "type": "reasoning.encrypted", "data": "foreign_blob" })],
    )
    .unwrap();
    let req_foreign = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "hi" }] },
            { "role": "model", "parts": [{ "text": "", "thought": true, "thoughtSignature": foreign_sig }, { "text": "ok" }] }
        ]
    });
    let iceman_foreign = translate_gemini_to_chat_completions_request(
        &dialect,
        &iceman_resolved,
        &serde_json::to_vec(&req_foreign).unwrap(),
        false,
    )
    .unwrap();
    assert!(
        iceman_foreign["messages"][1]
            .get("reasoning_details")
            .is_none()
    );
}

fn cc_request_with_tool_config(
    dialect: &OpenCodeGoDialect,
    model: &str,
    mode: &str,
    allowed: Option<&[&str]>,
    history: Vec<Value>,
) -> Value {
    let resolved = dialect.resolve_model(model).unwrap();
    let mut contents = vec![json!({ "role": "user", "parts": [{ "text": "hi" }] })];
    contents.extend(history);
    let mut cfg = json!({ "mode": mode });
    if let Some(names) = allowed {
        cfg["allowedFunctionNames"] = json!(names);
    }
    let body = json!({
        "contents": contents,
        "tools": [{ "functionDeclarations": [{ "name": "lookup", "parameters": { "type": "object" } }] }],
        "toolConfig": { "functionCallingConfig": cfg }
    });
    translate_gemini_to_chat_completions_request(
        dialect,
        &resolved,
        &serde_json::to_vec(&body).unwrap(),
        false,
    )
    .unwrap()
}

#[test]
fn chat_completions_clamps_tool_choice_per_model_and_history() {
    let dialect = test_opencode_go_dialect();

    // Kimi (["auto", "none", "required"]): single-function `tool` object -> `"required"`.
    let kimi_tool = cc_request_with_tool_config(
        &dialect,
        "ocgo-kimi-k3.1-pro",
        "ANY",
        Some(&["lookup"]),
        vec![],
    );
    assert_eq!(kimi_tool["tool_choice"], "required");
    assert!(kimi_tool.get("tools").is_some());

    // GLM / MiniMax / MiMo (["auto"]): `tool` object and `required` -> `"auto"`, keeping `tools`.
    for model in ["ocgo-glm-5.4", "ocgo-minimax-m4", "ocgo-mimo-v2.6-pro"] {
        let obj = cc_request_with_tool_config(&dialect, model, "ANY", Some(&["lookup"]), vec![]);
        assert_eq!(obj["tool_choice"], "auto", "{model} tool->auto");
        assert!(obj.get("tools").is_some());

        let req = cc_request_with_tool_config(&dialect, model, "ANY", None, vec![]);
        assert_eq!(req["tool_choice"], "auto", "{model} required->auto");
        assert!(req.get("tools").is_some());
    }

    // GLM `none` without tool history -> removes BOTH `tools` and `tool_choice`.
    let glm_none_no_hist =
        cc_request_with_tool_config(&dialect, "ocgo-glm-5.4", "NONE", None, vec![]);
    assert!(glm_none_no_hist.get("tools").is_none());
    assert!(glm_none_no_hist.get("tool_choice").is_none());

    // GLM `none` WITH tool_calls / role:"tool" history -> keeps `tools` and clamps to `"auto"`.
    let glm_none_with_hist = cc_request_with_tool_config(
        &dialect,
        "ocgo-glm-5.4",
        "NONE",
        None,
        vec![
            json!({ "role": "model", "parts": [{ "functionCall": { "id": "c1", "name": "lookup", "args": {} } }] }),
            json!({ "role": "user", "parts": [{ "functionResponse": { "id": "c1", "name": "lookup", "response": { "ok": true } } }] }),
        ],
    );
    assert!(glm_none_with_hist.get("tools").is_some());
    assert_eq!(glm_none_with_hist["tool_choice"], "auto");

    // Synthetic terminal fallback: ["required"]-only + `none` with tool history -> keeps `tools`, omits `tool_choice`.
    let mut synthetic_cc = json!({
        "messages": [
            { "role": "assistant", "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "lookup", "arguments": "{}" } }] },
            { "role": "tool", "tool_call_id": "c1", "content": "{}" }
        ],
        "tools": [{ "type": "function", "function": { "name": "lookup" } }],
        "tool_choice": "none"
    });
    clamp_tool_choice_with_supported(synthetic_cc.as_object_mut().unwrap(), &["required"], false);
    assert!(synthetic_cc.get("tools").is_some());
    assert!(synthetic_cc.get("tool_choice").is_none());

    // Effort-suffixed picker IDs resolve base upstream model for tool-choice clamping as well.
    let kimi_max = cc_request_with_tool_config(
        &dialect,
        "ocgo-kimi-k3.1-pro-max",
        "ANY",
        Some(&["lookup"]),
        vec![],
    );
    assert_eq!(kimi_max["model"], "kimi-k3.1-pro");
    assert_eq!(kimi_max["reasoning_effort"], "max");
    assert_eq!(kimi_max["tool_choice"], "required");
    assert!(kimi_max.get("tools").is_some());

    let glm_high = cc_request_with_tool_config(&dialect, "ocgo-glm-5.4-high", "ANY", None, vec![]);
    assert_eq!(glm_high["model"], "glm-5.4");
    assert_eq!(glm_high["reasoning_effort"], "high");
    assert_eq!(glm_high["tool_choice"], "auto");
    assert!(glm_high.get("tools").is_some());

    // DeepSeek (["auto", "none", "required", "tool"]) and omitted tool_choices (`longcat-2.5`) -> pass-through.
    for model in ["ocgo-deepseek-v4.1-flash", "ocgo-longcat-2.5"] {
        let obj = cc_request_with_tool_config(&dialect, model, "ANY", Some(&["lookup"]), vec![]);
        assert_eq!(
            obj["tool_choice"],
            json!({ "type": "function", "function": { "name": "lookup" } }),
            "{model}"
        );
        let req = cc_request_with_tool_config(&dialect, model, "ANY", None, vec![]);
        assert_eq!(req["tool_choice"], "required", "{model}");
        let none = cc_request_with_tool_config(&dialect, model, "NONE", None, vec![]);
        assert_eq!(none["tool_choice"], "none", "{model}");
        assert!(none.get("tools").is_some(), "{model}");
    }
}

#[test]
fn responses_dialect_clamps_tool_choice_end_to_end_and_for_auto_only_history() {
    let dialect = test_opencode_go_responses_dialect();
    let subq_resolved = dialect.resolve_model("ocgo-subq-savant-1.4-free").unwrap();

    // `subq-savant-1.4-free` supports `["auto", "none"]`: `required` -> `"auto"`, `none` -> `"none"`.
    let req_body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "run" }] }],
        "tools": [{ "functionDeclarations": [{ "name": "lookup", "parameters": { "type": "object" } }] }],
        "toolConfig": { "functionCallingConfig": { "mode": "ANY" } }
    });
    let out_req = translate_gemini_to_responses_request(
        &dialect,
        &subq_resolved,
        &serde_json::to_vec(&req_body).unwrap(),
        false,
        None,
    )
    .unwrap();
    assert!(out_req.get("tools").is_some());
    assert_eq!(out_req["tool_choice"], "auto");

    let none_body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "done" }] }],
        "tools": [{ "functionDeclarations": [{ "name": "lookup", "parameters": { "type": "object" } }] }],
        "toolConfig": { "functionCallingConfig": { "mode": "NONE" } }
    });
    let out_none = translate_gemini_to_responses_request(
        &dialect,
        &subq_resolved,
        &serde_json::to_vec(&none_body).unwrap(),
        false,
        None,
    )
    .unwrap();
    assert!(out_none.get("tools").is_some());
    assert_eq!(out_none["tool_choice"], "none");

    // Effort-suffixed Responses picker ID (`ocgo-subq-savant-1.4-free-high`) resolves base upstream model for clamping.
    let subq_high_resolved = dialect
        .resolve_model("ocgo-subq-savant-1.4-free-high")
        .unwrap();
    let out_req_high = translate_gemini_to_responses_request(
        &dialect,
        &subq_high_resolved,
        &serde_json::to_vec(&req_body).unwrap(),
        false,
        None,
    )
    .unwrap();
    assert_eq!(out_req_high["model"], "subq-savant-1.4-free");
    assert_eq!(out_req_high["reasoning"], json!({ "effort": "high" }));
    assert_eq!(out_req_high["tool_choice"], "auto");
    assert!(out_req_high.get("tools").is_some());

    let out_none_high = translate_gemini_to_responses_request(
        &dialect,
        &subq_high_resolved,
        &serde_json::to_vec(&none_body).unwrap(),
        false,
        None,
    )
    .unwrap();
    assert_eq!(out_none_high["model"], "subq-savant-1.4-free");
    assert_eq!(out_none_high["tool_choice"], "none");
    assert!(out_none_high.get("tools").is_some());

    // Synthetic `["auto"]`-only Responses clamping tests avoid mutating global `LIVE_CATALOG`,
    // while `subq-savant-1.4-free` / `subq-savant-1.4-free-high` cover `OpenCodeGoResponsesDialect` end-to-end.
    // `["auto"]`-only Responses model: `none` without tool history removes `tools` + `tool_choice`.
    let mut no_hist = translate_gemini_to_responses_request(
        &dialect,
        &subq_resolved,
        &serde_json::to_vec(&none_body).unwrap(),
        false,
        None,
    )
    .unwrap();
    clamp_tool_choice_with_supported(no_hist.as_object_mut().unwrap(), &["auto"], true);
    assert!(no_hist.get("tools").is_none());
    assert!(no_hist.get("tool_choice").is_none());

    // `["auto"]`-only Responses model: `none` WITH `function_call` / `function_call_output` keeps `tools` + clamps to `"auto"`.
    let hist_body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "run" }] },
            { "role": "model", "parts": [{ "functionCall": { "id": "c1", "name": "lookup", "args": {} } }] },
            { "role": "user", "parts": [{ "functionResponse": { "id": "c1", "name": "lookup", "response": { "ok": true } } }] }
        ],
        "tools": [{ "functionDeclarations": [{ "name": "lookup", "parameters": { "type": "object" } }] }],
        "toolConfig": { "functionCallingConfig": { "mode": "NONE" } }
    });
    let mut with_hist = translate_gemini_to_responses_request(
        &dialect,
        &subq_resolved,
        &serde_json::to_vec(&hist_body).unwrap(),
        false,
        None,
    )
    .unwrap();
    clamp_tool_choice_with_supported(with_hist.as_object_mut().unwrap(), &["auto"], true);
    assert!(with_hist.get("tools").is_some());
    assert_eq!(with_hist["tool_choice"], "auto");

    let mut fc_only = json!({
        "input": [{ "type": "function_call", "call_id": "c1", "name": "lookup", "arguments": "{}" }],
        "tools": [{ "type": "function", "name": "lookup" }],
        "tool_choice": "none"
    });
    clamp_tool_choice_with_supported(fc_only.as_object_mut().unwrap(), &["auto"], true);
    assert!(fc_only.get("tools").is_some());
    assert_eq!(fc_only["tool_choice"], "auto");
}

#[test]
fn clamp_tool_choice_covers_remaining_matrix_branches() {
    let make_body = |tool_choice: Value, with_history: bool, is_responses: bool| -> Value {
        if is_responses {
            let input = if with_history {
                json!([{ "type": "function_call", "call_id": "c1", "name": "lookup", "arguments": "{}" }])
            } else {
                json!([{ "role": "user", "content": "hi" }])
            };
            json!({
                "input": input,
                "tools": [{ "type": "function", "name": "lookup" }],
                "tool_choice": tool_choice
            })
        } else {
            let messages = if with_history {
                json!([
                    { "role": "assistant", "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "lookup", "arguments": "{}" } }] },
                    { "role": "tool", "tool_call_id": "c1", "content": "{}" }
                ])
            } else {
                json!([{ "role": "user", "content": "hi" }])
            };
            json!({
                "messages": messages,
                "tools": [{ "type": "function", "function": { "name": "lookup" } }],
                "tool_choice": tool_choice
            })
        }
    };
    let tool_obj = |is_responses: bool| -> Value {
        if is_responses {
            json!({ "type": "function", "name": "lookup" })
        } else {
            json!({ "type": "function", "function": { "name": "lookup" } })
        }
    };

    for is_responses in [false, true] {
        // `"auto"` when `"auto"` is NOT supported -> removes `tool_choice`, preserves `tools`.
        let mut auto_unsup = make_body(json!("auto"), false, is_responses);
        clamp_tool_choice_with_supported(
            auto_unsup.as_object_mut().unwrap(),
            &["required"],
            is_responses,
        );
        assert!(auto_unsup.get("tool_choice").is_none());
        assert!(auto_unsup.get("tools").is_some());

        // Object `"tool"` and `"required"` when only `"none"` is supported -> removes `tool_choice`, preserves `tools`.
        for choice in [tool_obj(is_responses), json!("required")] {
            let mut body = make_body(choice, false, is_responses);
            clamp_tool_choice_with_supported(
                body.as_object_mut().unwrap(),
                &["none"],
                is_responses,
            );
            assert!(body.get("tool_choice").is_none());
            assert!(body.get("tools").is_some());
        }

        // Empty `supported: &[]`: `"auto"`, `"required"`, object `"tool"`, and `"none"` with history
        // remove `tool_choice` and preserve `tools`; `"none"` without history removes both.
        for choice in [tool_obj(is_responses), json!("required"), json!("auto")] {
            let mut body = make_body(choice, false, is_responses);
            clamp_tool_choice_with_supported(body.as_object_mut().unwrap(), &[], is_responses);
            assert!(body.get("tool_choice").is_none());
            assert!(body.get("tools").is_some());
        }

        let mut none_no_hist = make_body(json!("none"), false, is_responses);
        clamp_tool_choice_with_supported(none_no_hist.as_object_mut().unwrap(), &[], is_responses);
        assert!(none_no_hist.get("tool_choice").is_none());
        assert!(none_no_hist.get("tools").is_none());

        let mut none_with_hist = make_body(json!("none"), true, is_responses);
        clamp_tool_choice_with_supported(
            none_with_hist.as_object_mut().unwrap(),
            &[],
            is_responses,
        );
        assert!(none_with_hist.get("tool_choice").is_none());
        assert!(none_with_hist.get("tools").is_some());
    }
}

#[test]
fn models_list_drives_thinking_from_catalog_reasoning_supported() {
    let list = opencode_go_models_list(&[
        "mimo-v2.6-pro".to_string(),
        "iceman-contributor-free".to_string(),
        "unknown-model".to_string(),
    ]);
    assert_eq!(list.models.len(), 3);
    assert_eq!(list.models[0].thinking, Some(true));
    assert_eq!(list.models[1].thinking, Some(true));
    assert_eq!(list.models[2].thinking, Some(false));
}

#[test]
fn canonical_ocgo_slugs_resolve_efforts_and_suppress_reasoning_on_off() {
    use companion_core::RoutingEffort;

    // `parse_gemini_opencode_go_path` accepts canonical `ocgo--` and legacy `ocgo-`, rejects foreign prefixes.
    let (picker, upstream, streaming) = parse_gemini_opencode_go_path(
        "/v1beta/models/ocgo--deepseek-v4.1-flash~emax:streamGenerateContent?alt=sse",
    )
    .unwrap();
    assert_eq!(picker, "ocgo--deepseek-v4.1-flash~emax");
    assert_eq!(upstream, "deepseek-v4.1-flash");
    assert!(streaming);
    assert!(
        parse_gemini_opencode_go_path("/v1beta/models/ollama--glm-5.3:generateContent").is_err()
    );

    let chat_dialect = test_opencode_go_dialect();
    let resp_dialect = test_opencode_go_responses_dialect();

    let plain = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "x" }] }]
    }))
    .unwrap();
    let with_high_cfg = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();

    // ChatCompletions: ~emax, ~eoff (omits reasoning_effort), ~eon (defers to thinkingConfig).
    let chat_max = chat_dialect
        .resolve_model("ocgo--deepseek-v4.1-flash~emax")
        .unwrap();
    assert_eq!(chat_max.upstream_model, "deepseek-v4.1-flash");
    assert_eq!(chat_max.effort_override, Some(RoutingEffort::Max));
    let out_chat_max =
        translate_gemini_to_chat_completions_request(&chat_dialect, &chat_max, &plain, false)
            .unwrap();
    assert_eq!(out_chat_max["model"], "deepseek-v4.1-flash");
    assert_eq!(out_chat_max["reasoning_effort"], "max");

    let chat_off = chat_dialect
        .resolve_model("ocgo--deepseek-v4.1-flash~eoff")
        .unwrap();
    let out_chat_off = translate_gemini_to_chat_completions_request(
        &chat_dialect,
        &chat_off,
        &with_high_cfg,
        false,
    )
    .unwrap();
    assert!(out_chat_off.get("reasoning_effort").is_none());

    let chat_on = chat_dialect
        .resolve_model("ocgo--deepseek-v4.1-flash~eon")
        .unwrap();
    let out_chat_on = translate_gemini_to_chat_completions_request(
        &chat_dialect,
        &chat_on,
        &with_high_cfg,
        false,
    )
    .unwrap();
    assert_eq!(out_chat_on["reasoning_effort"], "high");

    // Responses API: `ocgo--grok-4.7~emax` clamps to `"xhigh"`, `~eoff` keeps `"reasoning"` removed,
    // `~eon` falls back to thinkingConfig.
    let resp_max = resp_dialect.resolve_model("ocgo--grok-4.7~emax").unwrap();
    assert_eq!(resp_max.upstream_model, "grok-4.7");
    assert!(!resp_max.disable_reasoning);
    let out_resp_max =
        translate_gemini_to_responses_request(&resp_dialect, &resp_max, &plain, false, None)
            .unwrap();
    assert_eq!(out_resp_max["model"], "grok-4.7");
    assert_eq!(out_resp_max["reasoning"], json!({ "effort": "xhigh" }));

    let resp_off = resp_dialect.resolve_model("ocgo--grok-4.7~eoff").unwrap();
    assert!(resp_off.disable_reasoning);
    let out_resp_off = translate_gemini_to_responses_request(
        &resp_dialect,
        &resp_off,
        &with_high_cfg,
        false,
        None,
    )
    .unwrap();
    assert!(out_resp_off.get("reasoning").is_none());

    let resp_on = resp_dialect.resolve_model("ocgo--grok-4.7~eon").unwrap();
    assert!(!resp_on.disable_reasoning);
    let out_resp_on =
        translate_gemini_to_responses_request(&resp_dialect, &resp_on, &with_high_cfg, false, None)
            .unwrap();
    assert_eq!(out_resp_on["reasoning"], json!({ "effort": "high" }));

    // Canonical `ocgo--qwen4-max` preserves literal `-max` in upstream model without effort extraction,
    // while legacy `ocgo-deepseek-v4.1-flash-max` extracts `Max` effort and strips picker suffix.
    let qwen_max = chat_dialect.resolve_model("ocgo--qwen4-max").unwrap();
    assert_eq!(qwen_max.upstream_model, "qwen4-max");
    assert_eq!(qwen_max.effort_override, None);
    let out_qwen_max =
        translate_gemini_to_chat_completions_request(&chat_dialect, &qwen_max, &plain, false)
            .unwrap();
    assert_eq!(out_qwen_max["model"], "qwen4-max");
    assert!(out_qwen_max.get("reasoning_effort").is_none());

    let legacy_max = chat_dialect
        .resolve_model("ocgo-deepseek-v4.1-flash-max")
        .unwrap();
    assert_eq!(legacy_max.upstream_model, "deepseek-v4.1-flash");
    assert_eq!(legacy_max.effort_override, Some(RoutingEffort::Max));
    let out_legacy_max =
        translate_gemini_to_chat_completions_request(&chat_dialect, &legacy_max, &plain, false)
            .unwrap();
    assert_eq!(out_legacy_max["model"], "deepseek-v4.1-flash");
    assert_eq!(out_legacy_max["reasoning_effort"], "max");
}

#[test]
fn hy4_flash_and_none_capable_responses_models_resolve_off_to_none() {
    use companion_core::RoutingEffort;

    let chat_dialect = test_opencode_go_dialect();
    let resp_dialect = test_opencode_go_responses_dialect();

    let plain = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "x" }] }]
    }))
    .unwrap();
    let with_high_cfg = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();
    let with_none_cfg = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "NONE" } }
    }))
    .unwrap();
    let with_zero_budget = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingBudget": 0 } }
    }))
    .unwrap();
    let with_low_cfg = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "x" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "LOW" } }
    }))
    .unwrap();

    // `hy4-flash` (`["none", "high"]`): `~eoff` and legacy `-off` emit `"reasoning_effort": "none"`.
    for slug in ["ocgo--hy4-flash~eoff", "ocgo-hy4-flash-off"] {
        let resolved = chat_dialect.resolve_model(slug).unwrap();
        assert_eq!(resolved.upstream_model, "hy4-flash", "{slug}");
        assert_eq!(resolved.effort_override, Some(RoutingEffort::Off), "{slug}");
        let out = translate_gemini_to_chat_completions_request(
            &chat_dialect,
            &resolved,
            &with_high_cfg,
            false,
        )
        .unwrap();
        assert_eq!(out["model"], "hy4-flash", "{slug}");
        assert_eq!(out["reasoning_effort"], "none", "{slug}");
    }

    // `hy4-flash` with `~ehigh` / `-high` emits `"reasoning_effort": "high"`.
    for slug in ["ocgo--hy4-flash~ehigh", "ocgo-hy4-flash-high"] {
        let resolved = chat_dialect.resolve_model(slug).unwrap();
        assert_eq!(resolved.upstream_model, "hy4-flash", "{slug}");
        assert_eq!(
            resolved.effort_override,
            Some(RoutingEffort::High),
            "{slug}"
        );
        let out =
            translate_gemini_to_chat_completions_request(&chat_dialect, &resolved, &plain, false)
                .unwrap();
        assert_eq!(out["model"], "hy4-flash", "{slug}");
        assert_eq!(out["reasoning_effort"], "high", "{slug}");
    }

    // `hy4-flash` without suffix maps `thinkingLevel: "NONE"` / `thinkingBudget: 0` -> `"none"`
    // and clamps `thinkingLevel: "LOW"` up to `"high"`.
    let hy4_base = chat_dialect.resolve_model("ocgo--hy4-flash").unwrap();
    let out_none = translate_gemini_to_chat_completions_request(
        &chat_dialect,
        &hy4_base,
        &with_none_cfg,
        false,
    )
    .unwrap();
    assert_eq!(out_none["reasoning_effort"], "none");

    let out_zero = translate_gemini_to_chat_completions_request(
        &chat_dialect,
        &hy4_base,
        &with_zero_budget,
        false,
    )
    .unwrap();
    assert_eq!(out_zero["reasoning_effort"], "none");

    let out_low = translate_gemini_to_chat_completions_request(
        &chat_dialect,
        &hy4_base,
        &with_low_cfg,
        false,
    )
    .unwrap();
    assert_eq!(out_low["reasoning_effort"], "high");

    // Responses API `"none"`-capable model (`gpt-6-luna`): `~eoff` keeps `disable_reasoning == false`
    // and emits `"reasoning": { "effort": "none" }`.
    let luna_off = resp_dialect.resolve_model("ocgo--gpt-6-luna~eoff").unwrap();
    assert_eq!(luna_off.upstream_model, "gpt-6-luna");
    assert!(!luna_off.disable_reasoning);
    let out_luna_off = translate_gemini_to_responses_request(
        &resp_dialect,
        &luna_off,
        &with_high_cfg,
        false,
        None,
    )
    .unwrap();
    assert_eq!(out_luna_off["model"], "gpt-6-luna");
    assert_eq!(out_luna_off["reasoning"], json!({ "effort": "none" }));
}

#[test]
fn responses_dialect_strips_sampling_params_on_gpt_reasoning_and_unsupported_models() {
    let resp_dialect = test_opencode_go_responses_dialect();
    let req_with_sampling = serde_json::to_vec(&json!({
        "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
        "generationConfig": {"temperature": 0.0, "topP": 0.9}
    }))
    .unwrap();

    // `gpt-6-luna` without explicit effort (default reasoning active) strips temperature and top_p.
    let luna_default = resp_dialect.resolve_model("ocgo--gpt-6-luna").unwrap();
    let out_default = translate_gemini_to_responses_request(
        &resp_dialect,
        &luna_default,
        &req_with_sampling,
        false,
        None,
    )
    .unwrap();
    assert!(out_default.get("temperature").is_none(), "{out_default}");
    assert!(out_default.get("top_p").is_none(), "{out_default}");

    // `gpt-6-luna~ehigh` strips temperature and top_p.
    let luna_high = resp_dialect
        .resolve_model("ocgo--gpt-6-luna~ehigh")
        .unwrap();
    let out_high = translate_gemini_to_responses_request(
        &resp_dialect,
        &luna_high,
        &req_with_sampling,
        false,
        None,
    )
    .unwrap();
    assert!(out_high.get("temperature").is_none(), "{out_high}");
    assert!(out_high.get("top_p").is_none(), "{out_high}");

    // `gpt-6-luna~eoff` sets `reasoning.effort == "none"`, so sampling params are preserved.
    let luna_off = resp_dialect.resolve_model("ocgo--gpt-6-luna~eoff").unwrap();
    let out_off = translate_gemini_to_responses_request(
        &resp_dialect,
        &luna_off,
        &req_with_sampling,
        false,
        None,
    )
    .unwrap();
    assert_eq!(out_off["reasoning"], json!({ "effort": "none" }));
    assert_eq!(out_off["temperature"], json!(0.0));
    assert_eq!(out_off["top_p"], json!(0.9));

    // Non-GPT Responses model (`grok-4.7`) preserves sampling params.
    let grok = resp_dialect.resolve_model("ocgo--grok-4.7").unwrap();
    let out_grok = translate_gemini_to_responses_request(
        &resp_dialect,
        &grok,
        &req_with_sampling,
        false,
        None,
    )
    .unwrap();
    assert_eq!(out_grok["temperature"], json!(0.0));
    assert_eq!(out_grok["top_p"], json!(0.9));
}

#[test]
fn responses_dialect_honors_catalog_sampling_capabilities() {
    let mut base = companion_core::opencode_go::opencode_go_catalog()
        .find("grok-4.7")
        .expect("grok-4.7 in seed")
        .clone();
    base.id = "test-no-sampling-responses".to_string();
    let body = json!({
        "model": "test-no-sampling-responses",
        "temperature": 0.0,
        "top_p": 0.8
    });

    base.supports_temperature = false;
    base.supports_top_p = true;
    let mut out_map = body.as_object().unwrap().clone();
    super::dialect::strip_unsupported_sampling_params(
        &mut out_map,
        "test-no-sampling-responses",
        Some(&base),
    );
    assert!(out_map.get("temperature").is_none(), "{out_map:?}");
    assert_eq!(out_map.get("top_p"), Some(&json!(0.8)));

    base.supports_temperature = true;
    base.supports_top_p = false;
    let mut out_map2 = body.as_object().unwrap().clone();
    super::dialect::strip_unsupported_sampling_params(
        &mut out_map2,
        "test-no-sampling-responses",
        Some(&base),
    );
    assert_eq!(out_map2.get("temperature"), Some(&json!(0.0)));
    assert!(out_map2.get("top_p").is_none(), "{out_map2:?}");
}
