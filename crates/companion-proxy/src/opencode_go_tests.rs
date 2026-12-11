//! Proxy-level OpenCode Go behaviour: request routing, picker injection gating and provider
//! reuse across hot reloads.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::routing::post;
use companion_core::{AuthStore, Config, FileAuthStore, NoopUsageSink, OpenCodeGoCredentials};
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
