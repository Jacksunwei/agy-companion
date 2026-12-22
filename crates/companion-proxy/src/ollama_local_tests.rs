use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use companion_core::{Config, LocalOllamaModelInfo, OllamaLocalConfig, UsageEvent, UsageSink};
use companion_providers::LocalOllamaCatalogCache;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use crate::cloudcode::merge_available_models_with_opencode_go_and_metadata;
use crate::{
    ProxyState, ProxyStateOptions, build_router, merge_available_models_with_ollama_local,
};

#[derive(Default)]
struct RecordingUsageSink {
    events: Mutex<Vec<UsageEvent>>,
}

impl UsageSink for RecordingUsageSink {
    fn record(&self, event: UsageEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[test]
fn ollama_local_catalog_uses_m900_band_with_zero_drift_to_existing_providers() {
    let upstream = json!({
        "models": {
            "builtin-model": {
                "model": "MODEL_PLACEHOLDER_M500",
                "displayName": "Built-in"
            }
        },
        "groupedModels": {},
        "agentModelSorts": [{ "displayName": "Default", "groups": [{ "modelIds": ["builtin-model"] }] }]
    });
    let upstream_bytes = serde_json::to_vec(&upstream).unwrap();

    let gemini = vec!["gemini-4-carbon".to_string()];
    let ollama = vec!["gemma4:31b".to_string()];
    let openrouter = vec!["anthropic/claude-sonnet-5.5".to_string()];
    let opencode_go = vec!["ocgo-deepseek-v4.1-flash".to_string()];

    let baseline_bytes = merge_available_models_with_opencode_go_and_metadata(
        &upstream_bytes,
        &gemini,
        "gemini-4-carbon",
        &[],
        "gpt-6.2-sol",
        &ollama,
        "gemma4:31b",
        &openrouter,
        &HashMap::new(),
        &opencode_go,
    )
    .expect("baseline merge");
    let baseline: Value = serde_json::from_slice(&baseline_bytes).unwrap();

    let mut local_meta = HashMap::new();
    local_meta.insert(
        "qwen3:32b".to_string(),
        LocalOllamaModelInfo {
            id: "qwen3:32b".to_string(),
            display_name: "qwen3:32b".to_string(),
            context_window: Some(40_960),
            size_bytes: Some(19_000_000_000),
            parameter_size: Some("32.8B".to_string()),
            quantization_level: Some("Q4_K_M".to_string()),
            family: Some("qwen3".to_string()),
            supports_tools: true,
            supports_vision: false,
            supports_thinking: true,
            thinking_levels: Vec::new(),
            thinking_default: Some("on".to_string()),
            thinking_allow_disable: true,
        },
    );
    local_meta.insert(
        "hf.co/bartowski/Llama-3.3:Q4_K_M".to_string(),
        LocalOllamaModelInfo {
            id: "hf.co/bartowski/Llama-3.3:Q4_K_M".to_string(),
            display_name: "hf.co/bartowski/Llama-3.3:Q4_K_M".to_string(),
            context_window: Some(131_072),
            size_bytes: None,
            parameter_size: None,
            quantization_level: None,
            family: Some("llama".to_string()),
            supports_tools: true,
            supports_vision: true,
            supports_thinking: false,
            thinking_levels: Vec::new(),
            thinking_default: None,
            thinking_allow_disable: false,
        },
    );

    let local_models = vec![
        "qwen3:32b".to_string(),
        "hf.co/bartowski/Llama-3.3:Q4_K_M".to_string(),
    ];
    let merged_bytes = merge_available_models_with_ollama_local(
        &upstream_bytes,
        &gemini,
        "gemini-4-carbon",
        &[],
        "gpt-6.2-sol",
        &ollama,
        "gemma4:31b",
        &openrouter,
        &HashMap::new(),
        &opencode_go,
        &local_models,
        &local_meta,
        Some(32_768),
    )
    .expect("merge with ollama_local");
    let merged: Value = serde_json::from_slice(&merged_bytes).unwrap();

    // Every pre-existing model keeps its exact enum binding.
    for (key, val) in baseline["models"].as_object().unwrap() {
        assert_eq!(
            merged["models"][key]["model"], val["model"],
            "existing enum binding drifted for {key}"
        );
    }

    // Bool-thinking qwen3:32b gets Off/On variants in M900..=M999 with groupedModels entry.
    let on_entry = &merged["models"]["companion/olocal--qwen3~c32b-on"];
    let off_entry = &merged["models"]["companion/olocal--qwen3~c32b-off"];
    assert_eq!(on_entry["displayName"], "qwen3:32b (Ollama Local) (On)");
    assert_eq!(on_entry["modelUrl"], "gemini-api://olocal--qwen3~c32b~eon");
    assert_eq!(on_entry["maxTokens"], 32_768);
    assert_eq!(on_entry["supportsThinking"], true);
    assert_eq!(off_entry["supportsThinking"], false);

    let on_enum = on_entry["model"].as_str().unwrap();
    let on_num: u32 = on_enum
        .strip_prefix("MODEL_PLACEHOLDER_M")
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (900..=999).contains(&on_num),
        "expected M900..=M999, got {on_enum}"
    );

    let group = &merged["groupedModels"]["companion/olocal--qwen3~c32b"];
    assert_eq!(group["displayName"], "qwen3:32b (Ollama Local)");
    assert_eq!(group["defaultThinkingSuffix"], "on");

    // Non-thinking HF model gets a single entry with canonical escaped URL.
    let hf_entry = &merged["models"]["companion/olocal--hf.co~sbartowski~sLlama-3.3~cQ4_K_M"];
    assert_eq!(
        hf_entry["displayName"],
        "hf.co/bartowski/Llama-3.3:Q4_K_M (Ollama Local)"
    );
    assert_eq!(
        hf_entry["modelUrl"],
        "gemini-api://olocal--hf.co~sbartowski~sLlama-3.3~cQ4_K_M"
    );
    assert_eq!(hf_entry["supportsImages"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_routes_ollama_local_keyless_records_usage_and_fails_closed_when_disabled() {
    let saw_auth = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let saw_auth_clone = Arc::clone(&saw_auth);
    let fake_ollama = Router::new().route(
        "/api/chat",
        post(move |headers: HeaderMap, _body: Bytes| {
            let saw_auth = Arc::clone(&saw_auth_clone);
            async move {
                saw_auth.lock().unwrap().push(
                    headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string),
                );
                let ndjson = "{\"model\":\"qwen3:32b\",\"message\":{\"role\":\"assistant\",\"content\":\"local ok\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":15,\"eval_count\":7}\n";
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/x-ndjson")
                    .body(Body::from(ndjson))
                    .unwrap()
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, fake_ollama).await;
    });
    tokio::task::yield_now().await;

    let usage_sink = Arc::new(RecordingUsageSink::default());
    let local_catalog = Arc::new(LocalOllamaCatalogCache::new(format!("http://{addr}")));
    let mut cfg = Config::default();
    cfg.providers.ollama_local = OllamaLocalConfig {
        enabled: true,
        base_url: format!("http://{addr}"),
        enabled_models: vec!["qwen3:32b".to_string()],
        timeout_secs: 30,
        num_ctx: None,
    };

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::clone(&usage_sink) as Arc<dyn UsageSink>,
        ProxyStateOptions {
            env_fallback: false,
            local_ollama_catalog: Some(local_catalog),
            ..Default::default()
        },
    )
    .expect("build proxy state");
    let app = build_router(state);

    // 1. Streaming request routes to local Ollama keyless and records bare model + ollama-local.
    let req = Request::builder()
        .method("POST")
        .uri("/v1beta/models/olocal--qwen3~c32b:streamGenerateContent?alt=sse")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }] }).to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let sse_text = String::from_utf8(body_bytes.to_vec()).unwrap();
    assert!(sse_text.contains("local ok"));
    assert_eq!(*saw_auth.lock().unwrap(), vec![None]);

    let events = usage_sink.events.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].provider, "ollama-local");
    assert_eq!(events[0].source, "proxy");
    assert_eq!(events[0].model, "qwen3:32b");
    assert_eq!(events[0].input_tokens, 15);
    assert_eq!(events[0].output_tokens, 7);

    // 2. GET /v1beta/models lists enabled local Ollama model with canonical slug.
    let list_req = Request::builder()
        .method("GET")
        .uri("/v1beta/models")
        .body(Body::empty())
        .unwrap();
    let list_resp = app.oneshot(list_req).await.unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value =
        serde_json::from_slice(&list_resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(
        list_json["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "models/olocal--qwen3~c32b")
    );

    // 3. Disabled Local Ollama fails closed with 503.
    let disabled_state = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(RecordingUsageSink::default()),
        ProxyStateOptions {
            env_fallback: false,
            ..Default::default()
        },
    )
    .expect("build disabled state");
    let disabled_app = build_router(disabled_state);
    let disabled_req = Request::builder()
        .method("POST")
        .uri("/v1beta/models/olocal--qwen3~c32b:generateContent")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"contents":[]}"#))
        .unwrap();
    let disabled_resp = disabled_app.oneshot(disabled_req).await.unwrap();
    assert_eq!(disabled_resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_reload_reconciles_when_config_changes_before_provider_construction() {
    let tmp = tempfile::TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");

    // Simulate startup race: caller loaded an initial disabled config, then config.json was
    // updated on disk before HotReloadProvider::new inspected the file stamp.
    let initial_cfg = Config::default();
    let mut updated_cfg = Config::default();
    updated_cfg.providers.ollama_local.enabled = true;
    updated_cfg.providers.ollama_local.enabled_models = vec!["qwen3:8b".to_string()];
    updated_cfg.save_secure(&config_path).unwrap();

    let state = ProxyState::from_config_with_options(
        initial_cfg,
        Arc::new(RecordingUsageSink::default()),
        ProxyStateOptions {
            config_path: Some(config_path),
            env_fallback: false,
            ..Default::default()
        },
    )
    .expect("build hot-reload proxy state");

    let active = state.active_provider().await;
    assert!(
        active.ollama_local_enabled,
        "first active_provider() must reconcile config written during startup window"
    );
    assert_eq!(
        active.ollama_local_enabled_models,
        vec!["qwen3:8b".to_string()]
    );
}

#[test]
fn num_ctx_65536_reserves_quarter_output_and_preserves_headroom_above_32k_prompt() {
    let upstream = br#"{
        "models": {},
        "defaultAgentModelId": "MODEL_PLACEHOLDER_M427",
        "agentModelSorts": []
    }"#;
    let merged = crate::cloudcode::merge_available_models_with_ollama_local(
        upstream,
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
        &HashMap::new(),
        &[],
        &["qwen3-vl:2b".to_string()],
        &HashMap::new(),
        Some(65_536),
    )
    .expect("merge catalog");
    let root: serde_json::Value = serde_json::from_slice(&merged).expect("json");
    let details = &root["models"]["companion/olocal--qwen3-vl~c2b"];
    assert_eq!(details["maxTokens"].as_u64(), Some(65_536));
    assert_eq!(details["maxOutputTokens"].as_u64(), Some(16_384));
    assert_eq!(
        companion_core::compute_compaction_window(65_536, 16_384),
        41_779
    );
}

