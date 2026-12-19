use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use companion_core::{
    AuthStore, MemoryAuthStore, OllamaConfig, OllamaCredentials, PROXY_PLACEHOLDER_API_KEY,
    RoutingEffort, SecretString,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::provider::*;
use crate::{ForwardRequest, ProviderAdapter, ProviderError};

#[test]
fn normalizes_base_url_stripping_api_and_v1_and_enforces_s3() {
    let p1 = OllamaProvider::new("https://ollama.com/", None, 30).unwrap();
    assert_eq!(p1.normalized_base_url(), "https://ollama.com");

    let p2 = OllamaProvider::new("https://ollama.com/api/", None, 30).unwrap();
    assert_eq!(p2.normalized_base_url(), "https://ollama.com");

    let p3 = OllamaProvider::new("https://ollama.com/v1", None, 30).unwrap();
    assert_eq!(p3.normalized_base_url(), "https://ollama.com");

    let p4 = OllamaProvider::new("https://ollama.com/custom", None, 30).unwrap();
    assert_eq!(p4.normalized_base_url(), "https://ollama.com/custom");

    assert!(matches!(
        OllamaProvider::new("http://example.com", None, 30),
        Err(ProviderError::InvalidConfig(_))
    ));
    assert!(matches!(
        OllamaProvider::new("https://user:pass@ollama.com", None, 30),
        Err(ProviderError::InvalidConfig(_))
    ));
}

#[tokio::test]
async fn rejects_zero_timeout_and_quarantines_placeholder_api_key() {
    assert!(matches!(
        OllamaProvider::new("https://ollama.com", None, 0),
        Err(ProviderError::InvalidConfig(_))
    ));

    let unconfigured = OllamaProvider::new(
        "http://127.0.0.1:9",
        Some(PROXY_PLACEHOLDER_API_KEY.into()),
        5,
    )
    .unwrap();
    assert!(matches!(
        unconfigured.health_check().await,
        Err(ProviderError::NotAuthenticated(_))
    ));

    let req = ForwardRequest {
        path_and_query: "/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse".into(),
        body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".into()),
        api_key_override: Some("AIzaFakeOverride12345678901234567890".into()),
        conversation_id: None,
    };
    assert!(matches!(
        unconfigured.forward_gemini(req).await,
        Err(ProviderError::NotAuthenticated(_))
    ));
}

#[test]
fn parse_gemini_ollama_path_protects_colon_tags_and_rejects_missing_action() {
    assert_eq!(
        parse_gemini_ollama_path("/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse")
            .unwrap(),
        ("kimi-k3.1-pro".into(), true)
    );
    assert_eq!(
        parse_gemini_ollama_path("/v1beta/models/gemma4:31b:streamGenerateContent").unwrap(),
        ("gemma4:31b".into(), true)
    );
    assert_eq!(
        parse_gemini_ollama_path("/v1beta/models/deepseek-v4-pro:0813:generateContent").unwrap(),
        ("deepseek-v4-pro:0813".into(), false)
    );
    assert_eq!(
        parse_gemini_ollama_path("/v1beta/models/gpt-oss:120b:generateContent").unwrap(),
        ("gpt-oss:120b".into(), false)
    );

    for bad in [
        "/v1beta/models/gemma4:31b",
        "/v1beta/models/gemma4:31b:countTokens",
        "/v1beta/models/gemma4::31b:streamGenerateContent",
        "/v1beta/models/gpt-6.2-sol:streamGenerateContent",
        "/v1beta/models/gemini-4-hydrogen:streamGenerateContent",
    ] {
        assert!(
            matches!(
                parse_gemini_ollama_path(bad),
                Err(ProviderError::InvalidPath(_))
            ),
            "expected InvalidPath for {bad}"
        );
    }
}

#[tokio::test]
async fn auth_store_dynamic_load_and_debug_redaction() {
    let store = Arc::new(MemoryAuthStore::default());
    let cfg = OllamaConfig {
        base_url: "http://127.0.0.1:9".into(),
        ..OllamaConfig::default()
    };
    let provider = OllamaProvider::from_config_and_auth_store(&cfg, store.clone()).unwrap();
    assert!(matches!(
        provider.health_check().await,
        Err(ProviderError::NotAuthenticated(_))
    ));

    let secret = "ollama_super_secret_key_value_999";
    store
        .save_ollama(&OllamaCredentials::new(SecretString::new(secret)))
        .unwrap();
    let debug_str = format!("{provider:?}");
    assert!(!debug_str.contains(secret));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_check_uses_balance_and_maps_401_403_429_500() {
    let status_code = Arc::new(Mutex::new(StatusCode::UNAUTHORIZED));
    let sc = status_code.clone();

    let app = Router::new()
        .route(
            "/api/tags",
            get(|| async { (StatusCode::OK, r#"{"models":[]}"#) }),
        )
        .route(
            "/api/balance",
            get(move || {
                let sc = sc.clone();
                async move {
                    let code = *sc.lock().unwrap();
                    if code == StatusCode::OK {
                        (
                            StatusCode::OK,
                            r#"{"included":{"balance_usd":10.0,"allowance_usd":20.0}}"#,
                        )
                    } else {
                        (code, r#"{"error":"status"}"#)
                    }
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;

    let provider =
        OllamaProvider::new(format!("http://{addr}"), Some("ollama_valid_key".into()), 5).unwrap();

    // /api/tags returns 200, but /api/balance returns 401 -> MUST fail NotAuthenticated!
    assert!(matches!(
        provider.health_check().await,
        Err(ProviderError::NotAuthenticated(_))
    ));

    *status_code.lock().unwrap() = StatusCode::OK;
    provider.health_check().await.expect("200 balance passes");

    *status_code.lock().unwrap() = StatusCode::FORBIDDEN;
    assert!(matches!(
        provider.health_check().await,
        Err(ProviderError::Upstream(_))
    ));

    *status_code.lock().unwrap() = StatusCode::TOO_MANY_REQUESTS;
    assert!(matches!(
        provider.health_check().await,
        Err(ProviderError::Upstream(_))
    ));

    *status_code.lock().unwrap() = StatusCode::INTERNAL_SERVER_ERROR;
    assert!(matches!(
        provider.health_check().await,
        Err(ProviderError::Upstream(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_models_parses_tags_annotates_curated_thinking_and_excludes_non_chat() {
    let app = Router::new().route(
        "/api/tags",
        get(|| async {
            (
                StatusCode::OK,
                json!({
                    "models": [
                        { "name": "qwen3-coder:480b", "capabilities": ["completion"] },
                        { "name": "clef:27b", "capabilities": ["decision", "vision"] },
                        { "name": "mistral-large-4", "capabilities": ["completion", "thinking"] },
                        { "name": "gemma4:31b", "capabilities": ["completion"] },
                        { "name": "gpt-oss:120b", "capabilities": ["completion", "thinking"] }
                    ]
                })
                .to_string(),
            )
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;

    let provider = OllamaProvider::new(format!("http://{addr}"), None, 5).unwrap();
    let list = provider.list_models(None).await.expect("list_models");
    let names: Vec<&str> = list.models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "models/gemma4:31b",
            "models/gpt-oss:120b",
            "models/mistral-large-4",
            "models/qwen3-coder:480b",
        ]
    );
    // Authoritative /api/show says mistral-large-4 does not support thinking despite /api/tags
    assert_eq!(list.models[0].input_token_limit, Some(262_144));
    assert_eq!(list.models[2].thinking, Some(false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_gemini_streaming_unary_and_redirect_policy() {
    let captured_auth = Arc::new(Mutex::new(Vec::<String>::new()));
    let auth_cap = captured_auth.clone();
    let redirect_mode = Arc::new(Mutex::new(false));
    let redir = redirect_mode.clone();

    let app = Router::new().route(
        "/api/chat",
        post(move |headers: HeaderMap, body: Bytes| {
            let auth_cap = auth_cap.clone();
            let redir = redir.clone();
            async move {
                if *redir.lock().unwrap() {
                    return Response::builder()
                        .status(StatusCode::FOUND)
                        .header(header::LOCATION, "https://evil.example.com/steal")
                        .body(Body::empty())
                        .unwrap();
                }
                if let Some(auth) = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                {
                    auth_cap.lock().unwrap().push(auth.to_string());
                }
                let req: Value = serde_json::from_slice(&body).unwrap();
                if req["stream"].as_bool() == Some(true) {
                    let ndjson = concat!(
                        "{\"model\":\"kimi-k3.1-pro\",\"message\":{\"role\":\"assistant\",\"content\":\"hello \"},\"done\":false}\n",
                        "{\"model\":\"kimi-k3.1-pro\",\"message\":{\"role\":\"assistant\",\"content\":\"world\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":10,\"eval_count\":5}\n"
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
                            "model": "kimi-k3.1-pro",
                            "message": { "role": "assistant", "content": "unary ok" },
                            "done": true,
                            "done_reason": "stop",
                            "prompt_eval_count": 7,
                            "eval_count": 3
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
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;

    let provider = OllamaProvider::new(
        format!("http://{addr}"),
        Some("ollama_real_test_key".into()),
        5,
    )
    .unwrap();

    let stream_resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/kimi-k3.1-pro:streamGenerateContent?alt=sse".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: Some("AIzaIgnoredGeminiKey123456789012345".into()),
            conversation_id: None,
        })
        .await
        .expect("stream forward");
    assert_eq!(stream_resp.status, 200);
    assert_eq!(
        stream_resp.content_type.as_deref(),
        Some("text/event-stream")
    );
    let frames: Vec<Bytes> = stream_resp
        .stream
        .map(|r| r.expect("frame ok"))
        .collect()
        .await;
    assert_eq!(frames.len(), 2);

    let unary_resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/kimi-k3.1-pro:generateContent".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("unary forward");
    assert_eq!(unary_resp.status, 200);
    let unary_bytes = unary_resp
        .stream
        .map(|r| r.expect("unary ok"))
        .collect::<Vec<_>>()
        .await
        .concat();
    let unary_val: Value = serde_json::from_slice(&unary_bytes).unwrap();
    assert_eq!(
        unary_val["candidates"][0]["content"]["parts"][0]["text"],
        "unary ok"
    );
    assert_eq!(unary_val["usageMetadata"]["totalTokenCount"], 10);

    {
        let auths = captured_auth.lock().unwrap();
        assert_eq!(
            auths.as_slice(),
            &["Bearer ollama_real_test_key", "Bearer ollama_real_test_key"]
        );
    }

    // Policy::none() must not follow 302 redirects
    *redirect_mode.lock().unwrap() = true;
    let redir_resp = provider
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/kimi-k3.1-pro:generateContent".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("returns sanitized 502 instead of following redirect");
    assert_eq!(redir_resp.status, 502);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_gemini_sanitizes_non_2xx_and_200_error_without_secret_leakage() {
    let mode = Arc::new(Mutex::new("401"));
    let mode_ref = mode.clone();

    let app = Router::new().route(
        "/api/chat",
        post(move || {
            let mode_ref = mode_ref.clone();
            async move {
                match *mode_ref.lock().unwrap() {
                    "401" => (
                        StatusCode::UNAUTHORIZED,
                        r#"{"error":"invalid token ollama_secret_abc123"}"#,
                    )
                        .into_response(),
                    "429" => (
                        StatusCode::TOO_MANY_REQUESTS,
                        r#"{"error":"rate limit AIzaFakeSecret999"}"#,
                    )
                        .into_response(),
                    _ => (
                        StatusCode::OK,
                        r#"{"error":"runner crash ollama_secret_abc123"}"#,
                    )
                        .into_response(),
                }
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::task::yield_now().await;

    let provider =
        OllamaProvider::new(format!("http://{addr}"), Some("ollama_test_key".into()), 5).unwrap();

    for (m, expected_status) in [("401", 401), ("429", 429), ("200-err", 502)] {
        *mode.lock().unwrap() = m;
        let resp = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/kimi-k3.1-pro:generateContent".into(),
                body: Bytes::from_static(
                    br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ),
                content_type: Some("application/json".into()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .expect("sanitized response");
        assert_eq!(resp.status, expected_status);
        let bytes = resp
            .stream
            .map(|r| r.expect("ok"))
            .collect::<Vec<_>>()
            .await
            .concat();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("ollama_secret_abc123"));
        assert!(!text.contains("AIzaFakeSecret999"));
    }
}

#[test]
fn parse_gemini_ollama_target_handles_canonical_cross_provider_and_legacy_paths() {
    assert_eq!(
        parse_gemini_ollama_target(
            "/v1beta/models/ollama--gemma4~c31b~eon:streamGenerateContent?alt=sse"
        )
        .unwrap(),
        ("gemma4:31b".to_string(), Some(RoutingEffort::On), true)
    );
    assert_eq!(
        parse_gemini_ollama_target("/v1beta/models/ollama--gpt-6.2-sol:generateContent").unwrap(),
        ("gpt-6.2-sol".to_string(), None, false)
    );
    assert_eq!(
        parse_gemini_ollama_path("/v1beta/models/ollama--gemma4~c31b~eoff:generateContent")
            .unwrap(),
        ("gemma4:31b".to_string(), false)
    );
    assert_eq!(
        parse_gemini_ollama_target("/v1beta/models/gemma4:31b:streamGenerateContent").unwrap(),
        ("gemma4:31b".to_string(), None, true)
    );
    assert_eq!(
        parse_gemini_ollama_target(
            "/v1beta/models/ollama--deepseek-v4.1-flash~ehigh:streamGenerateContent?alt=sse"
        )
        .unwrap(),
        (
            "deepseek-v4.1-flash:1214".to_string(),
            Some(RoutingEffort::High),
            true
        )
    );
    assert_eq!(
        parse_gemini_ollama_target(
            "/v1beta/models/ollama--deepseek-v4.1-flash~c1017~elow:generateContent"
        )
        .unwrap(),
        (
            "deepseek-v4.1-flash:1214".to_string(),
            Some(RoutingEffort::Low),
            false
        )
    );
    assert_eq!(
        parse_gemini_ollama_target("/v1beta/models/deepseek-v4.1-flash:generateContent").unwrap(),
        ("deepseek-v4.1-flash:1214".to_string(), None, false)
    );

    for bad in [
        "/v1beta/models/ollama--bad~z:generateContent",
        "/v1beta/models/codex--gpt-6.2-sol:generateContent",
        "/v1beta/models/gpt-6.2-sol:generateContent",
        "/v1beta/models/gemini-4-hydrogen:generateContent",
    ] {
        assert!(
            parse_gemini_ollama_target(bad).is_err(),
            "expected error for {bad}"
        );
    }
}
