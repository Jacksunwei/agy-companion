use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::routing::post;
use companion_core::{
    AuthStore, ChatCompletionCapabilities, Config, CustomEndpointConfig, CustomManualModelConfig,
    CustomReasoningEchoField, CustomReasoningRequestFormat, FileAuthStore, SecretString,
    TelemetrySource, UsageEvent, UsageSink,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::*;

#[derive(Default)]
struct RecordingUsageSink {
    events: Mutex<Vec<UsageEvent>>,
}

impl UsageSink for RecordingUsageSink {
    fn record(&self, event: UsageEvent) {
        self.events.lock().unwrap().push(event);
    }
}

impl RecordingUsageSink {
    fn snapshot(&self) -> Vec<UsageEvent> {
        self.events.lock().unwrap().clone()
    }
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn state_for(cfg: Config, tmp: &TempDir) -> (ProxyState, FileAuthStore, Arc<RecordingUsageSink>) {
    let config_path = tmp.path().join("config.json");
    cfg.save_secure(&config_path).unwrap();
    let sink = Arc::new(RecordingUsageSink::default());
    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::clone(&sink) as Arc<dyn UsageSink>,
        ProxyStateOptions {
            config_path: Some(config_path.clone()),
            env_fallback: false,
            ..Default::default()
        },
    )
    .unwrap();
    (
        state,
        FileAuthStore::for_config_path(&config_path).unwrap(),
        sink,
    )
}

async fn body_json(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_openai_routes_multi_endpoint_with_and_without_key_and_records_usage() {
    #[derive(Clone, Debug)]
    struct SeenCall {
        auth: Option<String>,
        body: Value,
    }

    let deepseek_seen: Arc<Mutex<Vec<SeenCall>>> = Arc::default();
    let deepseek_seen_srv = Arc::clone(&deepseek_seen);
    let deepseek_upstream = serve(Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, body: Bytes| {
            let seen = Arc::clone(&deepseek_seen_srv);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let parsed: Value = serde_json::from_slice(&body).unwrap();
                seen.lock().unwrap().push(SeenCall { auth, body: parsed });
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    concat!(
                        "data: {\"id\":\"chatcmpl-ds-1\",\"choices\":[{\"delta\":{\"reasoning_content\":\"plan\",\"content\":\"done\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-ds-1\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":30,\"prompt_tokens_details\":{\"cached_tokens\":40},\"completion_tokens_details\":{\"reasoning_tokens\":12}}}\n\n",
                        "data: [DONE]\n\n"
                    ),
                )
            }
        }),
    ))
    .await;

    let vllm_seen: Arc<Mutex<Vec<SeenCall>>> = Arc::default();
    let vllm_seen_srv = Arc::clone(&vllm_seen);
    let vllm_upstream = serve(Router::new().route(
        "/api/v3/chat/completions",
        post(move |headers: HeaderMap, body: Bytes| {
            let seen = Arc::clone(&vllm_seen_srv);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let parsed: Value = serde_json::from_slice(&body).unwrap();
                seen.lock().unwrap().push(SeenCall { auth, body: parsed });
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "id": "chatcmpl-vllm-1",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "local-ok" },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 50,
                            "completion_tokens": 10
                        }
                    })
                    .to_string(),
                )
            }
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.providers.custom_endpoints = vec![
        CustomEndpointConfig {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            base_url: format!("{deepseek_upstream}/v1"),
            enabled: true,
            preset: Some("deepseek".to_string()),
            enabled_models: vec!["deepseek-reasoner".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
        CustomEndpointConfig {
            id: "vllm".to_string(),
            name: "Local vLLM".to_string(),
            base_url: format!("{vllm_upstream}/api/v3"),
            enabled: true,
            preset: None,
            enabled_models: vec!["meta-llama/Llama-3.3:70b--v2".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: Some(ChatCompletionCapabilities {
                reasoning_text_echo_field: None,
                reasoning_request_format: CustomReasoningRequestFormat::None,
                ..ChatCompletionCapabilities::generic_defaults()
            }),
        },
        CustomEndpointConfig {
            id: "paused".to_string(),
            name: "Paused".to_string(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            enabled: false,
            preset: None,
            enabled_models: vec!["paused-model".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
    ];
    let (state, auth_store, sink) = state_for(cfg, &tmp);
    auth_store
        .set_custom_endpoint_api_key("deepseek", SecretString::new("sk-ds-secret-123"))
        .unwrap();

    let app = build_router(state.clone());

    // 1. Authenticated SSE call to DeepSeek preset (including non-signature thought echo).
    let ds_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/custom--deepseek--deepseek-reasoner:streamGenerateContent?alt=sse")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "contents": [
                            { "role": "user", "parts": [{ "text": "check" }] },
                            {
                                "role": "model",
                                "parts": [
                                    { "text": "thinking", "thought": true },
                                    { "functionCall": { "name": "read_file", "args": { "path": "a" } } }
                                ]
                            },
                            {
                                "role": "user",
                                "parts": [{
                                    "functionResponse": {
                                        "name": "read_file",
                                        "response": { "content": "ok" }
                                    }
                                }]
                            }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ds_resp.status(), StatusCode::OK);
    let ds_body = axum::body::to_bytes(ds_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let ds_text = String::from_utf8_lossy(&ds_body);
    assert!(ds_text.contains("done"), "{ds_text}");
    assert!(ds_text.contains("\"thought\":true"), "{ds_text}");

    {
        let ds_calls = deepseek_seen.lock().unwrap();
        assert_eq!(ds_calls.len(), 1);
        assert_eq!(ds_calls[0].auth.as_deref(), Some("Bearer sk-ds-secret-123"));
        assert_eq!(ds_calls[0].body["model"], "deepseek-reasoner");
        assert_eq!(
            ds_calls[0].body["messages"][1]["reasoning_content"],
            "thinking"
        );
    }

    // 2. Keyless unary call to custom /api/v3 endpoint with '/', ':', '--' in upstream model ID.
    let vllm_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/custom--vllm--meta-llama~sLlama-3.3~c70b--v2:generateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(vllm_resp.status(), StatusCode::OK);
    let vllm_json = body_json(vllm_resp).await;
    assert_eq!(
        vllm_json["candidates"][0]["content"]["parts"][0]["text"],
        "local-ok"
    );

    {
        let vllm_calls = vllm_seen.lock().unwrap();
        assert_eq!(vllm_calls.len(), 1);
        assert_eq!(vllm_calls[0].auth, None);
        assert_eq!(vllm_calls[0].body["model"], "meta-llama/Llama-3.3:70b--v2");
    }

    // 3. Disabled endpoint returns 503 Service Unavailable; unknown endpoint returns 400 Bad Request.
    let disabled_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/custom--paused--paused-model:generateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disabled_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let unknown_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/custom--nonexistent--some-model:generateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unknown_resp.status(), StatusCode::BAD_REQUEST);

    // 4. Usage events and ProxyStats record per-endpoint providers and clean upstream model IDs.
    let events = sink.snapshot();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].provider, "custom:deepseek");
    assert_eq!(events[0].model, "deepseek-reasoner");
    assert_eq!(events[0].source, "proxy");
    assert_eq!(events[0].telemetry_source, TelemetrySource::Proxy);
    assert_eq!(events[0].input_tokens, 120);
    assert_eq!(events[0].cached_tokens, 40);
    assert_eq!(events[0].output_tokens, 18);
    assert_eq!(events[0].reasoning_tokens, 12);

    assert_eq!(events[1].provider, "custom:vllm");
    assert_eq!(events[1].model, "meta-llama/Llama-3.3:70b--v2");
    assert_eq!(events[1].source, "proxy");
    assert_eq!(events[1].telemetry_source, TelemetrySource::Proxy);

    let stats = state.stats().snapshot();
    assert_eq!(stats.usage.requests, 2);
    assert!(
        stats
            .by_model
            .iter()
            .any(|row| row.provider == "custom:deepseek" && row.model == "deepseek-reasoner")
    );
    assert!(
        stats
            .by_model
            .iter()
            .any(|row| row.provider == "custom:vllm" && row.model == "meta-llama/Llama-3.3:70b--v2")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_openai_hot_reload_watches_auth_file_and_config_changes() {
    let seen_auth: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let seen_auth_srv = Arc::clone(&seen_auth);
    let upstream = serve(Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen_auth_srv);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                seen.lock().unwrap().push(auth);
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "id": "chatcmpl-reload",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "ok" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
                    })
                    .to_string(),
                )
            }
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    cfg.providers.custom_endpoints = vec![CustomEndpointConfig {
        id: "my-gw".to_string(),
        name: "My Gateway".to_string(),
        base_url: upstream.clone(),
        enabled: true,
        preset: None,
        enabled_models: vec!["qwen-max".to_string()],
        manual_models: Vec::new(),
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 600,
        capabilities: Some(ChatCompletionCapabilities {
            reasoning_text_echo_field: Some(CustomReasoningEchoField::ReasoningContent),
            ..ChatCompletionCapabilities::generic_defaults()
        }),
    }];
    cfg.save_secure(&config_path).unwrap();

    let state = ProxyState::from_config_with_options(
        cfg.clone(),
        Arc::new(RecordingUsageSink::default()),
        ProxyStateOptions {
            config_path: Some(config_path.clone()),
            env_fallback: false,
            ..Default::default()
        },
    )
    .unwrap();
    let auth_store = FileAuthStore::for_config_path(&config_path).unwrap();
    let app = build_router(state);

    let send_req = |app: Router| async move {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/custom--my-gw--qwen-max:generateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap()
    };

    // 1. Initially keyless.
    assert_eq!(send_req(app.clone()).await.status(), StatusCode::OK);

    // 2. Write auth/custom-endpoints.json without touching config.json -> live reload picks up key.
    auth_store
        .set_custom_endpoint_api_key("my-gw", SecretString::new("sk-live-key-1"))
        .unwrap();
    assert_eq!(send_req(app.clone()).await.status(), StatusCode::OK);

    // 3. Rotate key in auth/custom-endpoints.json -> live reload picks up rotated key.
    auth_store
        .set_custom_endpoint_api_key("my-gw", SecretString::new("sk-live-key-2"))
        .unwrap();
    assert_eq!(send_req(app.clone()).await.status(), StatusCode::OK);

    // 4. Remove key -> falls back to keyless live.
    auth_store.remove_custom_endpoint_api_key("my-gw").unwrap();
    assert_eq!(send_req(app.clone()).await.status(), StatusCode::OK);

    assert_eq!(
        *seen_auth.lock().unwrap(),
        vec![
            None,
            Some("Bearer sk-live-key-1".to_string()),
            Some("Bearer sk-live-key-2".to_string()),
            None,
        ]
    );

    // 5. Disable endpoint in config.json -> live reload immediately returns 503.
    cfg.providers.custom_endpoints[0].enabled = false;
    cfg.save_secure(&config_path).unwrap();
    assert_eq!(
        send_req(app).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_openai_list_models_and_fetch_available_models_handlers() {
    let cloudcode = serve(Router::new().route(
        "/v1internal:fetchAvailableModels",
        post(|| async {
            (
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"models":{"builtin":{"model":"MODEL_PLACEHOLDER_M10","displayName":"Builtin"}},"agentModelSorts":[{"displayName":"Recommended","groups":[{"displayName":"Models","modelIds":["builtin"]}]}]}"#,
            )
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.cloudcode.upstream = companion_core::CloudCodeUpstream::parse(&cloudcode).unwrap();
    cfg.providers.custom_endpoints = vec![
        CustomEndpointConfig {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            enabled: true,
            preset: Some("deepseek".to_string()),
            enabled_models: vec!["deepseek-reasoner".to_string()],
            manual_models: vec![CustomManualModelConfig {
                id: "deepseek-reasoner".to_string(),
                display_name: Some("DeepSeek R1".to_string()),
            }],
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
        CustomEndpointConfig {
            id: "disabled-ep".to_string(),
            name: "Disabled".to_string(),
            base_url: "https://example.com/v1".to_string(),
            enabled: false,
            preset: None,
            enabled_models: vec!["hidden-model".to_string()],
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
    ];
    let (state, _, _) = state_for(cfg, &tmp);
    let app = build_router(state);

    // 1. GET /v1beta/models includes enabled custom endpoint models and omits disabled ones.
    let list_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1beta/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json = body_json(list_resp).await;
    let list_models = list_json["models"].as_array().unwrap();
    let ds_entry = list_models
        .iter()
        .find(|m| m["name"] == "models/custom--deepseek--deepseek-reasoner")
        .expect("custom model in /v1beta/models");
    assert_eq!(ds_entry["displayName"], "DeepSeek R1 (DeepSeek)");
    assert!(
        !list_models
            .iter()
            .any(|m| m["name"] == "models/custom--disabled-ep--hidden-model")
    );

    // 2. POST /v1internal:fetchAvailableModels injects custom endpoint into picker.
    let picker_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1internal:fetchAvailableModels")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(picker_resp.status(), StatusCode::OK);
    let picker_json = body_json(picker_resp).await;
    let ds_picker = &picker_json["models"]["companion/custom--deepseek--deepseek-reasoner"];
    assert_eq!(ds_picker["displayName"], "DeepSeek R1 (DeepSeek)");
    assert_eq!(
        ds_picker["modelUrl"],
        "gemini-api://custom--deepseek--deepseek-reasoner"
    );
    let slot = ds_picker["model"].as_str().unwrap();
    assert!(slot.starts_with("MODEL_PLACEHOLDER_M12"));
    assert!(
        picker_json["models"]
            .get("companion/custom--disabled-ep--hidden-model")
            .is_none()
    );
}

#[test]
fn telemetry_provider_custom_openai_tracks_cooldowns_and_clears_on_success() {
    assert_eq!(TelemetryProvider::COUNT, 8);
    assert_eq!(TelemetryProvider::CustomOpenAi.as_str(), "custom");
    assert_eq!(
        TelemetryProvider::from_str_name("custom"),
        Some(TelemetryProvider::CustomOpenAi)
    );
    assert_eq!(
        TelemetryProvider::from_str_name("custom:deepseek"),
        Some(TelemetryProvider::CustomOpenAi)
    );

    let stats = ProxyStats::new();
    let t0 = 1_700_000_000_000;
    stats.record_provider_error_at(TelemetryProvider::CustomOpenAi, 429, Some(30_000), t0);
    let err_snap = stats.provider_error_snapshot_at(TelemetryProvider::CustomOpenAi, t0 + 1_000);
    assert_eq!(err_snap.last_error_status, Some(429));
    assert!(err_snap.cooldown_until_utc.is_some());

    stats.record_call(
        "custom:deepseek",
        "proxy",
        "deepseek-reasoner",
        &companion_core::GeminiUsageMetadata {
            prompt_token_count: 100,
            candidates_token_count: 20,
            cached_content_token_count: 0,
            thoughts_token_count: 0,
        },
        25,
    );
    let cleared = stats.provider_error_snapshot_at(TelemetryProvider::CustomOpenAi, t0 + 2_000);
    assert_eq!(cleared.last_error_status, None);
    assert_eq!(cleared.cooldown_until_utc, None);
}

#[test]
fn custom_openai_m1200_band_saturates_without_colliding_with_or_altering_m334_to_m1199() {
    use companion_core::LocalOllamaModelInfo;
    use std::collections::{BTreeMap, HashMap, HashSet};

    let upstream = json!({
        "models": {
            "builtin-1": { "model": "MODEL_PLACEHOLDER_M10", "displayName": "Builtin 1" }
        },
        "groupedModels": {},
        "agentModelSorts": [{
            "displayName": "Recommended",
            "groups": [{ "displayName": "Models", "modelIds": ["builtin-1"] }]
        }]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();

    let gemini = vec!["gemini-4-hydrogen".to_string(), "gemini-helium".to_string()];
    let codex = vec!["gpt-6.3-astra".to_string()];
    let ollama = vec!["kimi-k3.1-pro".to_string(), "gemma4:31b".to_string()];
    let openrouter = vec!["anthropic/claude-sonnet-5.5".to_string()];
    let opencode_go = vec!["ocgo-deepseek-v4.1-flash".to_string()];
    let local_models = vec!["qwen3:32b".to_string()];
    let mut local_meta = HashMap::new();
    local_meta.insert(
        "qwen3:32b".to_string(),
        LocalOllamaModelInfo {
            id: "qwen3:32b".to_string(),
            display_name: "qwen3:32b".to_string(),
            context_window: Some(40_960),
            size_bytes: None,
            parameter_size: None,
            quantization_level: None,
            family: Some("qwen3".to_string()),
            supports_tools: true,
            supports_vision: false,
            supports_thinking: true,
            thinking_levels: Vec::new(),
            thinking_default: Some("on".to_string()),
            thinking_allow_disable: true,
        },
    );

    let baseline_bytes = merge_available_models_with_codex_compaction(
        &upstream_bytes,
        &gemini,
        "gemini-4-hydrogen",
        &codex,
        "gpt-6.3-astra",
        &ollama,
        "kimi-k3.1-pro",
        &openrouter,
        &HashMap::new(),
        &opencode_go,
        &local_models,
        &local_meta,
        None,
        None,
    )
    .unwrap();
    let baseline: Value = serde_json::from_slice(&baseline_bytes).unwrap();
    let baseline_models = baseline["models"].as_object().unwrap();

    // 105 custom models across two endpoints (> 100 slots in M1200..=M1299).
    let ep1_models: Vec<String> = (0..60).map(|i| format!("ep1-model-{i:03}")).collect();
    let ep2_models: Vec<String> = (0..45).map(|i| format!("ep2-model-{i:03}")).collect();
    let custom_endpoints = vec![
        CustomEndpointConfig {
            id: "ep1".to_string(),
            name: "Endpoint 1".to_string(),
            base_url: "https://api.example.com/v1".to_string(),
            enabled: true,
            preset: None,
            enabled_models: ep1_models,
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
        CustomEndpointConfig {
            id: "ep2".to_string(),
            name: "Endpoint 2".to_string(),
            base_url: "https://api.example.org/v1".to_string(),
            enabled: true,
            preset: None,
            enabled_models: ep2_models,
            manual_models: Vec::new(),
            model_metadata: Default::default(),
            session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            timeout_secs: 600,
            capabilities: None,
        },
    ];

    let merged_bytes = merge_available_models_with_custom_endpoints(
        &upstream_bytes,
        &gemini,
        "gemini-4-hydrogen",
        &codex,
        "gpt-6.3-astra",
        &ollama,
        "kimi-k3.1-pro",
        &openrouter,
        &HashMap::new(),
        &opencode_go,
        &local_models,
        &local_meta,
        None,
        None,
        &custom_endpoints,
    )
    .unwrap();
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();
    let merged_models = merged["models"].as_object().unwrap();

    // Every M334..=M1199 slot from baseline must remain 100% identical.
    let mut existing_enums = HashSet::new();
    for (id, details) in baseline_models {
        assert_eq!(
            merged_models.get(id),
            Some(details),
            "existing model {id} changed when custom endpoints saturated M1200..=M1299"
        );
        if let Some(m) = details["model"].as_str() {
            existing_enums.insert(m.to_string());
        }
    }

    // Exactly 100 custom models admitted, strictly inside M1200..=M1299, zero collisions.
    let mut custom_enums = BTreeMap::new();
    for (id, details) in merged_models {
        if id.starts_with("companion/custom--") {
            let slot = details["model"].as_str().unwrap();
            let num: u32 = slot
                .strip_prefix("MODEL_PLACEHOLDER_M")
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                (1200..=1299).contains(&num),
                "custom slot {slot} escaped M1200..=M1299"
            );
            assert!(
                !existing_enums.contains(slot),
                "custom slot {slot} collided with existing provider slot"
            );
            assert!(
                custom_enums.insert(slot.to_string(), id.clone()).is_none(),
                "duplicate custom slot {slot}"
            );
        }
    }
    assert_eq!(custom_enums.len(), 100);

    // If upstream occupies every M1200..=M1299 slot, custom endpoints inject 0 models and never touch M334..=M1199.
    let mut full_upstream = upstream.clone();
    let full_models_obj = full_upstream["models"].as_object_mut().unwrap();
    for n in 1200..=1299 {
        full_models_obj.insert(
            format!("occupied-{n}"),
            json!({ "model": format!("MODEL_PLACEHOLDER_M{n}"), "displayName": format!("Occupied {n}") }),
        );
    }
    let full_bytes = serde_json::to_vec(&full_upstream).unwrap();
    let saturated_bytes = merge_available_models_with_custom_endpoints(
        &full_bytes,
        &gemini,
        "gemini-4-hydrogen",
        &codex,
        "gpt-6.3-astra",
        &ollama,
        "kimi-k3.1-pro",
        &openrouter,
        &HashMap::new(),
        &opencode_go,
        &local_models,
        &local_meta,
        None,
        None,
        &custom_endpoints,
    )
    .unwrap();
    let saturated: Value = serde_json::from_slice(&saturated_bytes).unwrap();
    let saturated_models = saturated["models"].as_object().unwrap();
    assert!(
        !saturated_models
            .keys()
            .any(|k| k.starts_with("companion/custom--")),
        "expected 0 custom models when M1200..=M1299 is fully occupied"
    );
    for (id, details) in baseline_models {
        assert_eq!(saturated_models.get(id), Some(details));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_openai_cross_endpoint_slug_and_lifecycle_hot_reload_fail_closed() {
    use companion_core::WakeDetector;
    use companion_providers::{CustomOpenAiProvider, ForwardRequest, ProviderError};

    let seen_auth: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let seen_auth_srv = Arc::clone(&seen_auth);
    let upstream = serve(Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen_auth_srv);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                seen.lock().unwrap().push(auth);
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "id": "chatcmpl-cycle",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": "ok" },
                            "finish_reason": "stop"
                        }],
                        "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
                    })
                    .to_string(),
                )
            }
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    cfg.providers.custom_endpoints = vec![CustomEndpointConfig {
        id: "ep-b".to_string(),
        name: "Endpoint B".to_string(),
        base_url: upstream.clone(),
        enabled: false,
        preset: None,
        enabled_models: vec!["model-b".to_string()],
        manual_models: Vec::new(),
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 600,
        capabilities: None,
    }];
    cfg.save_secure(&config_path).unwrap();

    let state = ProxyState::from_config_with_options(
        cfg.clone(),
        Arc::new(RecordingUsageSink::default()),
        ProxyStateOptions {
            config_path: Some(config_path.clone()),
            env_fallback: false,
            ..Default::default()
        },
    )
    .unwrap();
    let auth_store = FileAuthStore::for_config_path(&config_path).unwrap();
    let app = build_router(state);

    let post_slug = |app: Router, slug: &str| {
        let uri = format!("/v1beta/models/{slug}:generateContent");
        async move {
            app.oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    };

    // 1. Cross-endpoint slug (endpoint A sent when only endpoint B exists) -> 400 Bad Request,
    //    malformed custom slugs -> 400, and direct CustomOpenAiProvider for B rejects A's slug.
    assert_eq!(
        post_slug(app.clone(), "custom--ep-a--deepseek-chat")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    for bad_slug in ["custom--ep-b", "custom----m", "custom--BAD_ID--m"] {
        assert_eq!(
            post_slug(app.clone(), bad_slug).await.status(),
            StatusCode::BAD_REQUEST,
            "slug={bad_slug}"
        );
    }
    let direct_b = CustomOpenAiProvider::from_config_and_auth_store_with_timeout(
        &cfg.providers.custom_endpoints[0],
        Arc::new(FileAuthStore::for_config_path(&config_path).unwrap()),
        std::time::Duration::from_secs(10),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();
    let direct_err = direct_b
        .generate_content(ForwardRequest {
            path_and_query: "/v1beta/models/custom--ep-a--model-a:generateContent".to_string(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(direct_err, ProviderError::InvalidPath(_)));

    // 2. Disabled endpoint -> 503 Service Unavailable & omitted from /v1beta/models.
    assert_eq!(
        post_slug(app.clone(), "custom--ep-b--model-b")
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let list_disabled = body_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1beta/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(
        !list_disabled["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "models/custom--ep-b--model-b")
    );

    // 3. Toggle disabled -> enabled live without restarting proxy -> 200 OK (keyless) & visible in /v1beta/models.
    cfg.providers.custom_endpoints[0].enabled = true;
    cfg.save_secure(&config_path).unwrap();
    assert_eq!(
        post_slug(app.clone(), "custom--ep-b--model-b")
            .await
            .status(),
        StatusCode::OK
    );
    let list_enabled = body_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1beta/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert!(
        list_enabled["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "models/custom--ep-b--model-b")
    );

    // 4. Add & rotate key in auth/custom-endpoints.json (same length, within same second).
    auth_store
        .set_custom_endpoint_api_key("ep-b", SecretString::new("sk-rot-1"))
        .unwrap();
    assert_eq!(
        post_slug(app.clone(), "custom--ep-b--model-b")
            .await
            .status(),
        StatusCode::OK
    );
    auth_store
        .set_custom_endpoint_api_key("ep-b", SecretString::new("sk-rot-2"))
        .unwrap();
    assert_eq!(
        post_slug(app.clone(), "custom--ep-b--model-b")
            .await
            .status(),
        StatusCode::OK
    );

    // 5. Corrupt auth/custom-endpoints.json -> fails closed (500, zero secret leak), then recovers live.
    let auth_path = auth_store.custom_endpoint_path("ep-b").unwrap();
    std::fs::write(&auth_path, b"{not valid json").unwrap();
    let corrupt_resp = post_slug(app.clone(), "custom--ep-b--model-b").await;
    assert_eq!(corrupt_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let mut recovered_keys = std::collections::BTreeMap::new();
    recovered_keys.insert("ep-b".to_string(), SecretString::new("sk-rot-3"));
    auth_store
        .save_custom_endpoints_credentials(&companion_core::CustomEndpointsCredentials::new(
            recovered_keys,
        ))
        .unwrap();
    assert_eq!(
        post_slug(app, "custom--ep-b--model-b").await.status(),
        StatusCode::OK
    );

    assert_eq!(
        *seen_auth.lock().unwrap(),
        vec![
            None,
            Some("Bearer sk-rot-1".to_string()),
            Some("Bearer sk-rot-2".to_string()),
            Some("Bearer sk-rot-3".to_string()),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deepseek_reasoner_multi_turn_streaming_sse_and_usage_db_attribution() {
    use companion_core::{SqliteUsageSink, UsageRange};

    let captured_requests: Arc<Mutex<Vec<Value>>> = Arc::default();
    let captured_srv = Arc::clone(&captured_requests);

    let upstream = serve(Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, body: Bytes| {
            let captured = Arc::clone(&captured_srv);
            async move {
                assert_eq!(
                    headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok()),
                    Some("Bearer sk-ds-e2e-key")
                );
                let parsed: Value = serde_json::from_slice(&body).unwrap();
                let turn_num = {
                    let mut guard = captured.lock().unwrap();
                    guard.push(parsed);
                    guard.len()
                };

                let sse = if turn_num == 1 {
                    concat!(
                        "data: {\"id\":\"ds-turn-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"Let me \"}}]}\n\n",
                        "data: {\"id\":\"ds-turn-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"inspect a.txt.\"}}]}\n\n",
                        "data: {\"id\":\"ds-turn-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_ds_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
                        "data: {\"id\":\"ds-turn-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]}}]}\n\n",
                        "data: {\"id\":\"ds-turn-1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                        "data: {\"id\":\"ds-turn-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":50,\"prompt_tokens_details\":{\"cached_tokens\":60},\"completion_tokens_details\":{\"reasoning_tokens\":22}}}\n\n",
                        "data: [DONE]\n\n"
                    )
                } else {
                    concat!(
                        "data: {\"id\":\"ds-turn-2\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"Got file contents.\"}}]}\n\n",
                        "data: {\"id\":\"ds-turn-2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"File says ok.\"}}]}\n\n",
                        "data: {\"id\":\"ds-turn-2\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: {\"id\":\"ds-turn-2\",\"choices\":[],\"usage\":{\"prompt_tokens\":300,\"completion_tokens\":40,\"prompt_tokens_details\":{\"cached_tokens\":180},\"completion_tokens_details\":{\"reasoning_tokens\":15}}}\n\n",
                        "data: [DONE]\n\n"
                    )
                };

                ([(header::CONTENT_TYPE, "text/event-stream")], sse)
            }
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = Config::default();
    cfg.providers.custom_endpoints = vec![CustomEndpointConfig {
        id: "deepseek".to_string(),
        name: "DeepSeek".to_string(),
        base_url: upstream,
        enabled: true,
        preset: Some("deepseek".to_string()),
        enabled_models: vec!["deepseek-reasoner".to_string()],
        manual_models: Vec::new(),
        model_metadata: Default::default(),
        session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        timeout_secs: 600,
        capabilities: None,
    }];
    cfg.save_secure(&config_path).unwrap();

    let auth_store = FileAuthStore::for_config_path(&config_path).unwrap();
    auth_store
        .set_custom_endpoint_api_key("deepseek", SecretString::new("sk-ds-e2e-key"))
        .unwrap();

    let sqlite_sink = Arc::new(SqliteUsageSink::new(&usage_dir).unwrap());
    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::clone(&sqlite_sink) as Arc<dyn UsageSink>,
        ProxyStateOptions {
            config_path: Some(config_path),
            env_fallback: false,
            ..Default::default()
        },
    )
    .unwrap();
    let app = build_router(state);

    // Helper to collect SSE `candidates[0].content.parts` from Gemini SSE response.
    let parse_sse_parts = |raw_sse: &[u8]| -> Vec<Value> {
        let text = String::from_utf8_lossy(raw_sse);
        let mut parts = Vec::new();
        for line in text.lines() {
            let Some(json_str) = line.strip_prefix("data: ") else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(json_str) else {
                continue;
            };
            if let Some(chunk_parts) = val["candidates"][0]["content"]["parts"].as_array() {
                parts.extend(chunk_parts.iter().cloned());
            }
        }
        parts
    };

    // Turn 1: stream request through full proxy router.
    let turn1_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/custom--deepseek--deepseek-reasoner~ehigh:streamGenerateContent?alt=sse")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "contents": [{ "role": "user", "parts": [{ "text": "read a.txt" }] }],
                        "tools": [{
                            "functionDeclarations": [{
                                "name": "read_file",
                                "parameters": {
                                    "type": "OBJECT",
                                    "properties": { "path": { "type": "STRING" } }
                                }
                            }]
                        }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn1_resp.status(), StatusCode::OK);
    let turn1_bytes = axum::body::to_bytes(turn1_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let turn1_parts = parse_sse_parts(&turn1_bytes);
    assert_eq!(
        turn1_parts,
        vec![
            json!({ "text": "Let me ", "thought": true }),
            json!({ "text": "inspect a.txt.", "thought": true }),
            json!({
                "functionCall": {
                    "id": "call_ds_1",
                    "name": "read_file",
                    "args": { "path": "a.txt" }
                }
            }),
        ]
    );

    // Turn 2: feed Turn 1 parts + functionResponse back through proxy router.
    let turn2_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/custom--deepseek--deepseek-reasoner~ehigh:streamGenerateContent?alt=sse")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "contents": [
                            { "role": "user", "parts": [{ "text": "read a.txt" }] },
                            { "role": "model", "parts": turn1_parts },
                            {
                                "role": "user",
                                "parts": [{
                                    "functionResponse": {
                                        "id": "call_ds_1",
                                        "name": "read_file",
                                        "response": { "content": "file-ok" }
                                    }
                                }]
                            }
                        ]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn2_resp.status(), StatusCode::OK);
    let turn2_bytes = axum::body::to_bytes(turn2_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let turn2_parts = parse_sse_parts(&turn2_bytes);
    assert_eq!(
        turn2_parts,
        vec![
            json!({ "text": "Got file contents.", "thought": true }),
            json!({ "text": "File says ok." }),
        ]
    );

    // Verify Turn 2 outbound request echoed `reasoning_content` alongside `tool_calls`.
    let reqs = captured_requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["model"], "deepseek-reasoner");
    assert_eq!(reqs[0]["reasoning_effort"], "high");
    assert_eq!(reqs[1]["model"], "deepseek-reasoner");
    assert_eq!(reqs[1]["messages"][1]["role"], "assistant");
    assert_eq!(reqs[1]["messages"][1]["content"], Value::Null);
    assert_eq!(
        reqs[1]["messages"][1]["reasoning_content"],
        "Let me inspect a.txt."
    );
    assert_eq!(reqs[1]["messages"][1]["tool_calls"][0]["id"], "call_ds_1");
    assert_eq!(reqs[1]["messages"][2]["role"], "tool");
    assert_eq!(reqs[1]["messages"][2]["tool_call_id"], "call_ds_1");

    // Verify usage.db persisted both turns under `"custom:deepseek"` with clean `"deepseek-reasoner"`.
    let events = sqlite_sink.read_all_events().unwrap();
    assert_eq!(events.len(), 2);
    for ev in &events {
        assert_eq!(ev.provider, "custom:deepseek");
        assert_eq!(ev.model, "deepseek-reasoner");
        assert_eq!(ev.source, "proxy");
        assert_eq!(ev.telemetry_source, TelemetrySource::Proxy);
    }
    assert_eq!(events[0].input_tokens, 200);
    assert_eq!(events[0].cached_tokens, 60);
    assert_eq!(events[0].output_tokens, 28);
    assert_eq!(events[0].reasoning_tokens, 22);

    assert_eq!(events[1].input_tokens, 300);
    assert_eq!(events[1].cached_tokens, 180);
    assert_eq!(events[1].output_tokens, 25);
    assert_eq!(events[1].reasoning_tokens, 15);

    let summary = sqlite_sink.query_usage_summary(UsageRange::Today).unwrap();
    assert_eq!(summary.totals.requests, 2);
    let row = summary
        .by_model
        .iter()
        .find(|r| r.provider == "custom:deepseek" && r.key == "deepseek-reasoner")
        .expect("custom:deepseek row in usage.db summary");
    assert_eq!(row.requests, 2);
    assert_eq!(row.input_tokens, 500);
    assert_eq!(row.cached_tokens, 240);
    assert_eq!(row.output_tokens, 53);
    assert_eq!(row.reasoning_tokens, 37);
}
