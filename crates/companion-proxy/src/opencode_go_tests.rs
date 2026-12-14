//! Proxy-level OpenCode Go behaviour: request routing, picker injection gating and provider
//! reuse across hot reloads.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::routing::post;
use companion_core::{
    AuthStore, Config, FileAuthStore, NoopUsageSink, OpenCodeGoCredentials, UsageEvent, UsageSink,
};
use http::{HeaderMap, Request, StatusCode, header};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::*;

const KEY: &str = "sk-test-opencode-proxy";

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn state_for(cfg: Config, tmp: &TempDir) -> (ProxyState, FileAuthStore) {
    let config_path = tmp.path().join("config.json");
    cfg.save_secure(&config_path).unwrap();
    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path.clone()),
            env_fallback: false,
            ..Default::default()
        },
    )
    .unwrap();
    (state, FileAuthStore::for_config_path(&config_path).unwrap())
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ocgo_model_requests_route_to_opencode_go_with_the_stored_key() {
    let seen_auth: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = Arc::clone(&seen_auth);
    let upstream = serve(Router::new().route(
        "/go/openai/v1/chat/completions",
        post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                seen.lock().unwrap().push(auth);
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"routed\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    ),
                )
            }
        }),
    ))
    .await;
    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("{upstream}/go");
    let (state, auth_store) = state_for(cfg, &tmp);
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();

    let resp = build_router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/ocgo-glm-5.4:streamGenerateContent?alt=sse")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("routed"), "{text}");
    assert_eq!(*seen_auth.lock().unwrap(), [format!("Bearer {KEY}")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn picker_injects_opencode_go_models_only_with_a_stored_key() {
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
    let cfg = Config::from_json_str(
        &serde_json::json!({
            "schema_version": 1,
            "cloudcode": { "upstream": cloudcode },
            "providers": { "opencode_go": { "enabled_models": ["glm-5.4", "kimi-k3"] } }
        })
        .to_string(),
        &tmp.path().join("config.json"),
    )
    .unwrap();
    let (state, auth_store) = state_for(cfg, &tmp);
    let fetch = || {
        build_router(state.clone()).oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1internal:fetchAvailableModels")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
    };
    let ocgo_ids = |catalog: &serde_json::Value| -> Vec<String> {
        catalog["models"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with("companion/ocgo-"))
            .cloned()
            .collect()
    };

    let without_key = body_json(fetch().await.unwrap()).await;
    assert!(
        ocgo_ids(&without_key).is_empty(),
        "no key, no OpenCode Go models"
    );

    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();
    let with_key = body_json(fetch().await.unwrap()).await;
    let ids = ocgo_ids(&with_key);
    assert!(
        ids.contains(&"companion/ocgo-kimi-k3".to_string()),
        "{ids:?}"
    );
    assert!(
        ids.iter()
            .any(|id| id.starts_with("companion/ocgo-glm-5.4-")),
        "glm-5.4 effort variants: {ids:?}"
    );
}

#[tokio::test]
async fn hot_reload_keeps_the_opencode_go_client_until_its_settings_change() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    let (state, auth_store) = state_for(cfg.clone(), &tmp);
    let initial = state.active_provider().await.opencode_go_provider.unwrap();

    // Key changes are read per request: no rebuild.
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();
    cfg.providers.opencode_go.enabled_models = vec!["kimi-k3".to_string()];
    cfg.save_secure(&config_path).unwrap();
    let after_key = state.active_provider().await;
    assert!(Arc::ptr_eq(
        &initial,
        after_key.opencode_go_provider.as_ref().unwrap()
    ));
    assert_eq!(after_key.opencode_go_enabled_models, ["kimi-k3"]);

    // A timeout change rebuilds the client.
    cfg.providers.opencode_go.timeout_secs += 1;
    cfg.save_secure(&config_path).unwrap();
    let after_timeout = state.active_provider().await;
    assert!(!Arc::ptr_eq(
        &initial,
        after_timeout.opencode_go_provider.as_ref().unwrap()
    ));
}

/// Open-weight models often stringify a nested raw-JSON parameter. Antigravity's generic
/// MCP tool declares `Arguments` without a type, so the proxy must hand Antigravity a real
/// object or the MCP server rejects the call (`params.arguments` must be a record).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stringified_mcp_tool_arguments_reach_antigravity_as_objects() {
    const CALL: &str = r#"{"id":"call_1","type":"function","function":{"name":"call_mcp_tool","arguments":"{\"ServerName\":\"example-server\",\"ToolName\":\"get_item\",\"Arguments\":\"{\\\"user\\\":1}\"}"}}"#;
    let upstream = serve(Router::new().route(
        "/go/openai/v1/chat/completions",
        post(|body: String| async move {
            let streaming = body.contains("\"stream\":true");
            if streaming {
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!(
                        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,{}}}]}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n",
                        &CALL[1..CALL.len() - 1]
                    ),
                )
            } else {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    format!(
                        "{{\"choices\":[{{\"message\":{{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{CALL}]}},\"finish_reason\":\"tool_calls\"}}]}}"
                    ),
                )
            }
        }),
    ))
    .await;
    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("{upstream}/go");
    let (state, auth_store) = state_for(cfg, &tmp);
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();
    let request_body = r#"{
        "contents":[{"role":"user","parts":[{"text":"who am i"}]}],
        "tools":[{"functionDeclarations":[{
            "name":"call_mcp_tool",
            "description":"Call a lazy-loaded MCP tool.",
            "parameters":{"type":"OBJECT","properties":{
                "ServerName":{"type":"STRING"},
                "ToolName":{"type":"STRING"},
                "Arguments":{"description":"Arguments to pass to the tool."}
            },"required":["ServerName","ToolName","Arguments"]}
        }]}]
    }"#;
    let expected = serde_json::json!({ "user": 1 });

    for (uri, streaming) in [
        (
            "/v1beta/models/ocgo-glm-5.4:streamGenerateContent?alt=sse",
            true,
        ),
        ("/v1beta/models/ocgo-glm-5.4:generateContent", false),
    ] {
        let resp = build_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        let chunks: Vec<serde_json::Value> = if streaming {
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        } else {
            vec![body_json(resp).await]
        };
        let call = chunks
            .iter()
            .find_map(|c| c.pointer("/candidates/0/content/parts/0/functionCall"))
            .unwrap_or_else(|| panic!("no functionCall for {uri}: {chunks:?}"));
        assert_eq!(call["name"], "call_mcp_tool", "{uri}");
        assert_eq!(call["args"]["ServerName"], "example-server", "{uri}");
        assert_eq!(call["args"]["Arguments"], expected, "{uri}");
    }
}