#[test]
fn ollama_local_levels_allow_disable_emits_off_and_honors_declared_default() {
    let upstream = br#"{
        "models": {},
        "defaultAgentModelId": "MODEL_PLACEHOLDER_M427",
        "agentModelSorts": []
    }"#;
    let mut local_meta = HashMap::new();
    local_meta.insert(
        "kimi-local:latest".to_string(),
        LocalOllamaModelInfo {
            id: "kimi-local:latest".to_string(),
            display_name: "Kimi Local".to_string(),
            context_window: Some(131_072),
            size_bytes: None,
            parameter_size: None,
            quantization_level: None,
            family: Some("kimi".to_string()),
            supports_tools: true,
            supports_vision: false,
            supports_thinking: true,
            thinking_levels: vec!["low".into(), "high".into(), "max".into()],
            thinking_default: Some("max".into()),
            thinking_allow_disable: true,
        },
    );
    let merged = crate::cloudcode::merge_available_models_with_ollama_local(
        upstream,
        &[],
        "",
        &[],
        "",
        &[],
        "",
        &[],
        &HashMap::new(),
        &[],
        &["kimi-local:latest".to_string()],
        &local_meta,
        Some(32_768),
    )
    .expect("merge catalog");
    let root: serde_json::Value = serde_json::from_slice(&merged).expect("json");
    let base_key = "companion/olocal--kimi-local~clatest";
    assert_eq!(
        root["groupedModels"][base_key],
        json!({
            "displayName": "kimi-local (Ollama Local)",
            "defaultThinkingSuffix": "max",
            "supportedThinkingLevels": [
                { "thinkingSuffix": "off", "thinkingDisplayName": "Off" },
                { "thinkingSuffix": "low", "thinkingDisplayName": "Low" },
                { "thinkingSuffix": "high", "thinkingDisplayName": "High" },
                { "thinkingSuffix": "max", "thinkingDisplayName": "Max" }
            ]
        })
    );
    let off_entry = &root["models"][format!("{base_key}-off")];
    assert_eq!(
        off_entry["modelUrl"],
        "gemini-api://olocal--kimi-local~clatest~eoff"
    );
    assert_eq!(off_entry["supportsThinking"], false);
    assert!(off_entry.get("thinkingLevel").is_none());
    let slot = off_entry["model"].as_str().unwrap();
    let num: u32 = slot
        .strip_prefix("MODEL_PLACEHOLDER_M")
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (900..=999).contains(&num),
        "expected M900..=M999, got {slot}"
    );
}
