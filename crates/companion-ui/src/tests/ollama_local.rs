use std::net::{Ipv4Addr, SocketAddr};

use axum::Router;
use axum::http::{StatusCode, header};
use axum::routing::{get, post};
use companion_core::Config;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use super::isolated_ui_server;
use crate::{GetOllamaLocalModelsArgs, SaveSettingsArgs, TestConnectionProvider};

async fn spawn_fake_local_ollama_for_ui() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    json!({
                        "models": [
                            {
                                "name": "qwen3:32b",
                                "size": 19_000_000_000_u64,
                                "details": {
                                    "family": "qwen3",
                                    "parameter_size": "32.8B",
                                    "quantization_level": "Q4_K_M"
                                }
                            },
                            {
                                "name": "nomic-embed-text:latest",
                                "size": 274_000_000_u64
                            }
                        ]
                    })
                    .to_string(),
                )
            }),
        )
        .route(
            "/api/show",
            post(|body: axum::body::Bytes| async move {
                let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                match req.get("model").and_then(Value::as_str) {
                    Some("qwen3:32b") => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({
                            "capabilities": ["completion", "tools", "thinking"],
                            "thinking": true,
                            "model_info": { "qwen3.context_length": 40960 }
                        })
                        .to_string(),
                    ),
                    _ => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({ "capabilities": ["embedding"] }).to_string(),
                    ),
                }
            }),
        );
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;
    (format!("http://{addr}"), handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_settings_test_connection_and_discover_models_for_ollama_local() {
    let (base_url, handle) = spawn_fake_local_ollama_for_ui().await;
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    Config::default().save_secure(&config_path).unwrap();
    let server = isolated_ui_server(&tmp, config_path.clone());

    // 1. Save enabled + base_url + enabled_models + num_ctx via strict JSON patch.
    let save_args: SaveSettingsArgs = serde_json::from_value(json!({
        "providers": {
            "ollama_local": {
                "enabled": true,
                "base_url": base_url,
                "enabled_models": ["qwen3:32b"],
                "num_ctx": 32768
            }
        }
    }))
    .expect("deserialize SaveSettingsArgs");
    let snap = server
        .save_settings_snapshot(save_args, None)
        .await
        .expect("save ollama_local settings");
    assert!(snap.config.providers.ollama_local.enabled);
    assert_eq!(
        snap.config.providers.ollama_local.enabled_models,
        vec!["qwen3:32b".to_string()]
    );
    assert_eq!(snap.config.providers.ollama_local.num_ctx, Some(32_768));

    // 2. TestConnectionProvider::OllamaLocal connects keyless and reports model count.
    let test_res = server
        .test_connection_payload(TestConnectionProvider::OllamaLocal)
        .await
        .expect("test_connection");
    assert!(test_res.ok, "expected ok: {}", test_res.message);
    assert!(test_res.message.contains("1 model"));

    // 3. Discovery returns cached hit first, then fresh result on force_refresh.
    let cached_res = server
        .get_ollama_local_models(GetOllamaLocalModelsArgs::default())
        .await
        .expect("cached discovery");
    assert!(cached_res.reachable);
    assert!(cached_res.cached);
    assert_eq!(cached_res.models.len(), 1);
    assert_eq!(cached_res.models[0].id, "qwen3:32b");
    assert_eq!(cached_res.models[0].context_window, Some(40_960));
    assert!(cached_res.models[0].supports_tools);
    assert!(cached_res.models[0].supports_thinking);

    let fresh_res = server
        .get_ollama_local_models(GetOllamaLocalModelsArgs {
            force_refresh: Some(true),
            base_url: None,
        })
        .await
        .expect("fresh discovery");
    assert!(fresh_res.reachable);
    assert!(!fresh_res.cached);

    // 4. Clearing num_ctx via explicit JSON null works cleanly.
    let clear_args: SaveSettingsArgs = serde_json::from_value(json!({
        "providers": {
            "ollama_local": {
                "num_ctx": null
            }
        }
    }))
    .expect("deserialize clear num_ctx");
    let cleared = server
        .save_settings_snapshot(clear_args, None)
        .await
        .expect("clear num_ctx");
    assert_eq!(cleared.config.providers.ollama_local.num_ctx, None);

    // 5. Reject unknown fields and remote HTTP per S2/C3.
    assert!(
        serde_json::from_value::<SaveSettingsArgs>(json!({
            "providers": { "ollama_local": { "unknown_field": true } }
        }))
        .is_err()
    );
    let bad_url_args: SaveSettingsArgs = serde_json::from_value(json!({
        "providers": { "ollama_local": { "base_url": "http://192.168.1.9:11434" } }
    }))
    .unwrap();
    assert!(
        server
            .save_settings_snapshot(bad_url_args, None)
            .await
            .is_err()
    );

    handle.abort();
}

#[test]
fn ollama_local_golden_wire_fixture_matches_rust_serialization_verbatim() {
    use crate::GetOllamaLocalModelsResult;
    use companion_core::LocalOllamaModelInfo;

    const FIXTURE: &str = include_str!("../../../../ui/tests/fixtures/ollama_local_models.json");
    let expected: Value = serde_json::from_str(FIXTURE).expect("valid golden fixture JSON");

    let constructed = GetOllamaLocalModelsResult {
        reachable: true,
        models: vec![
            LocalOllamaModelInfo {
                id: "qwen3:8b".to_string(),
                display_name: "qwen3:8b".to_string(),
                context_window: Some(40_960),
                size_bytes: Some(5_225_388_164),
                parameter_size: Some("8.2B".to_string()),
                quantization_level: Some("Q4_K_M".to_string()),
                family: Some("qwen3".to_string()),
                supports_tools: true,
                supports_vision: false,
                supports_thinking: true,
                thinking_levels: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
                thinking_default: Some("medium".to_string()),
                thinking_allow_disable: true,
            },
            LocalOllamaModelInfo {
                id: "llama3.2:latest".to_string(),
                display_name: "llama3.2".to_string(),
                context_window: Some(131_072),
                size_bytes: Some(2_019_393_189),
                parameter_size: Some("3.2B".to_string()),
                quantization_level: Some("Q4_K_M".to_string()),
                family: Some("llama".to_string()),
                supports_tools: false,
                supports_vision: true,
                supports_thinking: false,
                thinking_levels: Vec::new(),
                thinking_default: None,
                thinking_allow_disable: false,
            },
        ],
        cached: false,
        error: None,
    };

    let serialized = serde_json::to_value(&constructed).expect("serialize result");
    assert_eq!(serialized, expected);
    let round_trip: GetOllamaLocalModelsResult =
        serde_json::from_str(FIXTURE).expect("deserialize golden fixture");
    assert_eq!(round_trip, constructed);
}