#[derive(Default)]
struct RecordingUsageSink {
    events: Mutex<Vec<UsageEvent>>,
}

impl UsageSink for RecordingUsageSink {
    fn record(&self, event: UsageEvent) {
        self.events.lock().unwrap().push(event);
    }
}

type SeenPaths = Arc<Mutex<Vec<(String, Option<String>)>>>;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ocgo_messages_model_routes_and_plumbs_cache_write_tokens_to_sink_and_stats() {
    let seen_paths: SeenPaths = Arc::default();
    let seen_paths_clone = Arc::clone(&seen_paths);
    let upstream = serve(Router::new().route(
        "/go/anthropic/v1/messages",
        post(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen_paths_clone);
            async move {
                let api_key = headers
                    .get("x-api-key")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                seen.lock()
                    .unwrap()
                    .push(("/anthropic/v1/messages".to_string(), api_key));
                let sse = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_proxy_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-haiku-5-5\",\"content\":[],\"usage\":{\"input_tokens\":20,\"cache_creation_input_tokens\":5983,\"cache_read_input_tokens\":10,\"output_tokens\":0}}}\n\n",
                    "event: content_block_start\n",
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                    "event: content_block_delta\n",
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
                    "event: content_block_stop\n",
                    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                    "event: message_delta\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":99,\"output_tokens_details\":{\"thinking_tokens\":20}}}\n\n",
                    "event: message_stop\n",
                    "data: {\"type\":\"message_stop\"}\n\n"
                );
                ([(header::CONTENT_TYPE, "text/event-stream")], sse)
            }
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("{upstream}/go");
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
    let auth_store = FileAuthStore::for_config_path(&config_path).unwrap();
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();

    for (idx, uri) in [
        "/v1beta/models/ocgo--claude-haiku-5-5~ehigh:streamGenerateContent?alt=sse",
        "/v1beta/models/ocgo-claude-haiku-5-5:streamGenerateContent?alt=sse",
    ]
    .into_iter()
    .enumerate()
    {
        let resp = build_router(state.clone())
            .oneshot(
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
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("\"text\":\"ok\""), "{uri}: {text}");

        let recorded = sink.events.lock().unwrap();
        assert_eq!(recorded.len(), idx + 1);
        let ev = &recorded[idx];
        assert_eq!(ev.provider, "opencode-go");
        assert_eq!(ev.model, "claude-haiku-5-5");
        assert_eq!(ev.input_tokens, 6013);
        assert_eq!(ev.cached_tokens, 10);
        assert_eq!(ev.cache_write_tokens, 5983);
        assert_eq!(ev.reasoning_tokens, 20);
        assert_eq!(ev.output_tokens, 79);
    }

    assert_eq!(
        *seen_paths.lock().unwrap(),
        [
            ("/anthropic/v1/messages".to_string(), Some(KEY.to_string())),
            ("/anthropic/v1/messages".to_string(), Some(KEY.to_string())),
        ]
    );

    let snap = state.stats().snapshot();
    assert_eq!(snap.usage.requests, 2);
    assert_eq!(snap.usage.cache_write_tokens, 5983 * 2);
    assert_eq!(snap.usage.cached_tokens, 10 * 2);
    assert_eq!(snap.usage.reasoning_tokens, 20 * 2);
    assert_eq!(snap.usage.output_tokens, 79 * 2);
    assert_eq!(snap.recent_calls.len(), 2);
    assert_eq!(snap.recent_calls[0].model, "claude-haiku-5-5");
    assert_eq!(snap.recent_calls[0].cache_write_tokens, 5983);
    assert_eq!(snap.recent_calls[1].model, "claude-haiku-5-5");
    assert_eq!(snap.recent_calls[1].cache_write_tokens, 5983);
    assert_eq!(snap.by_model.len(), 1);
    assert_eq!(snap.by_model[0].model, "claude-haiku-5-5");
    assert_eq!(snap.by_model[0].requests, 2);
    assert_eq!(snap.by_model[0].cache_write_tokens, 5983 * 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ocgo_messages_midstream_error_aborts_without_recording_usage_or_cache_write_tokens() {
    let upstream = serve(Router::new().route(
        "/go/anthropic/v1/messages",
        post(|| async {
            let sse = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_proxy_err\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-haiku-5-5\",\"content\":[],\"usage\":{\"input_tokens\":20,\"cache_creation_input_tokens\":5983,\"cache_read_input_tokens\":10,\"output_tokens\":0}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
                "event: error\n",
                "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"internal secret\"}}\n\n"
            );
            ([(header::CONTENT_TYPE, "text/event-stream")], sse)
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("{upstream}/go");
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
    let auth_store = FileAuthStore::for_config_path(&config_path).unwrap();
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();

    let resp = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/ocgo--claude-haiku-5-5~ehigh:streamGenerateContent?alt=sse")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_res = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await;
    assert!(
        body_res.is_err(),
        "mid-stream SSE error must abort the HTTP body stream"
    );

    assert!(
        sink.events.lock().unwrap().is_empty(),
        "aborted mid-stream SSE must record zero usage events"
    );
    let snap = state.stats().snapshot();
    assert_eq!(snap.usage.requests, 0);
    assert_eq!(snap.usage.cache_write_tokens, 0);
    assert!(snap.recent_calls.is_empty());
    assert!(snap.by_model.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ocgo_messages_unary_generate_content_records_cache_write_tokens_to_sink_and_stats() {
    let upstream = serve(Router::new().route(
        "/go/anthropic/v1/messages",
        post(|| async {
            let body = serde_json::json!({
                "id": "msg_unary_1",
                "type": "message",
                "role": "assistant",
                "model": "claude-haiku-5-5",
                "content": [{ "type": "text", "text": "unary-ok" }],
                "stop_reason": "end_turn",
                "usage": {
                    "input_tokens": 20,
                    "cache_creation_input_tokens": 5983,
                    "cache_read_input_tokens": 10,
                    "output_tokens": 99,
                    "output_tokens_details": { "thinking_tokens": 20 }
                }
            });
            (
                [(header::CONTENT_TYPE, "application/json")],
                body.to_string(),
            )
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("{upstream}/go");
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
    let auth_store = FileAuthStore::for_config_path(&config_path).unwrap();
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();

    let resp = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/ocgo--claude-haiku-5-5~ehigh:generateContent")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let parsed = body_json(resp).await;
    assert_eq!(
        parsed["candidates"][0]["content"]["parts"][0]["text"],
        "unary-ok"
    );

    let recorded = sink.events.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    let ev = &recorded[0];
    assert_eq!(ev.provider, "opencode-go");
    assert_eq!(ev.model, "claude-haiku-5-5");
    assert_eq!(ev.input_tokens, 6013);
    assert_eq!(ev.cached_tokens, 10);
    assert_eq!(ev.cache_write_tokens, 5983);
    assert_eq!(ev.reasoning_tokens, 20);
    assert_eq!(ev.output_tokens, 79);

    let snap = state.stats().snapshot();
    assert_eq!(snap.usage.requests, 1);
    assert_eq!(snap.usage.cache_write_tokens, 5983);
    assert_eq!(snap.usage.cached_tokens, 10);
    assert_eq!(snap.usage.reasoning_tokens, 20);
    assert_eq!(snap.usage.output_tokens, 79);
    assert_eq!(snap.recent_calls.len(), 1);
    assert_eq!(snap.recent_calls[0].model, "claude-haiku-5-5");
    assert_eq!(snap.recent_calls[0].cache_write_tokens, 5983);
    assert_eq!(snap.by_model.len(), 1);
    assert_eq!(snap.by_model[0].model, "claude-haiku-5-5");
    assert_eq!(snap.by_model[0].cache_write_tokens, 5983);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ocgo_messages_proxy_tee_captures_usage_past_2mib_carrier_and_routes_cross_model_replay() {
    let seen_bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let seen_bodies_clone = Arc::clone(&seen_bodies);
    let upstream = serve(Router::new().route(
        "/go/anthropic/v1/messages",
        post(move |body: axum::body::Bytes| {
            let seen = Arc::clone(&seen_bodies_clone);
            async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let model = parsed["model"].as_str().unwrap_or("").to_string();
                seen.lock().unwrap().push(parsed);

                if model == "claude-haiku-5-5" && seen.lock().unwrap().len() == 1 {
                    // Two ~820 KiB thinking blocks (each upstream SSE event < 2 MiB, combined
                    // base64 thoughtSignature carrier > 2 MiB = DEFAULT_MAX_SSE_EVENT_BYTES) on a
                    // thinking-only max_tokens turn.
                    let block_a = "a".repeat(820 * 1024);
                    let block_b = "b".repeat(820 * 1024);
                    let sse = format!(
                        "event: message_start\n\
                         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_big_think\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-haiku-5-5\",\"content\":[],\"usage\":{{\"input_tokens\":50,\"cache_creation_input_tokens\":1200,\"cache_read_input_tokens\":30,\"output_tokens\":0}}}}}}\n\n\
                         event: content_block_start\n\
                         data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\"}}}}\n\n\
                         event: content_block_delta\n\
                         data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"{block_a}\"}}}}\n\n\
                         event: content_block_delta\n\
                         data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"signature_delta\",\"signature\":\"sig_big_0\"}}}}\n\n\
                         event: content_block_stop\n\
                         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
                         event: content_block_start\n\
                         data: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\"}}}}\n\n\
                         event: content_block_delta\n\
                         data: {{\"type\":\"content_block_delta\",\"index\":1,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"{block_b}\"}}}}\n\n\
                         event: content_block_delta\n\
                         data: {{\"type\":\"content_block_delta\",\"index\":1,\"delta\":{{\"type\":\"signature_delta\",\"signature\":\"sig_big_1\"}}}}\n\n\
                         event: content_block_stop\n\
                         data: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n\
                         event: message_delta\n\
                         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"max_tokens\",\"stop_sequence\":null}},\"usage\":{{\"output_tokens\":300,\"output_tokens_details\":{{\"thinking_tokens\":300}}}}}}\n\n\
                         event: message_stop\n\
                         data: {{\"type\":\"message_stop\"}}\n\n"
                    );
                    ([(header::CONTENT_TYPE, "text/event-stream")], sse)
                } else {
                    let sse = format!(
                        "event: message_start\n\
                         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_reply\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"{model}\",\"content\":[],\"usage\":{{\"input_tokens\":10,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0,\"output_tokens\":0}}}}}}\n\n\
                         event: content_block_start\n\
                         data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
                         event: content_block_delta\n\
                         data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"ok\"}}}}\n\n\
                         event: content_block_stop\n\
                         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
                         event: message_delta\n\
                         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\",\"stop_sequence\":null}},\"usage\":{{\"output_tokens\":5}}}}\n\n\
                         event: message_stop\n\
                         data: {{\"type\":\"message_stop\"}}\n\n"
                    );
                    ([(header::CONTENT_TYPE, "text/event-stream")], sse)
                }
            }
        }),
    ))
    .await;

    let tmp = TempDir::new().unwrap();
    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("{upstream}/go");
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
    let auth_store = FileAuthStore::for_config_path(&config_path).unwrap();
    auth_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(KEY).unwrap())
        .unwrap();

    // 1. Thinking-only max_tokens turn emits a > 2 MiB thoughtSignature carrier frame before the
    //    compact usageMetadata terminal frame. UsageTeeStream + SseUsageTracker must discard only
    //    the > 2 MiB carrier line, resync, and record full usageMetadata + ProxyStats.
    let resp1 = build_router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/ocgo--claude-haiku-5-5~ehigh:streamGenerateContent?alt=sse")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"contents":[{"role":"user","parts":[{"text":"think deeply"}]}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1 = axum::body::to_bytes(resp1.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let text1 = String::from_utf8_lossy(&body1);

    let mut carrier_frame_bytes = 0usize;
    let mut emitted_sig = None;
    let mut saw_max_tokens = false;
    for line in text1.lines() {
        if let Some(raw) = line.strip_prefix("data: ")
            && (raw.contains("thoughtSignature") || raw.contains("MAX_TOKENS"))
        {
            let val: serde_json::Value = serde_json::from_str(raw).unwrap();
            if let Some(sig) = val
                .pointer("/candidates/0/content/parts/0/thoughtSignature")
                .and_then(|v| v.as_str())
            {
                carrier_frame_bytes = line.len();
                emitted_sig = Some(sig.to_string());
            }
            if val
                .pointer("/candidates/0/finishReason")
                .and_then(|v| v.as_str())
                == Some("MAX_TOKENS")
            {
                saw_max_tokens = true;
            }
        }
    }
    let emitted_sig = emitted_sig.expect("expected thoughtSignature carrier frame");
    assert!(
        carrier_frame_bytes > DEFAULT_MAX_SSE_EVENT_BYTES,
        "carrier frame ({carrier_frame_bytes} B) must exceed 2 MiB SseUsageTracker cap"
    );
    assert!(saw_max_tokens, "expected MAX_TOKENS terminal frame");

    {
        let recorded = sink.events.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].model, "claude-haiku-5-5");
        assert_eq!(recorded[0].input_tokens, 1280);
        assert_eq!(recorded[0].cached_tokens, 30);
        assert_eq!(recorded[0].cache_write_tokens, 1200);
        assert_eq!(recorded[0].reasoning_tokens, 300);
        assert_eq!(recorded[0].output_tokens, 0);
    }

    // 2. Replay the > 2 MiB (> 512 KiB) thoughtSignature back through the HTTP proxy:
    //    - To claude-haiku-5-5: both thinking blocks replay intact under 64 MiB MAX_PROXY_BODY_BYTES.
    //    - To qwen4-max: foreign claude-haiku-5-5 signature is dropped, and proxy stats isolate models.
    let replay_payload = serde_json::json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "think deeply" }] },
            { "role": "model", "parts": [
                { "thought": true, "text": "", "thoughtSignature": emitted_sig },
                { "functionCall": { "id": "call_1", "name": "lookup", "args": {} } }
            ]},
            { "role": "user", "parts": [
                { "functionResponse": { "id": "call_1", "name": "lookup", "response": { "ok": true } } }
            ]}
        ],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    })
    .to_string();
    assert!(replay_payload.len() > 2 * 1024 * 1024);

    for uri in [
        "/v1beta/models/ocgo--claude-haiku-5-5~ehigh:streamGenerateContent?alt=sse",
        "/v1beta/models/ocgo--qwen4-max:streamGenerateContent?alt=sse",
    ] {
        let resp = build_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(replay_payload.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"text\":\"ok\""));
    }

    let sent = seen_bodies.lock().unwrap();
    assert_eq!(sent.len(), 3);
    let haiku_replay_blocks = sent[1]["messages"][1]["content"].as_array().unwrap();
    assert_eq!(haiku_replay_blocks[0]["type"], "thinking");
    assert_eq!(haiku_replay_blocks[0]["signature"], "sig_big_0");
    assert_eq!(haiku_replay_blocks[1]["type"], "thinking");
    assert_eq!(haiku_replay_blocks[1]["signature"], "sig_big_1");
    assert_eq!(haiku_replay_blocks[2]["type"], "tool_use");

    let qwen_replay_blocks = sent[2]["messages"][1]["content"].as_array().unwrap();
    assert!(
        !qwen_replay_blocks
            .iter()
            .any(|b| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"))),
        "foreign haiku signature must be dropped when switching to qwen4-max"
    );
    assert_eq!(sent[2]["thinking"]["type"], "enabled");

    let snap = state.stats().snapshot();
    assert_eq!(snap.usage.requests, 3);
    assert_eq!(snap.by_model.len(), 2);
}
