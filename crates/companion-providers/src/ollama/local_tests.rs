use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use companion_core::{OllamaLocalConfig, OllamaThinkingSupport};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::{DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT, OllamaMode, OllamaProvider};
use crate::{ForwardRequest, ProviderAdapter, ProviderError};

#[derive(Default)]
struct RecordedRequests {
    auth_headers: Vec<Option<String>>,
    chat_bodies: Vec<Value>,
    paths: Vec<String>,
}

async fn spawn_fake_local_ollama() -> (
    String,
    Arc<Mutex<RecordedRequests>>,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(Mutex::new(RecordedRequests::default()));
    let s_tags = Arc::clone(&state);
    let s_show = Arc::clone(&state);
    let s_chat = Arc::clone(&state);

    let app = Router::new()
        .route(
            "/api/tags",
            get(move |headers: HeaderMap| {
                let s = Arc::clone(&s_tags);
                async move {
                    let mut g = s.lock().unwrap();
                    g.paths.push("/api/tags".to_string());
                    g.auth_headers.push(
                        headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string),
                    );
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
                                    "name": "hf.co/bartowski/Llama-3.3:Q4_K_M",
                                    "size": 40_000_000_000_u64
                                },
                                {
                                    "name": "nomic-embed-text:latest",
                                    "size": 274_000_000_u64
                                }
                            ]
                        })
                        .to_string(),
                    )
                }
            }),
        )
        .route(
            "/api/show",
            post(move |headers: HeaderMap, body: Bytes| {
                let s = Arc::clone(&s_show);
                async move {
                    {
                        let mut g = s.lock().unwrap();
                        g.paths.push("/api/show".to_string());
                        g.auth_headers.push(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_string),
                        );
                    }
                    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let model = req.get("model").and_then(Value::as_str).unwrap_or("");
                    match model {
                        "qwen3:32b" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({
                                "capabilities": ["completion", "tools", "thinking"],
                                "thinking": true,
                                "model_info": { "qwen3.context_length": 40960 }
                            })
                            .to_string(),
                        )
                            .into_response(),
                        "hf.co/bartowski/Llama-3.3:Q4_K_M" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({
                                "capabilities": ["completion", "tools"],
                                "thinking": null,
                                "model_info": { "llama.context_length": 131072 }
                            })
                            .to_string(),
                        )
                            .into_response(),
                        "nomic-embed-text:latest" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            json!({
                                "capabilities": ["embedding"],
                                "model_info": { "nomic-bert.context_length": 2048 }
                            })
                            .to_string(),
                        )
                            .into_response(),
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }),
        )
        .route(
            "/api/chat",
            post(move |headers: HeaderMap, body: Bytes| {
                let s = Arc::clone(&s_chat);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let stream = parsed
                        .get("stream")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    {
                        let mut g = s.lock().unwrap();
                        g.paths.push("/api/chat".to_string());
                        g.auth_headers.push(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_string),
                        );
                        g.chat_bodies.push(parsed);
                    }
                    if stream {
                        let ndjson = concat!(
                            "{\"model\":\"qwen3:32b\",\"message\":{\"role\":\"assistant\",\"thinking\":\"plan\",\"content\":\"\"},\"done\":false}\n",
                            "{\"model\":\"qwen3:32b\",\"message\":{\"role\":\"assistant\",\"content\":\"hello local\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":12,\"eval_count\":5}\n"
                        );
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                            .body(Body::from(ndjson))
                            .unwrap()
                    } else {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(
                                json!({
                                    "model": "hf.co/bartowski/Llama-3.3:Q4_K_M",
                                    "message": { "role": "assistant", "content": "{\"ok\":true}" },
                                    "done": true,
                                    "done_reason": "stop",
                                    "prompt_eval_count": 20,
                                    "eval_count": 4
                                })
                                .to_string(),
                            ))
                            .unwrap()
                    }
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind fake local ollama");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;
    (format!("http://{addr}"), state, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_ollama_discovery_is_keyless_enriches_show_and_filters_embeddings() {
    let (base_url, recorded, handle) = spawn_fake_local_ollama().await;
    let cfg = OllamaLocalConfig {
        enabled: true,
        base_url: base_url.clone(),
        enabled_models: vec!["qwen3:32b".to_string()],
        timeout_secs: 30,
        num_ctx: Some(32_768),
    };
    let provider = OllamaProvider::from_local_config(&cfg).expect("build local provider");
    assert_eq!(provider.mode(), OllamaMode::Local);
    assert_eq!(provider.name(), "ollama-local");

    let discovered = provider
        .discover_local_models(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT)
        .await
        .expect("discover local models");
    assert_eq!(discovered.len(), 2, "embedding model must be excluded");
    assert_eq!(discovered[0].id, "qwen3:32b");
    assert_eq!(discovered[0].context_window, Some(40_960));
    assert!(discovered[0].supports_tools);
    assert!(discovered[0].supports_thinking);
    assert_eq!(
        provider.local_catalog().thinking_support_for("qwen3:32b"),
        OllamaThinkingSupport::Bool { default: true }
    );
    assert_eq!(discovered[1].id, "hf.co/bartowski/Llama-3.3:Q4_K_M");
    assert_eq!(discovered[1].context_window, Some(131_072));
    assert!(!discovered[1].supports_thinking);

    // Health check hits /api/tags, never /api/balance.
    provider.health_check().await.expect("local health_check");

    // Streaming turn with thinking effort + num_ctx + ignored api_key_override.
    let stream_req = ForwardRequest {
        path_and_query: "/v1beta/models/olocal--qwen3~c32b~eon:streamGenerateContent?alt=sse"
            .to_string(),
        body: Bytes::from(
            json!({
                "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
            })
            .to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: Some("must-not-leak".to_string()),
        conversation_id: None,
    };
    let resp = provider
        .forward_gemini(stream_req)
        .await
        .expect("local streaming turn");
    assert_eq!(resp.status, 200);
    let chunks: Vec<Bytes> = resp
        .stream
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .map(|r| r.expect("sse chunk"))
        .collect();
    let joined = String::from_utf8(chunks.concat()).expect("utf8 sse");
    assert!(joined.contains("hello local"));
    assert!(joined.contains("\"thought\":true"));

    // Unary turn on HF model with structured JSON schema -> Ollama native `format`.
    let unary_req = ForwardRequest {
        path_and_query:
            "/v1beta/models/olocal--hf.co~sbartowski~sLlama-3.3~cQ4_K_M:generateContent".to_string(),
        body: Bytes::from(
            json!({
                "contents": [{ "role": "user", "parts": [{ "text": "json please" }] }],
                "generationConfig": {
                    "responseMimeType": "application/json",
                    "responseSchema": { "type": "OBJECT", "properties": { "ok": { "type": "BOOLEAN" } } }
                }
            })
            .to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };
    let unary_resp = provider
        .forward_gemini(unary_req)
        .await
        .expect("local unary turn");
    assert_eq!(unary_resp.status, 200);

    // Cloud slug is rejected on Local provider.
    let cloud_slug_err = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/ollama--gemma4~c31b:generateContent".to_string(),
            body: Bytes::from_static(br#"{"contents":[]}"#),
            content_type: Some("application/json".to_string()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect_err("cloud slug must be rejected by local provider");
    assert!(matches!(cloud_slug_err, ProviderError::InvalidPath(_)));

    let rec = recorded.lock().unwrap();
    assert!(
        rec.auth_headers.iter().all(Option::is_none),
        "Local Ollama must never emit Authorization headers: {:?}",
        rec.auth_headers
    );
    assert!(
        !rec.paths.iter().any(|p| p == "/api/balance"),
        "Local Ollama must never call Cloud /api/balance"
    );
    assert_eq!(rec.chat_bodies.len(), 2);
    assert_eq!(rec.chat_bodies[0]["model"], "qwen3:32b");
    assert_eq!(rec.chat_bodies[0]["think"], true);
    assert_eq!(rec.chat_bodies[0]["options"]["num_ctx"], 32_768);
    assert_eq!(
        rec.chat_bodies[1]["model"],
        "hf.co/bartowski/Llama-3.3:Q4_K_M"
    );
    assert!(rec.chat_bodies[1].get("think").is_none());
    assert_eq!(rec.chat_bodies[1]["format"]["type"], "object");

    handle.abort();
}

#[tokio::test]
async fn local_ollama_enforces_c3_url_and_handles_unreachable_daemon() {
    let bad_cfg = OllamaLocalConfig {
        enabled: true,
        base_url: "http://192.168.1.10:11434".to_string(),
        ..Default::default()
    };
    assert!(matches!(
        OllamaProvider::from_local_config(&bad_cfg),
        Err(ProviderError::InvalidConfig(_))
    ));

    let (fail_url, _accepted, handle) = crate::spawn_instant_connect_fail_https_server().await;
    let offline_cfg = OllamaLocalConfig {
        enabled: true,
        base_url: fail_url,
        timeout_secs: 5,
        ..Default::default()
    };
    let provider = OllamaProvider::from_local_config(&offline_cfg).expect("build provider");
    let err = provider
        .discover_local_models(Duration::from_secs(2))
        .await
        .expect_err("unreachable daemon must error cleanly");
    assert!(matches!(err, ProviderError::Upstream(_)));
    let snap = provider.local_catalog().snapshot();
    assert!(!snap.fetched);
    assert!(snap.last_error.is_some());
    let (local_model, _, _) = super::provider::parse_gemini_ollama_target_for_mode(
        "/v1beta/models/olocal--deepseek-v4.1-flash:generateContent",
        OllamaMode::Local,
    )
    .expect("local deepseek alias stays verbatim");
    assert_eq!(local_model, "deepseek-v4.1-flash");

    handle.abort();
}

#[test]
fn sanitize_ollama_error_json_surfaces_actionable_context_length_hint_without_raw_echo() {
    let (status, payload) = super::sanitize_ollama_error_json(
        400,
        br#"{"error":"the prompt is longer than the context length currently available to the model; secret_prompt_excerpt"}"#,
    );
    assert_eq!(status, 400);
    let msg = payload["error"]["message"].as_str().unwrap();
    assert!(msg.contains("Context override (num_ctx)"));
    assert!(!msg.contains("secret_prompt_excerpt"));

    let (generic_status, generic_payload) =
        super::sanitize_ollama_error_json(400, br#"{"error":"unknown field foo"}"#);
    assert_eq!(generic_status, 400);
    assert_eq!(
        generic_payload["error"]["message"].as_str(),
        Some("Ollama rejected the request as invalid")
    );
}
