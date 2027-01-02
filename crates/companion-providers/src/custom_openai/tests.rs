use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use bytes::Bytes;
use companion_core::{
    AuthStore, ChatCompletionCapabilities, CoreError, CustomEndpointConfig,
    CustomEndpointsCredentials, CustomManualModelConfig, CustomMaxTokensField,
    CustomReasoningEchoField, CustomReasoningRequestFormat, FileStamp, RoutingEffort, SecretString,
    WakeDetector,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::discovery::{
    discover_custom_endpoint_models_with_retry_delay, parse_custom_models_response,
    test_custom_endpoint_connection_with_retry_delay,
};
use super::*;
use crate::chat_completions::{MaxTokensField, ReasoningRequestFormat};
use crate::{
    ForwardRequest, ProviderAdapter, ProviderError, spawn_instant_connect_fail_https_server,
};

#[derive(Default)]
struct CustomCountingStore {
    loads: AtomicUsize,
    stamp: Mutex<Option<FileStamp>>,
    creds: Mutex<Option<CustomEndpointsCredentials>>,
}

impl AuthStore for CustomCountingStore {
    fn auth_dir(&self) -> Option<&std::path::Path> {
        None
    }
    fn load_gemini(&self) -> Result<Option<companion_core::GeminiCredentials>, CoreError> {
        Ok(None)
    }
    fn save_gemini(&self, _: &companion_core::GeminiCredentials) -> Result<(), CoreError> {
        Ok(())
    }
    fn clear_gemini(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn load_codex(&self) -> Result<Option<companion_core::CodexCredentials>, CoreError> {
        Ok(None)
    }
    fn save_codex(&self, _: &companion_core::CodexCredentials) -> Result<(), CoreError> {
        Ok(())
    }
    fn clear_codex(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn load_ollama(&self) -> Result<Option<companion_core::OllamaCredentials>, CoreError> {
        Ok(None)
    }
    fn save_ollama(&self, _: &companion_core::OllamaCredentials) -> Result<(), CoreError> {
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
    fn load_opencode_go(&self) -> Result<Option<companion_core::OpenCodeGoCredentials>, CoreError> {
        Ok(None)
    }
    fn load_custom_endpoint_api_key(
        &self,
        endpoint_id: &str,
    ) -> Result<Option<SecretString>, CoreError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .creds
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.get(endpoint_id).cloned()))
    }
    fn load_custom_endpoints_credentials(
        &self,
    ) -> Result<Option<CustomEndpointsCredentials>, CoreError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(self.creds.lock().unwrap().clone())
    }
    fn custom_endpoint_stamp(&self, _endpoint_id: &str) -> Option<FileStamp> {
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

fn base_custom_config(id: &str, name: &str, base_url: &str) -> CustomEndpointConfig {
    CustomEndpointConfig {
        id: id.to_string(),
        name: name.to_string(),
        base_url: base_url.to_string(),
        enabled: true,
        preset: None,
        enabled_models: vec!["gpt-oss-120b".to_string()],
        manual_models: vec![],
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 30,
        capabilities: None,
    }
}

#[test]
fn url_normalization_preserves_non_empty_paths_defaults_empty_to_v1_and_enforces_s3() {
    let cases = [
        (
            "https://api.deepseek.com",
            "https://api.deepseek.com/v1",
            "/v1",
        ),
        (
            "https://api.deepseek.com/",
            "https://api.deepseek.com/v1",
            "/v1",
        ),
        (
            "https://api.deepseek.com/v1",
            "https://api.deepseek.com/v1",
            "/v1",
        ),
        (
            "https://api.deepseek.com/v1/",
            "https://api.deepseek.com/v1",
            "/v1",
        ),
        (
            "https://api.deepseek.com/v1/chat/completions",
            "https://api.deepseek.com/v1",
            "/v1",
        ),
        (
            "https://api.deepseek.com/v1/models/",
            "https://api.deepseek.com/v1",
            "/v1",
        ),
        (
            "https://api.deepseek.com/chat/completions",
            "https://api.deepseek.com/v1",
            "/v1",
        ),
        (
            "https://api.deepseek.com/v1/models/chat/completions",
            "https://api.deepseek.com/v1/models",
            "/v1/models",
        ),
        (
            "https://ark.cn-beijing.volces.com/api/v3",
            "https://ark.cn-beijing.volces.com/api/v3",
            "/api/v3",
        ),
        (
            "https://ark.cn-beijing.volces.com/api/v3/chat/completions/",
            "https://ark.cn-beijing.volces.com/api/v3",
            "/api/v3",
        ),
        (
            "https://open.bigmodel.cn/api/paas/v4/",
            "https://open.bigmodel.cn/api/paas/v4",
            "/api/paas/v4",
        ),
        (
            "https://openrouter.ai/api/v1",
            "https://openrouter.ai/api/v1",
            "/api/v1",
        ),
        (
            "https://example.com/openai/v1",
            "https://example.com/openai/v1",
            "/openai/v1",
        ),
        (
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "https://generativelanguage.googleapis.com/v1beta/openai",
            "/v1beta/openai",
        ),
        ("http://127.0.0.1:4000", "http://127.0.0.1:4000/v1", "/v1"),
        (
            "http://localhost:8000/v1/",
            "http://localhost:8000/v1",
            "/v1",
        ),
    ];

    for (raw, expected_url, expected_path) in cases {
        let (parsed, normalized, path) = normalize_custom_openai_base_url(raw)
            .unwrap_or_else(|err| panic!("normalize '{raw}': {err}"));
        assert_eq!(normalized, expected_url, "raw={raw}");
        assert_eq!(path, expected_path, "raw={raw}");
        assert_eq!(parsed.as_str(), expected_url, "raw={raw}");
        assert_eq!(
            normalize_custom_openai_base_url_str(raw).unwrap(),
            expected_url
        );
    }

    for invalid in [
        "",
        "http://api.deepseek.com/v1",
        "http://[::1]:8000/v1",
        "http://127.0.0.2:8000/v1",
        "https://user:pass@api.deepseek.com/v1",
        "https://api.deepseek.com/v1?key=abc",
        "https://api.deepseek.com/v1#frag",
        "https://api.deepseek.com/v1/../v2",
        "https://api.deepseek.com/v1\\chat",
        "ftp://api.deepseek.com/v1",
        "https://api.deepseek.com/v1 ",
    ] {
        assert!(
            matches!(
                normalize_custom_openai_base_url(invalid),
                Err(ProviderError::InvalidConfig(_))
            ),
            "expected InvalidConfig for '{invalid}'"
        );
    }
}

#[tokio::test]
async fn dialect_resolves_scoped_slugs_caches_keys_by_stamp_and_supports_keyless() {
    let store = Arc::new(CustomCountingStore::default());
    *store.stamp.lock().unwrap() = Some(stamp(1));

    let caps = ChatCompletionCapabilities {
        reasoning_text_echo_field: Some(CustomReasoningEchoField::ReasoningContent),
        reasoning_request_format: CustomReasoningRequestFormat::OpenRouterObject,
        max_tokens_field: CustomMaxTokensField::MaxCompletionTokens,
        send_stream_options_include_usage: false,
        repair_stringified_tool_args: true,
    };
    let dialect = CustomOpenAiDialect::new(
        "deepseek",
        "DeepSeek",
        Arc::clone(&store) as Arc<dyn AuthStore>,
        caps,
    );

    assert_eq!(dialect.provider_name(), "custom");
    assert_eq!(dialect.provider_display_name(), "Custom OpenAI");
    assert_eq!(dialect.completions_path(), "/chat/completions");
    assert_eq!(
        dialect.max_tokens_field(),
        MaxTokensField::MaxCompletionTokens
    );
    assert!(!dialect.send_stream_options_include_usage());
    assert_eq!(
        dialect.reasoning_request_format("deepseek-reasoner"),
        ReasoningRequestFormat::OpenRouterObject
    );
    assert_eq!(
        dialect.reasoning_text_echo_field("deepseek-reasoner"),
        Some("reasoning_content")
    );
    assert!(dialect.repair_stringified_tool_args());

    // Scoped slug resolution
    let resolved = dialect
        .resolve_model("custom--deepseek--org~smodel~c70b~ehigh")
        .unwrap();
    assert_eq!(resolved.upstream_model, "org/model:70b");
    assert_eq!(resolved.canonical_model, "org/model:70b");
    assert_eq!(resolved.effort_override, Some(RoutingEffort::High));

    assert!(matches!(
        dialect.resolve_model("custom--other--deepseek-reasoner"),
        Err(ProviderError::InvalidPath(_))
    ));
    assert!(matches!(
        dialect.resolve_model("or--openai--gpt-5"),
        Err(ProviderError::InvalidPath(_))
    ));

    // Keyless initial state caches under stamp(1)
    assert!(dialect.resolve_bearer_token().await.unwrap().is_none());
    assert!(dialect.resolve_bearer_token().await.unwrap().is_none());
    assert_eq!(store.loads.load(Ordering::SeqCst), 1);

    // Stamp change reloads updated key for matching endpoint ID
    let mut keys = BTreeMap::new();
    keys.insert("deepseek".to_string(), SecretString::new("sk-ds-live-123"));
    *store.creds.lock().unwrap() = Some(CustomEndpointsCredentials::new(keys));
    *store.stamp.lock().unwrap() = Some(stamp(2));

    let secret = dialect.resolve_bearer_token().await.unwrap().unwrap();
    assert_eq!(secret.expose(), "sk-ds-live-123");
    assert_eq!(store.loads.load(Ordering::SeqCst), 2);
    assert_eq!(
        dialect.bearer_token().unwrap().unwrap().expose(),
        "sk-ds-live-123"
    );
    assert_eq!(store.loads.load(Ordering::SeqCst), 2);

    // Stores without stamp always re-read
    *store.stamp.lock().unwrap() = None;
    assert_eq!(
        dialect
            .resolve_bearer_token()
            .await
            .unwrap()
            .unwrap()
            .expose(),
        "sk-ds-live-123"
    );
    assert_eq!(store.loads.load(Ordering::SeqCst), 3);
}

#[derive(Default)]
struct MockServerState {
    captured_paths: Mutex<Vec<String>>,
    captured_auths: Mutex<Vec<Option<String>>>,
    captured_bodies: Mutex<Vec<Value>>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_routes_keyless_loopback_and_authenticated_v3_with_reasoning_echo_and_repairs() {
    let state = Arc::new(MockServerState::default());
    let state_v1 = Arc::clone(&state);
    let state_v3 = Arc::clone(&state);

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, body: Bytes| {
                let state = Arc::clone(&state_v1);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    let is_stream = parsed
                        .get("stream")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    state
                        .captured_paths
                        .lock()
                        .unwrap()
                        .push("/v1/chat/completions".to_string());
                    state.captured_auths.lock().unwrap().push(
                        headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string),
                    );
                    state.captured_bodies.lock().unwrap().push(parsed);

                    if is_stream {
                        let sse = concat!(
                            "data: {\"id\":\"chat-v1-sse\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"search\",\"arguments\":\"{\\\"filters\\\":\\\"{\\\\\\\"lang\\\\\\\":\\\\\\\"rust\\\\\\\"}\\\"}\"}}]}}]}\n\n",
                            "data: {\"id\":\"chat-v1-sse\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap()
                    } else {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(
                                serde_json::to_vec(&json!({
                                    "id": "chat-v1-unary",
                                    "choices": [{
                                        "index": 0,
                                        "finish_reason": "stop",
                                        "message": { "role": "assistant", "content": "local ok" }
                                    }],
                                    "usage": { "prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7 }
                                }))
                                .unwrap(),
                            ))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/api/v3/chat/completions",
            post(move |headers: HeaderMap, body: Bytes| {
                let state = Arc::clone(&state_v3);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    state
                        .captured_paths
                        .lock()
                        .unwrap()
                        .push("/api/v3/chat/completions".to_string());
                    state.captured_auths.lock().unwrap().push(
                        headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string),
                    );
                    state.captured_bodies.lock().unwrap().push(parsed);

                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::to_vec(&json!({
                                "id": "chat-v3-1",
                                "choices": [{
                                    "index": 0,
                                    "finish_reason": "stop",
                                    "message": {
                                        "role": "assistant",
                                        "reasoning_content": "thought text",
                                        "content": "final answer"
                                    }
                                }],
                                "usage": { "prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20 }
                            }))
                            .unwrap(),
                        ))
                        .unwrap()
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::task::yield_now().await;

    // 1. Keyless loopback endpoint (empty path -> /v1, max_completion_tokens, repair_stringified_tool_args)
    let mut local_cfg = base_custom_config("local-vllm", "Local vLLM", &format!("http://{addr}"));
    local_cfg.capabilities = Some(ChatCompletionCapabilities {
        reasoning_text_echo_field: None,
        reasoning_request_format: CustomReasoningRequestFormat::OpenAiEffort,
        max_tokens_field: CustomMaxTokensField::MaxCompletionTokens,
        send_stream_options_include_usage: true,
        repair_stringified_tool_args: true,
    });
    let local_provider = CustomOpenAiProvider::from_config_with_api_key(&local_cfg, None).unwrap();
    assert_eq!(
        local_provider.normalized_base_url(),
        format!("http://{addr}/v1")
    );
    assert_eq!(
        local_provider.completions_url().as_str(),
        format!("http://{addr}/v1/chat/completions")
    );
    assert_eq!(
        local_provider.models_url().as_str(),
        format!("http://{addr}/v1/models")
    );
    assert_eq!(local_provider.name(), "custom");
    assert_eq!(local_provider.endpoint_id(), "local-vllm");
    assert_eq!(local_provider.endpoint_name(), "Local vLLM");
    assert!(local_provider.health_check().await.is_ok());

    let stream_req = ForwardRequest {
        path_and_query:
            "/v1beta/models/custom--local-vllm--gpt-oss-120b:streamGenerateContent?alt=sse"
                .to_string(),
        body: Bytes::from(
            serde_json::to_vec(&json!({
                "contents": [{ "role": "user", "parts": [{ "text": "search rust" }] }],
                "tools": [{
                    "functionDeclarations": [{
                        "name": "search",
                        "parameters": {
                            "type": "OBJECT",
                            "properties": {
                                "filters": {
                                    "type": "OBJECT",
                                    "properties": { "lang": { "type": "STRING" } }
                                }
                            }
                        }
                    }]
                }],
                "generationConfig": { "maxOutputTokens": 256 }
            }))
            .unwrap(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: Some("AIzaShouldNeverLeakUpstream123456".to_string()),
        conversation_id: None,
    };
    let resp = local_provider
        .stream_generate_content(stream_req)
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    let mut raw_sse = Vec::new();
    let mut stream = resp.stream;
    while let Some(chunk) = stream.next().await {
        raw_sse.extend_from_slice(&chunk.unwrap());
    }
    let sse_text = String::from_utf8(raw_sse).unwrap();
    assert!(
        sse_text.contains(r#""filters":{"lang":"rust"}"#),
        "expected stringified nested tool arg to be repaired: {sse_text}"
    );

    let unary_req = ForwardRequest {
        path_and_query: "/v1beta/models/custom--local-vllm--gpt-oss-120b:generateContent"
            .to_string(),
        body: Bytes::from(
            serde_json::to_vec(&json!({
                "contents": [{ "role": "user", "parts": [{ "text": "ping" }] }]
            }))
            .unwrap(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };
    let unary_resp = local_provider.generate_content(unary_req).await.unwrap();
    assert_eq!(unary_resp.status, 200);

    // 2. Authenticated /api/v3 endpoint with deepseek preset capabilities
    let v3_cfg = CustomEndpointConfig {
        id: "ds".to_string(),
        name: "DeepSeek".to_string(),
        base_url: format!("http://{addr}/api/v3"),
        enabled: true,
        preset: Some("deepseek".to_string()),
        enabled_models: vec!["deepseek-reasoner".to_string()],
        manual_models: vec![CustomManualModelConfig {
            id: "deepseek-reasoner".to_string(),
            display_name: Some("DeepSeek Reasoner".to_string()),
        }],
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 30,
        capabilities: None,
    };
    let v3_provider = CustomOpenAiProvider::from_config_with_api_key(
        &v3_cfg,
        Some(SecretString::new("sk-custom-secret-999")),
    )
    .unwrap();
    let debug_str = format!("{v3_provider:?}");
    assert!(!debug_str.contains("sk-custom-secret-999"));
    let list = v3_provider.list_models(None).await.unwrap();
    assert_eq!(list.models.len(), 1);
    assert_eq!(list.models[0].name, "models/custom--ds--deepseek-reasoner");
    assert_eq!(
        list.models[0].display_name.as_deref(),
        Some("DeepSeek Reasoner (DeepSeek)")
    );
    assert_eq!(list.models[0].thinking, Some(true));

    let v3_req = ForwardRequest {
        path_and_query: "/v1beta/models/custom--ds--deepseek-reasoner~ehigh:generateContent"
            .to_string(),
        body: Bytes::from(
            serde_json::to_vec(&json!({
                "contents": [
                    { "role": "user", "parts": [{ "text": "go" }] },
                    {
                        "role": "model",
                        "parts": [
                            { "thought": true, "text": "prior reasoning" },
                            { "functionCall": { "id": "call_1", "name": "ping", "args": {} } }
                        ]
                    },
                    {
                        "role": "user",
                        "parts": [{ "functionResponse": { "id": "call_1", "name": "ping", "response": { "ok": true } } }]
                    }
                ]
            }))
            .unwrap(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: Some("AIzaMustBeIgnored".to_string()),
        conversation_id: None,
    };
    let v3_resp = v3_provider.forward_gemini(v3_req).await.unwrap();
    assert_eq!(v3_resp.status, 200);

    let paths = state.captured_paths.lock().unwrap().clone();
    assert_eq!(
        paths,
        vec![
            "/v1/chat/completions",
            "/v1/chat/completions",
            "/api/v3/chat/completions"
        ]
    );
    let auths = state.captured_auths.lock().unwrap().clone();
    assert_eq!(
        auths,
        vec![None, None, Some("Bearer sk-custom-secret-999".to_string())]
    );

    let bodies = state.captured_bodies.lock().unwrap().clone();
    assert_eq!(bodies[0]["max_completion_tokens"], 256);
    assert_eq!(
        bodies[2]["messages"][1]["reasoning_content"],
        "prior reasoning"
    );
    assert_eq!(bodies[2]["reasoning_effort"], "high");

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_blocks_redirects_and_sanitizes_upstream_errors() {
    let redirect_target_hits = Arc::new(AtomicUsize::new(0));
    let target_hits_clone = Arc::clone(&redirect_target_hits);

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/redirect-target")],
                    "redirecting",
                )
                    .into_response()
            }),
        )
        .route(
            "/redirect-target",
            post(move || {
                target_hits_clone.fetch_add(1, Ordering::SeqCst);
                async { StatusCode::OK }
            }),
        )
        .route(
            "/err/chat/completions",
            post(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    serde_json::to_string(&json!({
                        "error": {
                            "message": "SENSITIVE_PROMPT_FRAGMENT_DO_NOT_LEAK",
                            "type": "server_error"
                        }
                    }))
                    .unwrap(),
                )
                    .into_response()
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::task::yield_now().await;

    let redir_cfg = base_custom_config("redir", "Redir", &format!("http://{addr}"));
    let redir_provider = CustomOpenAiProvider::from_config_with_api_key(&redir_cfg, None).unwrap();
    let req = ForwardRequest {
        path_and_query: "/v1beta/models/custom--redir--m:generateContent".to_string(),
        body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };
    let resp = redir_provider.forward_gemini(req).await.unwrap();
    assert_eq!(resp.status, 503);
    assert_eq!(redirect_target_hits.load(Ordering::SeqCst), 0);

    let err_cfg = base_custom_config("err", "Err", &format!("http://{addr}/err"));
    let err_provider = CustomOpenAiProvider::from_config_with_api_key(&err_cfg, None).unwrap();
    let err_req = ForwardRequest {
        path_and_query: "/v1beta/models/custom--err--m:generateContent".to_string(),
        body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };
    let err_resp = err_provider.forward_gemini(err_req).await.unwrap();
    assert_eq!(err_resp.status, 503);
    let mut body = Vec::new();
    let mut stream = err_resp.stream;
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.unwrap());
    }
    let text = String::from_utf8(body).unwrap();
    assert!(!text.contains("SENSITIVE_PROMPT_FRAGMENT_DO_NOT_LEAK"));

    // Connect retry once on forwarding
    let (fail_url, accepted, fail_handle) = spawn_instant_connect_fail_https_server().await;
    let retry_cfg = base_custom_config("retry", "Retry", &fail_url);
    let retry_provider = CustomOpenAiProvider::from_config_with_api_key(&retry_cfg, None)
        .unwrap()
        .with_connect_retry_delay(Duration::from_millis(5));
    let retry_req = ForwardRequest {
        path_and_query: "/v1beta/models/custom--retry--m:generateContent".to_string(),
        body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };
    let retry_err = retry_provider.forward_gemini(retry_req).await.unwrap_err();
    assert!(matches!(retry_err, ProviderError::Upstream(_)));
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    fail_handle.abort();

    server.abort();
}

#[test]
fn discovery_parses_all_shapes_filters_non_chat_dedups_and_caps_512() {
    // 1. `{ "data": [...] }`
    let data_json = serde_json::to_vec(&json!({
        "data": [
            { "id": "deepseek-chat", "context_length": 128000 },
            { "id": "deepseek-reasoner", "display_name": "DeepSeek R1", "context_window": 64000 },
            { "id": "deepseek-chat" },
            { "id": "text-embedding-3-large" },
            { "id": "my-embed-v1" },
            { "id": "whisper-1" },
            { "id": "tts-1-hd" },
            { "id": "dall-e-3" },
            { "id": "omni-moderation-latest" },
            { "id": "bge-reranker-v2" },
            { "id": "text-similarity-ada-001" },
            { "id": "babbage-002" },
            { "id": "davinci-002" },
            { "id": "bad/../model" }
        ]
    }))
    .unwrap();
    let parsed_data = parse_custom_models_response("ds", &data_json).unwrap();
    assert_eq!(
        parsed_data,
        vec![
            DiscoveredCustomModel {
                id: "deepseek-chat".to_string(),
                display_name: None,
                context_window: Some(128_000),
                max_output_tokens: None,
                supports_images: None,
                effort_levels: Vec::new(),
                default_effort: None,
            },
            DiscoveredCustomModel {
                id: "deepseek-reasoner".to_string(),
                display_name: Some("DeepSeek R1".to_string()),
                context_window: Some(64_000),
                max_output_tokens: None,
                supports_images: None,
                effort_levels: Vec::new(),
                default_effort: None,
            },
        ]
    );

    // 2. `{ "models": [...] }`
    let models_json = serde_json::to_vec(&json!({
        "models": [
            { "name": "qwen-plus", "displayName": "Qwen Plus", "max_model_len": 32768 }
        ]
    }))
    .unwrap();
    let parsed_models = parse_custom_models_response("qwen", &models_json).unwrap();
    assert_eq!(
        parsed_models,
        vec![DiscoveredCustomModel {
            id: "qwen-plus".to_string(),
            display_name: Some("Qwen Plus".to_string()),
            context_window: Some(32_768),
            max_output_tokens: None,
            supports_images: None,
            effort_levels: Vec::new(),
            default_effort: None,
        }]
    );

    // 3. Top-level array of strings & objects + cap at 512
    let mut big_list: Vec<Value> = vec![Value::String("llama-3.3-70b".to_string())];
    for i in 0..600 {
        big_list.push(json!({ "id": format!("model-{i:04}") }));
    }
    let array_json = serde_json::to_vec(&big_list).unwrap();
    let parsed_arr = parse_custom_models_response("vllm", &array_json).unwrap();
    assert_eq!(parsed_arr.len(), MAX_DISCOVERED_CUSTOM_MODELS);
    assert_eq!(parsed_arr[0].id, "llama-3.3-70b");

    // 4. Unrecognized schemas return None
    assert!(parse_custom_models_response("ds", br#"{"ok":true}"#).is_none());
    assert!(parse_custom_models_response("ds", b"<html>not json</html>").is_none());

    // 5. DeepSeek-style full metadata (context_window, max_output_tokens, input_modalities, effort)
    let deepseek_payload = serde_json::to_vec(&json!({
        "object": "list",
        "data": [
            {
                "id": "deepseek-flash",
                "name": "DeepSeek-V4.1-Flash",
                "context_window": 1048576,
                "max_output_tokens": 393216,
                "input_modalities": ["text", "image"],
                "effort": {
                    "supported_levels": ["low", "high", "max"],
                    "default_level": "high"
                }
            },
            {
                "id": "deepseek-v4-pro",
                "name": "DeepSeek-V4-Pro",
                "context_window": 1048576,
                "max_output_tokens": 393216,
                "input_modalities": ["text"],
                "effort": {
                    "supported_levels": ["low", "high", "max", "high"],
                    "default_level": "high"
                }
            }
        ]
    }))
    .unwrap();
    let ds_models = parse_custom_models_response("deepseek", &deepseek_payload).unwrap();
    assert_eq!(ds_models.len(), 2);
    assert_eq!(ds_models[0].id, "deepseek-flash");
    assert_eq!(
        ds_models[0].display_name.as_deref(),
        Some("DeepSeek-V4.1-Flash")
    );
    assert_eq!(ds_models[0].context_window, Some(1_048_576));
    assert_eq!(ds_models[0].max_output_tokens, Some(393_216));
    assert_eq!(ds_models[0].supports_images, Some(true));
    assert_eq!(
        ds_models[0].effort_levels,
        vec![RoutingEffort::Low, RoutingEffort::High, RoutingEffort::Max]
    );
    assert_eq!(ds_models[0].default_effort, Some(RoutingEffort::High));
    assert_eq!(ds_models[1].supports_images, Some(false));
    assert_eq!(
        ds_models[1].effort_levels,
        vec![RoutingEffort::Low, RoutingEffort::High, RoutingEffort::Max]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_handles_statuses_unrecognized_200_oversized_redirects_and_connect_retry() {
    let app = Router::new()
        .route(
            "/ok/v1/models",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer sk-discover-key" {
                    return (StatusCode::UNAUTHORIZED, "SECRET_AUTH_LEAK").into_response();
                }
                (
                    StatusCode::OK,
                    serde_json::to_string(&json!({
                        "data": [
                            { "id": "deepseek-chat" },
                            { "id": "text-embedding-ada-002" }
                        ]
                    }))
                    .unwrap(),
                )
                    .into_response()
            }),
        )
        .route(
            "/weird/v1/models",
            get(|| async { (StatusCode::OK, r#"{"status":"ready"}"#) }),
        )
        .route(
            "/nomodels/v1/models",
            get(|| async { (StatusCode::NOT_FOUND, "NOT_FOUND_RAW_BODY") }),
        )
        .route(
            "/nomethod/v1/models",
            get(|| async { (StatusCode::METHOD_NOT_ALLOWED, "METHOD_NOT_ALLOWED_RAW") }),
        )
        .route(
            "/unimpl/v1/models",
            get(|| async { (StatusCode::NOT_IMPLEMENTED, "NOT_IMPLEMENTED_RAW") }),
        )
        .route(
            "/forbidden/v1/models",
            get(|| async { (StatusCode::FORBIDDEN, "FORBIDDEN_SECRET_UPSTREAM_TEXT") }),
        )
        .route(
            "/server-err/v1/models",
            get(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "STACK_TRACE_SECRET_UPSTREAM_TEXT",
                )
            }),
        )
        .route(
            "/oversized/v1/models",
            get(|| async {
                let big = "x".repeat(MAX_CUSTOM_DISCOVERY_BODY_BYTES + 1024);
                (StatusCode::OK, big)
            }),
        )
        .route(
            "/redir/v1/models",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/ok/v1/models")],
                    "REDIRECT_RAW",
                )
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::task::yield_now().await;

    let wake = Arc::new(WakeDetector::new());
    let key = SecretString::new("sk-discover-key");

    // Valid discovery
    let ok = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/ok/v1"),
        Some(&key),
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(ok.supported);
    assert_eq!(ok.normalized_base_url, format!("http://{addr}/ok/v1"));
    assert_eq!(ok.models.len(), 1);
    assert_eq!(ok.models[0].id, "deepseek-chat");

    // Unrecognized 200 -> supported: false
    let weird = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/weird/v1"),
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(!weird.supported);
    assert!(weird.models.is_empty());
    assert!(weird.message.is_some());

    // 404 / 405 / 501 -> non-blocking supported: false
    for path in ["/nomodels/v1", "/nomethod/v1", "/unimpl/v1"] {
        let out = discover_custom_endpoint_models_with_retry_delay(
            "ds",
            &format!("http://{addr}{path}"),
            None,
            Duration::from_secs(5),
            Arc::clone(&wake),
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert!(!out.supported, "path={path}");
        assert!(out.models.is_empty());
        assert!(out.message.is_some());
    }

    // 401 / 403 -> AuthExpired without leaking raw upstream body
    let err_401 = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/ok/v1"),
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap_err();
    assert!(matches!(err_401, ProviderError::AuthExpired(_)));
    assert!(err_401.to_string().contains("401"));
    assert!(!err_401.to_string().contains("SECRET_AUTH_LEAK"));

    let err_403 = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/forbidden/v1"),
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap_err();
    assert!(matches!(err_403, ProviderError::AuthExpired(_)));
    assert!(err_403.to_string().contains("403"));
    assert!(
        !err_403
            .to_string()
            .contains("FORBIDDEN_SECRET_UPSTREAM_TEXT")
    );

    // 500 -> Upstream without leaking raw upstream body
    let err_500 = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/server-err/v1"),
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap_err();
    assert!(matches!(err_500, ProviderError::Upstream(_)));
    assert!(err_500.to_string().contains("500"));
    assert!(
        !err_500
            .to_string()
            .contains("STACK_TRACE_SECRET_UPSTREAM_TEXT")
    );

    // Oversized > 2 MiB fails closed
    let err_big = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/oversized/v1"),
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap_err();
    assert!(matches!(err_big, ProviderError::Upstream(_)));

    // Redirect blocked
    let err_redir = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/redir/v1"),
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap_err();
    assert!(matches!(err_redir, ProviderError::Upstream(_)));
    assert!(err_redir.to_string().contains("302"));
    assert!(!err_redir.to_string().contains("REDIRECT_RAW"));

    // Connect retry once on instant-fail TLS server
    let (fail_url, accepted, fail_handle) = spawn_instant_connect_fail_https_server().await;
    let err_conn = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &fail_url,
        None,
        Duration::from_secs(5),
        wake,
        Duration::from_millis(5),
    )
    .await
    .unwrap_err();
    assert!(matches!(err_conn, ProviderError::Upstream(_)));
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    fail_handle.abort();

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_connection_covers_models_ok_404_fallback_probe_and_sanitized_failures() {
    let app = Router::new()
        .route(
            "/ok/v1/models",
            get(|| async {
                (
                    StatusCode::OK,
                    serde_json::to_string(&json!({
                        "data": [
                            { "id": "deepseek-chat" },
                            { "id": "deepseek-reasoner" }
                        ]
                    }))
                    .unwrap(),
                )
            }),
        )
        .route(
            "/no-models-ok/v1/models",
            get(|| async { (StatusCode::NOT_FOUND, "NO_MODELS_RAW") }),
        )
        .route(
            "/no-models-ok/v1/chat/completions",
            post(|body: Bytes| async move {
                let parsed: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(parsed["model"], "deepseek-chat");
                assert_eq!(parsed["max_tokens"], 1);
                assert_eq!(parsed["stream"], false);
                (
                    StatusCode::OK,
                    serde_json::to_string(&json!({
                        "id": "probe-1",
                        "choices": [{ "index": 0, "finish_reason": "length", "message": { "role": "assistant", "content": "hi" } }]
                    }))
                    .unwrap(),
                )
            }),
        )
        .route(
            "/no-models-bad-probe/v1/models",
            get(|| async { (StatusCode::METHOD_NOT_ALLOWED, "NO_LIST") }),
        )
        .route(
            "/no-models-bad-probe/v1/chat/completions",
            post(|| async { (StatusCode::BAD_REQUEST, "SECRET_PROBE_ERROR_BODY") }),
        )
        .route(
            "/auth-fail/v1/models",
            get(|| async { (StatusCode::UNAUTHORIZED, "SECRET_AUTH_ERROR_BODY") }),
        )
        .route(
            "/server-fail/v1/models",
            get(|| async { (StatusCode::BAD_GATEWAY, "SECRET_502_ERROR_BODY") }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::task::yield_now().await;

    let wake = Arc::new(WakeDetector::new());

    // 1. /models 200
    let ok = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/ok/v1"),
        None,
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(ok.ok);
    assert!(ok.discovery_supported);
    assert_eq!(ok.models_found, 2);
    assert_eq!(ok.message, "Connected · 2 models found");
    assert!(ok.latency_ms.is_some());

    // 2. /models 404 without probe_model -> non-blocking reachable
    let no_probe = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/no-models-ok/v1"),
        None,
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(no_probe.ok);
    assert!(!no_probe.discovery_supported);
    assert_eq!(
        no_probe.message,
        "Endpoint reachable, /models unsupported — add models manually"
    );

    // 3. /models 404 with probe_model -> chat probe succeeds
    let with_probe = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/no-models-ok/v1"),
        None,
        Some("deepseek-chat"),
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(with_probe.ok);
    assert!(!with_probe.discovery_supported);
    assert_eq!(
        with_probe.message,
        "Connected · /models unsupported (chat probe succeeded)"
    );

    // 4. /models 405 with failing chat probe -> ok: false, sanitized HTTP 400 (no raw body leak)
    let bad_probe = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/no-models-bad-probe/v1"),
        None,
        Some("missing-model"),
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(!bad_probe.ok);
    assert!(bad_probe.message.contains("400"));
    assert!(!bad_probe.message.contains("SECRET_PROBE_ERROR_BODY"));

    // 5. /models 401 and 502 -> ok: false, sanitized messages (no raw body leak)
    let auth_fail = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/auth-fail/v1"),
        None,
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(!auth_fail.ok);
    assert!(auth_fail.message.contains("401"));
    assert!(!auth_fail.message.contains("SECRET_AUTH_ERROR_BODY"));

    let server_fail = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/server-fail/v1"),
        None,
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(!server_fail.ok);
    assert!(server_fail.message.contains("502"));
    assert!(!server_fail.message.contains("SECRET_502_ERROR_BODY"));

    // 6. Connect failure -> ok: false, retried once
    let (fail_url, accepted, fail_handle) = spawn_instant_connect_fail_https_server().await;
    let conn_fail = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &fail_url,
        None,
        None,
        Duration::from_secs(5),
        wake,
        Duration::from_millis(5),
    )
    .await
    .unwrap();
    assert!(!conn_fail.ok);
    assert!(conn_fail.latency_ms.is_none());
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    fail_handle.abort();

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_normalization_and_provider_urls_cover_canonical_gateways_and_reject_s3_violations() {
    let cases = [
        (
            "https://api.deepseek.com",
            "https://api.deepseek.com/v1/chat/completions",
            "https://api.deepseek.com/v1/models",
        ),
        (
            "https://ark.cn-beijing.volces.com/api/v3",
            "https://ark.cn-beijing.volces.com/api/v3/chat/completions",
            "https://ark.cn-beijing.volces.com/api/v3/models",
        ),
        (
            "https://open.bigmodel.cn/api/paas/v4",
            "https://open.bigmodel.cn/api/paas/v4/chat/completions",
            "https://open.bigmodel.cn/api/paas/v4/models",
        ),
        (
            "https://xllm.app/v1/chat/completions",
            "https://xllm.app/v1/chat/completions",
            "https://xllm.app/v1/models",
        ),
        (
            "http://127.0.0.1:20128/v1",
            "http://127.0.0.1:20128/v1/chat/completions",
            "http://127.0.0.1:20128/v1/models",
        ),
    ];

    for (raw, expected_completions, expected_models) in cases {
        let cfg = base_custom_config("gw", "Gateway", raw);
        let provider = CustomOpenAiProvider::from_config_with_api_key(&cfg, None)
            .unwrap_or_else(|err| panic!("provider for '{raw}': {err}"));
        assert_eq!(provider.completions_url().as_str(), expected_completions);
        assert_eq!(provider.models_url().as_str(), expected_models);
    }

    let wake = Arc::new(WakeDetector::new());
    for rejected in [
        "http://api.deepseek.com/v1",
        "http://ark.cn-beijing.volces.com/api/v3",
        "http://[::1]:20128/v1",
        "http://[::1]/v1",
    ] {
        let cfg = base_custom_config("bad", "Bad", rejected);
        assert!(
            matches!(
                CustomOpenAiProvider::from_config_with_api_key(&cfg, None),
                Err(ProviderError::InvalidConfig(_))
            ),
            "provider must reject '{rejected}'"
        );
        assert!(
            matches!(
                discover_custom_endpoint_models_with_retry_delay(
                    "bad",
                    rejected,
                    None,
                    Duration::from_secs(2),
                    Arc::clone(&wake),
                    Duration::ZERO,
                )
                .await,
                Err(ProviderError::InvalidConfig(_))
            ),
            "discovery must reject '{rejected}'"
        );
        assert!(
            matches!(
                test_custom_endpoint_connection_with_retry_delay(
                    "bad",
                    rejected,
                    None,
                    None,
                    Duration::from_secs(2),
                    Arc::clone(&wake),
                    Duration::ZERO,
                )
                .await,
                Err(ProviderError::InvalidConfig(_))
            ),
            "test_connection must reject '{rejected}'"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_and_test_block_redirects_sanitize_errors_and_skip_invalid_models() {
    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let redirect_hits_srv = Arc::clone(&redirect_hits);

    let app = Router::new()
        .route(
            "/redir/v1/models",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/redirect-target")],
                    "REDIRECT_SECRET_BODY",
                )
            }),
        )
        .route(
            "/probe-redir/v1/models",
            get(|| async { (StatusCode::NOT_FOUND, "NO_MODELS") }),
        )
        .route(
            "/probe-redir/v1/chat/completions",
            post(|| async {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/redirect-target")],
                    "PROBE_REDIRECT_SECRET_BODY",
                )
            }),
        )
        .route(
            "/redirect-target",
            get({
                let hits = Arc::clone(&redirect_hits_srv);
                move || {
                    hits.fetch_add(1, Ordering::SeqCst);
                    async { (StatusCode::OK, r#"{"data":[{"id":"should-never-reach"}]}"#) }
                }
            })
            .post(move || {
                redirect_hits_srv.fetch_add(1, Ordering::SeqCst);
                async { (StatusCode::OK, "{}") }
            }),
        )
        .route(
            "/echo-500/v1/models",
            get(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({
                        "error": {
                            "message": "sk-secret-key-999 prompt=USER_PROMPT_DO_NOT_ECHO"
                        }
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/probe-500/v1/models",
            get(|| async { (StatusCode::NOT_FOUND, "not found") }),
        )
        .route(
            "/probe-500/v1/chat/completions",
            post(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "sk-secret-key-999 USER_PROMPT_DO_NOT_ECHO",
                )
            }),
        )
        .route(
            "/html-200/v1/models",
            get(|| async {
                (
                    StatusCode::OK,
                    "<!DOCTYPE html><html><body>SECRET_HTML_BANNER</body></html>",
                )
            }),
        )
        .route(
            "/mixed/v1/models",
            get(|| async {
                let over_long_id = "m".repeat(129);
                let over_slug_id = "/".repeat(120);
                (
                    StatusCode::OK,
                    serde_json::to_string(&json!({
                        "data": [
                            { "id": "deepseek-chat" },
                            { "id": "bad model space" },
                            { "id": "bad\ncontrol" },
                            { "id": "bad/../dotdot" },
                            { "id": "bad?query=1" },
                            { "id": "bad#frag" },
                            { "id": "bad%20pct" },
                            { "id": "bad;semi" },
                            { "id": "bad\\slash" },
                            { "id": "." },
                            { "id": "" },
                            { "id": over_long_id },
                            { "id": over_slug_id },
                            { "id": "TTS-1" },
                            { "id": "gpt-4o-mini-tts" },
                            { "id": "cohere/rerank-v3.5" },
                            { "id": "whisper-large-v3" },
                            { "id": "text-embedding-3-small" },
                            { "id": "dall-e-3" },
                            { "id": "omni-moderation-latest" },
                            123,
                            null,
                            { "id": "qwen3-235b-a22b" }
                        ]
                    }))
                    .unwrap(),
                )
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    tokio::task::yield_now().await;

    let wake = Arc::new(WakeDetector::new());

    // 1. 302 redirects blocked in test_custom_endpoint_connection (both /models and probe fallback)
    let redir_models = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/redir/v1"),
        None,
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(!redir_models.ok);
    assert!(redir_models.message.contains("302"));
    assert!(!redir_models.message.contains("REDIRECT_SECRET_BODY"));

    let redir_probe = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/probe-redir/v1"),
        None,
        Some("deepseek-chat"),
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(!redir_probe.ok);
    assert!(redir_probe.message.contains("302"));
    assert!(!redir_probe.message.contains("PROBE_REDIRECT_SECRET_BODY"));
    assert_eq!(redirect_hits.load(Ordering::SeqCst), 0);

    // 2. 500 error bodies echoing secret/prompt are sanitized in test_custom_endpoint_connection
    for path in ["/echo-500/v1", "/probe-500/v1"] {
        let outcome = test_custom_endpoint_connection_with_retry_delay(
            "ds",
            &format!("http://{addr}{path}"),
            None,
            Some("deepseek-chat"),
            Duration::from_secs(5),
            Arc::clone(&wake),
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert!(!outcome.ok, "path={path}");
        assert!(outcome.message.contains("500"), "path={path}");
        assert!(!outcome.message.contains("sk-secret-key-999"));
        assert!(!outcome.message.contains("USER_PROMPT_DO_NOT_ECHO"));
    }

    // 3. Non-JSON 200 HTML response degrades gracefully without reflecting HTML
    let html_disc = discover_custom_endpoint_models_with_retry_delay(
        "ds",
        &format!("http://{addr}/html-200/v1"),
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(!html_disc.supported);
    assert!(html_disc.models.is_empty());
    assert!(
        !html_disc
            .message
            .as_deref()
            .unwrap_or("")
            .contains("SECRET_HTML_BANNER")
    );

    let html_test = test_custom_endpoint_connection_with_retry_delay(
        "ds",
        &format!("http://{addr}/html-200/v1"),
        None,
        None,
        Duration::from_secs(5),
        Arc::clone(&wake),
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(html_test.ok);
    assert!(!html_test.discovery_supported);
    assert!(!html_test.message.contains("SECRET_HTML_BANNER"));

    // 4. Invalid model IDs and non-chat models are skipped safely while valid models remain
    let mixed = discover_custom_endpoint_models_with_retry_delay(
        "a-long-endpoint-id-for-slug-test",
        &format!("http://{addr}/mixed/v1"),
        None,
        Duration::from_secs(5),
        wake,
        Duration::ZERO,
    )
    .await
    .unwrap();
    assert!(mixed.supported);
    let ids: Vec<&str> = mixed.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["deepseek-chat", "qwen3-235b-a22b"]);

    server.abort();
}

#[test]
fn custom_openai_session_id_header_default_custom_and_disabled() {
    use http::header::HeaderName;

    let make_req = |conv_id: Option<&str>| ForwardRequest {
        path_and_query: "/v1beta/models/custom--ds--deepseek-chat:generateContent".to_string(),
        body: bytes::Bytes::from_static(br#"{}"#),
        content_type: None,
        api_key_override: None,
        conversation_id: conv_id.map(str::to_string),
    };

    let default_dialect = CustomOpenAiDialect::new(
        "ds",
        "DeepSeek",
        Arc::new(MemoryAuthStore::default()),
        ChatCompletionCapabilities::generic_defaults(),
    )
    .with_session_id_header(Some(HeaderName::from_static("x-session-id")));
    let hdrs = default_dialect.request_headers(&make_req(Some("conv-123_ab")));
    assert_eq!(hdrs.len(), 1);
    assert_eq!(hdrs[0].0.as_str(), "x-session-id");
    assert_eq!(hdrs[0].1.to_str().unwrap(), "conv-123_ab");

    // Absent conversation_id falls back to a random agyc- UUID header value
    let fallback = default_dialect.request_headers(&make_req(None));
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].0.as_str(), "x-session-id");
    assert!(fallback[0].1.to_str().unwrap().starts_with("agyc-"));

    // Custom header name (e.g. OpenCode Go)
    let custom_dialect = default_dialect
        .clone()
        .with_session_id_header(Some(HeaderName::from_static("x-opencode-session")));
    let custom_hdrs = custom_dialect.request_headers(&make_req(Some("conv-42")));
    assert_eq!(custom_hdrs.len(), 1);
    assert_eq!(custom_hdrs[0].0.as_str(), "x-opencode-session");
    assert_eq!(custom_hdrs[0].1.to_str().unwrap(), "conv-42");

    // Disabled (`None`) sends no session header
    let disabled_dialect = default_dialect.with_session_id_header(None);
    assert!(
        disabled_dialect
            .request_headers(&make_req(Some("conv-42")))
            .is_empty()
    );
}

#[test]
fn discovery_parses_magpie_payload_and_all_declarative_schema_fallback_tiers() {
    // 1. Sanitized Magpie / Codex-style gateway payload from GitHub #445
    let magpie_payload = serde_json::to_vec(&json!({
        "data": [
            {
                "id": "example/reasoning-model",
                "display_name": "Example Reasoning Model",
                "context_window": 272000,
                "max_output_tokens": 128000,
                "modalities": {
                    "input": ["text", "image"]
                },
                "reasoning": true,
                "reasoning_levels": ["low", "medium", "high", "xhigh", "max"],
                "supported_parameters": ["tools", "tool_choice", "reasoning"],
                "supported_reasoning_levels": [
                    { "effort": "low" },
                    { "effort": "medium" },
                    { "effort": "high" },
                    { "effort": "xhigh" },
                    { "effort": "max" }
                ]
            }
        ]
    }))
    .unwrap();
    let magpie = parse_custom_models_response("magpie", &magpie_payload).unwrap();
    assert_eq!(
        magpie,
        vec![DiscoveredCustomModel {
            id: "example/reasoning-model".to_string(),
            display_name: Some("Example Reasoning Model".to_string()),
            context_window: Some(272_000),
            max_output_tokens: Some(128_000),
            supports_images: Some(true),
            effort_levels: vec![
                RoutingEffort::Low,
                RoutingEffort::Medium,
                RoutingEffort::High,
                RoutingEffort::XHigh,
                RoutingEffort::Max,
            ],
            default_effort: None,
        }]
    );

    // 2. Envelope edge cases: `data: []` is authoritative empty catalog; `data: null` falls through to `models`
    let empty_data = serde_json::to_vec(&json!({
        "data": [],
        "models": [{ "id": "should-not-be-read" }]
    }))
    .unwrap();
    assert_eq!(
        parse_custom_models_response("gw", &empty_data),
        Some(vec![])
    );

    let null_data = serde_json::to_vec(&json!({
        "data": null,
        "models": [{ "id": "from-models-fallback" }]
    }))
    .unwrap();
    let from_models = parse_custom_models_response("gw", &null_data).unwrap();
    assert_eq!(from_models.len(), 1);
    assert_eq!(from_models[0].id, "from-models-fallback");

    // 3. `supports_images` precedence, MIME variants, blank-string fallthrough, and bare `image/` rejection
    let modalities_payload = serde_json::to_vec(&json!({
        "data": [
            {
                // Authoritative tier 1 (`["text"]`) stops with Some(false) even when lower tiers include image
                "id": "mod-tier1-false",
                "input_modalities": ["text"],
                "architecture": { "input_modalities": ["text", "image"] },
                "modalities": { "input": ["image/png"] }
            },
            {
                // Tier 1 blank/non-string falls through to tier 2 (`architecture.input_modalities`)
                "id": "mod-tier2-mime",
                "input_modalities": ["", "   ", null, 123],
                "architecture": { "input_modalities": ["text", "  IMAGE/PNG  "] },
                "modalities": { "input": ["text"] }
            },
            {
                // Tiers 1 & 2 empty -> falls through to tier 3 (`modalities.input`) with `image/*`
                "id": "mod-tier3-wildcard",
                "input_modalities": [],
                "architecture": { "input_modalities": ["  "] },
                "modalities": { "input": ["text", "image/*"] }
            },
            {
                // Bare `image/` and `image-generation` are NOT image modalities -> Some(false)
                "id": "mod-bare-slash-rejected",
                "modalities": { "input": ["text", "image/", "image-generation"] }
            },
            {
                // All tiers empty/invalid -> None
                "id": "mod-all-empty",
                "input_modalities": [],
                "architecture": { "input_modalities": [null] },
                "modalities": { "input": [""] }
            }
        ]
    }))
    .unwrap();
    let mods = parse_custom_models_response("gw", &modalities_payload).unwrap();
    assert_eq!(mods[0].supports_images, Some(false));
    assert_eq!(mods[1].supports_images, Some(true));
    assert_eq!(mods[2].supports_images, Some(true));
    assert_eq!(mods[3].supports_images, Some(false));
    assert_eq!(mods[4].supports_images, None);

    // 4. `effort_levels` and `default_effort` precedence, mixed object/string entries, unknown filtering, dedup, and fallthrough
    let effort_payload = serde_json::to_vec(&json!({
        "data": [
            {
                // Tier 1 `effort.supported_levels` overrides lower tiers; tier 1 `effort.default_level` wins
                "id": "eff-tier1",
                "effort": { "supported_levels": ["low", "high"], "default_level": "low" },
                "supported_reasoning_efforts": ["medium"],
                "reasoning_levels": ["max"],
                "default_reasoning_effort": "high"
            },
            {
                // Tier 1 empty/unknown falls through to tier 2 `supported_reasoning_efforts`;
                // `effort.default_level` not in resolved levels falls through to `default_reasoning_effort`
                "id": "eff-tier2",
                "effort": { "supported_levels": ["auto", "invalid"], "default_level": "max" },
                "supported_reasoning_efforts": ["minimal", "MEDIUM", "minimal"],
                "reasoning_levels": ["high"],
                "default_reasoning_effort": "medium",
                "default_reasoning_level": "minimal"
            },
            {
                // Tiers 1 & 2 empty -> falls through to tier 3 `reasoning_levels`;
                // `default_reasoning_effort` unparseable -> falls through to `default_reasoning_level`
                "id": "eff-tier3",
                "effort": { "supported_levels": [] },
                "supported_reasoning_efforts": [],
                "reasoning_levels": ["  LOW ", "xhigh", "unknown", "low"],
                "default_reasoning_effort": "auto",
                "default_reasoning_level": "XHIGH"
            },
            {
                // Tiers 1-3 absent/empty -> falls through to tier 4 `supported_reasoning_levels`
                // with mixed `{ "effort": ... }` objects (extra fields ignored) + bare strings + dedup
                "id": "eff-tier4-mixed",
                "reasoning_levels": ["unknown"],
                "supported_reasoning_levels": [
                    { "effort": "low", "description": "fast" },
                    "HIGH",
                    { "effort": "low" },
                    { "effort": "auto" },
                    { "missing_key": "medium" },
                    42,
                    "max"
                ],
                "default_reasoning_level": "high"
            },
            {
                // Empty resolved `effort_levels` forces `default_effort` to None
                "id": "eff-empty",
                "supported_reasoning_levels": [{ "effort": "unsupported" }],
                "effort": { "default_level": "high" },
                "default_reasoning_effort": "high",
                "default_reasoning_level": "high"
            }
        ]
    }))
    .unwrap();
    let effs = parse_custom_models_response("gw", &effort_payload).unwrap();
    assert_eq!(
        effs[0].effort_levels,
        vec![RoutingEffort::Low, RoutingEffort::High]
    );
    assert_eq!(effs[0].default_effort, Some(RoutingEffort::Low));

    assert_eq!(
        effs[1].effort_levels,
        vec![RoutingEffort::Minimal, RoutingEffort::Medium]
    );
    assert_eq!(effs[1].default_effort, Some(RoutingEffort::Medium));

    assert_eq!(
        effs[2].effort_levels,
        vec![RoutingEffort::Low, RoutingEffort::XHigh]
    );
    assert_eq!(effs[2].default_effort, Some(RoutingEffort::XHigh));

    assert_eq!(
        effs[3].effort_levels,
        vec![RoutingEffort::Low, RoutingEffort::High, RoutingEffort::Max]
    );
    assert_eq!(effs[3].default_effort, Some(RoutingEffort::High));

    assert!(effs[4].effort_levels.is_empty());
    assert_eq!(effs[4].default_effort, None);

    // 5. Numeric & string per-candidate validation + models.dev / OpenCode `limit.{context,output}` lowest-priority fallback
    let limits_payload = serde_json::to_vec(&json!({
        "data": [
            {
                // `id: ""` falls through to `name`; `display_name: null` falls through to `displayName`;
                // `context_window: 0` and `context_length: null` fall through to `limit.context`;
                // `max_output_tokens: 999999999` (out of range) falls through to `limit.output`
                "id": "   ",
                "name": "opencode-model",
                "display_name": null,
                "displayName": "OpenCode Model",
                "context_window": 0,
                "context_length": null,
                "max_context_length": "128000",
                "max_model_len": -1,
                "max_output_tokens": 200_000_000,
                "max_completion_tokens": 0,
                "top_provider": { "max_completion_tokens": null },
                "limit": { "context": 200_000, "output": 64_000 },
                "modalities": { "input": ["text", "image/jpeg"] }
            },
            {
                // Higher-priority `top_provider.max_completion_tokens` and `max_model_len` beat `limit.*`
                "id": "precedence-model",
                "max_model_len": 131_072,
                "top_provider": { "max_completion_tokens": 16_384 },
                "limit": { "context": 999_999, "output": 99_999 }
            }
        ]
    }))
    .unwrap();
    let lims = parse_custom_models_response("oc", &limits_payload).unwrap();
    assert_eq!(lims[0].id, "opencode-model");
    assert_eq!(lims[0].display_name.as_deref(), Some("OpenCode Model"));
    assert_eq!(lims[0].context_window, Some(200_000));
    assert_eq!(lims[0].max_output_tokens, Some(64_000));
    assert_eq!(lims[0].supports_images, Some(true));

    assert_eq!(lims[1].id, "precedence-model");
    assert_eq!(lims[1].context_window, Some(131_072));
    assert_eq!(lims[1].max_output_tokens, Some(16_384));
}
