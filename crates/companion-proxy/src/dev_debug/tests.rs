use std::fs::{self, FileTimes};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::SystemTime;

use axum::Router;
use axum::body::Body;
use axum::routing::post;
use companion_core::dev_debug::{
    CapturedBodyFormat, DEFAULT_DEBUG_TTL_SECS, DebugCaptureRecord, DebugConfig,
};
use companion_core::{
    ApiKey, AuthStore, CloudCodeUpstream, CodexAuthMode, CodexCredentials, Config, FileAuthStore,
    MemoryAuthStore, NoopUsageSink, OllamaCredentials, OpenCodeGoCredentials,
    OpenRouterCredentials, SecretString,
};
use http::header;
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;

use super::*;
use crate::{ProxyState, ProxyStateOptions, build_router};

fn read_capture_records(cache_dir: &Path) -> Vec<(PathBuf, String, DebugCaptureRecord)> {
    if !cache_dir.exists() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(cache_dir).unwrap().filter_map(Result::ok) {
        let p = entry.path();
        if p.is_dir() {
            for sub in fs::read_dir(&p).unwrap().filter_map(Result::ok) {
                let sp = sub.path();
                if sp
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(companion_core::dev_debug::is_capture_filename)
                {
                    entries.push(sp);
                }
            }
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(companion_core::dev_debug::is_capture_filename)
        {
            entries.push(p);
        }
    }
    entries.sort_by_key(|p| {
        let mtime = fs::metadata(p).ok().and_then(|m| m.modified().ok());
        (mtime, p.file_name().map(std::ffi::OsStr::to_os_string))
    });
    entries
        .into_iter()
        .map(|p| {
            let raw = fs::read_to_string(&p).unwrap();
            let rec: DebugCaptureRecord = serde_json::from_str(&raw).unwrap();
            (p, raw, rec)
        })
        .collect()
}

async fn spawn_axum_upstream(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn codex_test_creds(token: &str) -> CodexCredentials {
    CodexCredentials {
        schema_version: companion_core::AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new(token),
        refresh_token: SecretString::new("refresh_tok_dev_debug_test"),
        id_token: None,
        account_id: "acct_dev_debug_test".to_string(),
        expires_at_ms: 4_102_444_800_000,
        quota_binding: None,
        plan_type: Some("pro".to_string()),
        email_hint: Some("d***@example.com".to_string()),
        last_refresh_utc: "2026-12-01T00:00:00Z".to_string(),
    }
}

#[test]
fn proxy_state_construction_is_strictly_synchronous_and_requires_both_debug_paths() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");

    // Only debug_config_path -> disabled (controller is None).
    let state_partial = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path.clone()),
            env_fallback: false,
            debug_config_path: Some(debug_config_path.clone()),
            debug_cache_dir: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(state_partial.dev_debug_controller().is_none());

    // Both debug_config_path and debug_cache_dir -> succeeds synchronously outside Tokio.
    let state_both = ProxyState::from_config_with_options(
        Config::default(),
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(state_both.dev_debug_controller().is_some());
    assert!(!state_both.dev_debug_controller().unwrap().cached_enabled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_passthrough_and_thought_signature_retry_capture_and_redaction() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");
    DebugConfig {
        schema_version: 1,
        enabled: true,
        ttl_secs: 3600,
    }
    .save_secure(&debug_config_path)
    .unwrap();

    let attempts_seen = Arc::new(AtomicUsize::new(0));
    let seen_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let attempts_clone = Arc::clone(&attempts_seen);
    let bodies_clone = Arc::clone(&seen_bodies);

    let upstream_app = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move |body: Bytes| {
            let attempts = Arc::clone(&attempts_clone);
            let bodies = Arc::clone(&bodies_clone);
            async move {
                let n = attempts.fetch_add(1, AtomicOrdering::SeqCst);
                bodies
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&body).to_string());
                if n == 0 {
                    axum::response::Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            r#"{"error":{"code":400,"message":"INVALID_THOUGHT_SIGNATURE","status":"INVALID_ARGUMENT"}}"#,
                        ))
                        .unwrap()
                } else {
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(
                            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"healed ok\"}]}}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5,\"totalTokenCount\":15}}\n\n",
                        ))
                        .unwrap()
                }
            }
        }),
    );
    let (upstream_url, upstream_handle) = spawn_axum_upstream(upstream_app).await;

    let secret_key = concat!("AIza", "SyDebugSecretKey12345678901234567890");
    let mut cfg = Config::default();
    cfg.providers.gemini.base_url = upstream_url;
    cfg.save_secure(&config_path).unwrap();
    let auth_store = Arc::new(MemoryAuthStore::with_gemini_key(
        ApiKey::parse_strict(secret_key).unwrap(),
    ));

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            auth_store: Some(auth_store),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();

    let router = build_router(state.clone());
    let inbound_body = serde_json::json!({
        "contents": [
            {
                "role": "model",
                "parts": [
                    { "thought": true, "thoughtSignature": "agyc:codex:v1:foreign" },
                    { "functionCall": { "name": "ping", "args": {} } }
                ]
            },
            { "role": "user", "parts": [{ "text": "retry please" }] }
        ]
    });

    let req = Request::builder()
        .method("POST")
        .uri(format!(
            "/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse&key={secret_key}"
        ))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-goog-api-key", secret_key)
        .body(Body::from(inbound_body.to_string()))
        .unwrap();

    let resp = router.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let client_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let client_text = String::from_utf8_lossy(&client_bytes);
    assert!(client_text.contains("healed ok"));

    state.shutdown_debug(Duration::from_secs(2)).await;
    upstream_handle.abort();

    assert_eq!(attempts_seen.load(AtomicOrdering::SeqCst), 2);
    let records = read_capture_records(&debug_cache_dir);
    assert_eq!(records.len(), 1);
    let (path, raw_json, rec) = &records[0];
    assert!(path.is_file());

    assert!(!raw_json.contains(secret_key));
    assert_eq!(rec.provider, "gemini");
    assert!(rec.inbound_request.url.contains("alt=sse"));
    assert!(rec.inbound_request.url.contains("key=<redacted>"));
    assert_eq!(
        rec.inbound_request
            .headers
            .get("x-goog-api-key")
            .map(String::as_str),
        Some("<redacted>")
    );

    assert_eq!(rec.upstream_attempts.len(), 2);
    assert_eq!(rec.upstream_attempts[0].attempt, 1);
    assert_eq!(
        rec.upstream_attempts[0].response.as_ref().unwrap().status,
        400
    );
    assert_eq!(rec.upstream_attempts[1].attempt, 2);
    assert_eq!(
        rec.upstream_attempts[1].response.as_ref().unwrap().status,
        200
    );
    let attempt2_req_json = rec.upstream_attempts[1]
        .request
        .body
        .as_ref()
        .unwrap()
        .json
        .as_ref()
        .unwrap()
        .to_string();
    assert!(attempt2_req_json.contains("skip_thought_signature_validator"));
    assert!(!attempt2_req_json.contains("agyc:codex:v1:foreign"));

    let client_resp = rec.client_response.as_ref().unwrap();
    assert_eq!(client_resp.status, 200);
    assert_eq!(
        client_resp.body.as_ref().unwrap().format,
        CapturedBodyFormat::Sse
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&debug_cache_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapted_providers_capture_responses_chat_and_ollama_across_stream_unary_and_errors() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");
    DebugConfig {
        schema_version: 1,
        enabled: true,
        ttl_secs: 3600,
    }
    .save_secure(&debug_config_path)
    .unwrap();

    let upstream_app = Router::new()
        .route(
            "/codex/responses",
            post(|body: Bytes| async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let model = parsed.get("model").and_then(|v| v.as_str()).unwrap_or("");
                if model.contains("6.3") {
                    return axum::response::Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"error":{"message":"rate limited","code":"rate_limit_exceeded"}}"#))
                        .unwrap();
                }
                let sse = concat!(
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"codex ok\"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3,\"total_tokens\":8}}}\n\n",
                    "data: [DONE]\n\n"
                );
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .unwrap()
            }),
        )
        .route(
            "/openrouter/chat/completions",
            post(|body: Bytes| async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let stream = parsed.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
                if stream {
                    let sse = concat!(
                        "data: {\"id\":\"chat_1\",\"choices\":[{\"delta\":{\"content\":\"or stream\"}}]}\n\n",
                        "data: {\"id\":\"chat_1\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"total_tokens\":6}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(sse))
                        .unwrap()
                } else {
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"id":"chat_u","choices":[{"message":{"role":"assistant","content":"or unary"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#))
                        .unwrap()
                }
            }),
        )
        .route(
            "/ollama/api/chat",
            post(|body: Bytes| async move {
                let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let stream = parsed.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);
                if stream {
                    let ndjson = concat!(
                        "{\"model\":\"gemma4:31b\",\"message\":{\"role\":\"assistant\",\"content\":\"ollama stream\"},\"done\":false}\n",
                        "{\"model\":\"gemma4:31b\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"prompt_eval_count\":7,\"eval_count\":3}\n"
                    );
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                        .body(Body::from(ndjson))
                        .unwrap()
                } else {
                    axum::response::Response::builder()
                        .status(StatusCode::BAD_GATEWAY)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"error":"ollama backend error"}"#))
                        .unwrap()
                }
            }),
        )
        .route(
            "/ocgo/openai/v1/responses",
            post(|| async move {
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"id":"resp_unary","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ocgo unary"}]}],"usage":{"input_tokens":6,"output_tokens":2,"total_tokens":8}}"#))
                    .unwrap()
            }),
        );
    let (upstream_url, upstream_handle) = spawn_axum_upstream(upstream_app).await;

    let mut cfg = Config::default();
    cfg.providers.codex.base_url = format!("{upstream_url}/codex");
    cfg.providers.openrouter.base_url = format!("{upstream_url}/openrouter");
    cfg.providers.ollama.base_url = format!("{upstream_url}/ollama");
    cfg.providers.opencode_go.base_url = format!("{upstream_url}/ocgo");
    cfg.save_secure(&config_path).unwrap();

    let file_store = FileAuthStore::for_config_path(&config_path).unwrap();
    let codex_secret = "codex_access_secret_token_1234567890";
    let or_secret = "sk-or-v1-secret-openrouter-key-123456";
    let ollama_secret = "ollama_secret_key_1234567890";
    let ocgo_secret = "ocgo_secret_key_1234567890";

    file_store
        .save_codex(&codex_test_creds(codex_secret))
        .unwrap();
    file_store
        .save_openrouter(&OpenRouterCredentials::parse(or_secret).unwrap())
        .unwrap();
    file_store
        .save_ollama(&OllamaCredentials::parse(ollama_secret).unwrap())
        .unwrap();
    file_store
        .save_opencode_go(&OpenCodeGoCredentials::parse(ocgo_secret).unwrap())
        .unwrap();

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();
    let router = build_router(state.clone());

    let cases = vec![
        (
            "/v1beta/models/codex--gpt-5.4:streamGenerateContent?alt=sse",
            StatusCode::OK,
        ),
        (
            "/v1beta/models/codex--gpt-5.4:generateContent",
            StatusCode::OK,
        ),
        (
            "/v1beta/models/codex--gpt-6.3-astra:generateContent",
            StatusCode::TOO_MANY_REQUESTS,
        ),
        (
            "/v1beta/models/or--anthropic~sclaude-sonnet-4.6~ehigh:streamGenerateContent?alt=sse",
            StatusCode::OK,
        ),
        (
            "/v1beta/models/or--anthropic~sclaude-sonnet-4.6~ehigh:generateContent",
            StatusCode::OK,
        ),
        (
            "/v1beta/models/ollama--gemma4~c31b~eon:streamGenerateContent?alt=sse",
            StatusCode::OK,
        ),
        (
            "/v1beta/models/ollama--gemma4~c31b~eon:generateContent",
            StatusCode::BAD_GATEWAY,
        ),
        (
            "/v1beta/models/ocgo--gpt-6-luna:generateContent",
            StatusCode::OK,
        ),
    ];

    for (uri, expected_status) in cases {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
            ))
            .unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), expected_status, "uri={uri}");
        let _ = resp.into_body().collect().await.unwrap();
    }

    state.shutdown_debug(Duration::from_secs(2)).await;
    upstream_handle.abort();

    let records = read_capture_records(&debug_cache_dir);
    assert_eq!(records.len(), 8);

    for (_path, raw_json, rec) in &records {
        assert!(!raw_json.contains(codex_secret));
        assert!(!raw_json.contains(or_secret));
        assert!(!raw_json.contains(ollama_secret));
        assert!(!raw_json.contains(ocgo_secret));
        assert_eq!(rec.upstream_attempts.len(), 1);
        let attempt = &rec.upstream_attempts[0];
        assert!(attempt.request.body.is_some());
        assert!(attempt.response.is_some());
        assert!(rec.client_response.is_some());
    }

    // Verify raw upstream formats were preserved per provider:
    // Codex SSE (both streaming and force_stream unary)
    assert_eq!(
        records[0].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Sse
    );
    assert_eq!(
        records[1].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Sse
    );
    // Codex non-2xx
    assert_eq!(
        records[2].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .status,
        429
    );
    // OpenRouter streaming SSE + unary JSON
    assert_eq!(
        records[3].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Sse
    );
    assert_eq!(
        records[4].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Json
    );
    // Ollama streaming NDJSON + non-2xx
    assert_eq!(
        records[5].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Ndjson
    );
    assert_eq!(
        records[6].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .status,
        502
    );
    // OpenCode Go Responses unary (force_stream == false)
    assert_eq!(
        records[7].2.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Json
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloudcode_builtin_captures_uncompressed_and_omits_compressed() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");
    DebugConfig {
        schema_version: 1,
        enabled: true,
        ttl_secs: 3600,
    }
    .save_secure(&debug_config_path)
    .unwrap();

    let compressed_bytes = Bytes::from_static(&[0x1f, 0x8b, 0x08, 0x00, 0xde, 0xad, 0xbe, 0xef]);
    let compressed_clone = compressed_bytes.clone();

    let upstream_app = Router::new()
        .route(
            "/v1internal:streamGenerateContent",
            post(|| async move {
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(
                        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"builtin ok\"}]}}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":3,\"totalTokenCount\":5}}}\n\n",
                    ))
                    .unwrap()
            }),
        )
        .route(
            "/v1internal:generateContent",
            post(move || {
                let bytes = compressed_clone.clone();
                async move {
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::CONTENT_ENCODING, "gzip")
                        .body(Body::from(bytes))
                        .unwrap()
                }
            }),
        );
    let (upstream_url, upstream_handle) = spawn_axum_upstream(upstream_app).await;

    let mut cfg = Config::default();
    cfg.cloudcode.upstream = CloudCodeUpstream::parse(&upstream_url).unwrap();
    cfg.save_secure(&config_path).unwrap();

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();
    let router = build_router(state.clone());

    let req_sse = Request::builder()
        .method("POST")
        .uri("/v1internal:streamGenerateContent?alt=sse")
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::AUTHORIZATION,
            "Bearer builtin_oauth_secret_1234567890",
        )
        .header(header::HOST, "127.0.0.1:24141")
        .header("x-sidecar-token", "sidecar-secret")
        .header(header::COOKIE, "session=localhost-secret")
        .header("x-aicode-account-track", "consumer")
        .body(Body::from(r#"{"model":"gemini-3.5","request":{}}"#))
        .unwrap();
    let resp_sse = router.clone().oneshot(req_sse).await.unwrap();
    assert_eq!(resp_sse.status(), StatusCode::OK);
    let _ = resp_sse.into_body().collect().await.unwrap();

    let req_gz = Request::builder()
        .method("POST")
        .uri("/v1internal:generateContent")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"model":"gemini-3.5","request":{}}"#))
        .unwrap();
    let resp_gz = router.oneshot(req_gz).await.unwrap();
    assert_eq!(resp_gz.status(), StatusCode::OK);
    let gz_out = resp_gz.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(gz_out, compressed_bytes);

    state.shutdown_debug(Duration::from_secs(2)).await;
    upstream_handle.abort();

    let records = read_capture_records(&debug_cache_dir);
    assert_eq!(records.len(), 2);

    let (_p0, raw0, rec0) = &records[0];
    assert!(!raw0.contains("builtin_oauth_secret_1234567890"));
    assert!(!raw0.contains("sidecar-secret"));
    assert!(!raw0.contains("localhost-secret"));
    assert_eq!(rec0.provider, "antigravity");
    assert_eq!(
        rec0.inbound_request
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("Bearer <redacted>")
    );
    assert_eq!(
        rec0.inbound_request
            .headers
            .get("x-sidecar-token")
            .map(String::as_str),
        Some("<redacted>")
    );
    assert_eq!(
        rec0.inbound_request
            .headers
            .get("cookie")
            .map(String::as_str),
        Some("<redacted>")
    );
    let attempt_req = &rec0.upstream_attempts[0].request;
    assert_eq!(
        attempt_req.url,
        format!("{upstream_url}/v1internal:streamGenerateContent?alt=sse")
    );
    assert!(!attempt_req.url.contains("127.0.0.1:24141"));
    assert_eq!(
        attempt_req.headers.get("authorization").map(String::as_str),
        Some("Bearer <redacted>")
    );
    assert_eq!(
        attempt_req
            .headers
            .get("x-aicode-account-track")
            .map(String::as_str),
        Some("consumer")
    );
    assert!(!attempt_req.headers.contains_key("host"));
    assert!(!attempt_req.headers.contains_key("x-sidecar-token"));
    assert!(!attempt_req.headers.contains_key("cookie"));
    for value in attempt_req.headers.values() {
        assert!(
            !value.contains("127.0.0.1:24141"),
            "outbound generation capture must not carry loopback host value"
        );
    }
    assert_eq!(
        rec0.upstream_attempts[0]
            .response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Sse
    );
    assert_eq!(
        rec0.client_response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .format,
        CapturedBodyFormat::Sse
    );

    let rec1 = &records[1].2;
    let up_body1 = rec1.upstream_attempts[0]
        .response
        .as_ref()
        .unwrap()
        .body
        .as_ref()
        .unwrap();
    assert_eq!(up_body1.format, CapturedBodyFormat::Omitted);
    assert_eq!(
        up_body1.omitted_reason.as_deref(),
        Some("compressed upstream response")
    );
    let cli_body1 = rec1
        .client_response
        .as_ref()
        .unwrap()
        .body
        .as_ref()
        .unwrap();
    assert_eq!(cli_body1.format, CapturedBodyFormat::Omitted);
    assert_eq!(
        cli_body1.omitted_reason.as_deref(),
        Some("compressed upstream response")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloudcode_metadata_captures_hourly_jsonl_with_actual_outbound_headers_only_when_enabled() {
    use axum::extract::OriginalUri;
    use http::HeaderMap;

    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");
    DebugConfig {
        schema_version: 1,
        enabled: true,
        ttl_secs: 3600,
    }
    .save_secure(&debug_config_path)
    .unwrap();

    let seen: Arc<Mutex<Vec<(String, HeaderMap)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_la = Arc::clone(&seen);
    let seen_fetch = Arc::clone(&seen);
    let upstream_app = Router::new()
        .route(
            "/v1internal:loadCodeAssist",
            post(
                move |OriginalUri(uri): OriginalUri, headers: HeaderMap| {
                    let seen = Arc::clone(&seen_la);
                    async move {
                        seen.lock().unwrap().push((uri.to_string(), headers));
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"paidTier":{"id":"g1-pro-tier","usesGcpTos":false}}"#,
                        )
                    }
                },
            ),
        )
        .route(
            "/v1internal:fetchAvailableModels",
            post(
                move |OriginalUri(uri): OriginalUri, headers: HeaderMap| {
                    let seen = Arc::clone(&seen_fetch);
                    async move {
                        seen.lock().unwrap().push((uri.to_string(), headers));
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"models":{"gemini-4-neon":{"displayName":"Gemini 4 Neon","model":"gemini-4-neon"}}}"#,
                        )
                    }
                },
            ),
        );
    let (upstream_url, upstream_handle) = spawn_axum_upstream(upstream_app).await;

    let mut cfg = Config::default();
    cfg.cloudcode.upstream = CloudCodeUpstream::parse(&upstream_url).unwrap();
    cfg.save_secure(&config_path).unwrap();
    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();
    let router = build_router(state.clone());

    let fetch_body = r#"{"entitlement":{"userTier":"STANDARD"}}"#;
    let req_fetch = Request::builder()
        .method("POST")
        .uri("/v1internal:fetchAvailableModels")
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::AUTHORIZATION,
            "Bearer metadata_oauth_secret_1234567890",
        )
        .header(header::HOST, "127.0.0.1:24141")
        .header(header::CONTENT_LENGTH, fetch_body.len().to_string())
        .header(header::COOKIE, "session=localhost-secret")
        .header("x-antigravity-csrf-token", "csrf-secret")
        .header("x-aicode-account-track", "consumer")
        .header("x-future-required-header", "future")
        .header("x-goog-user-project", "billing-project-id")
        .header(header::ACCEPT_ENCODING, "gzip, br")
        .body(Body::from(fetch_body))
        .unwrap();
    let resp_fetch = router.clone().oneshot(req_fetch).await.unwrap();
    assert_eq!(resp_fetch.status(), StatusCode::OK);
    let _ = resp_fetch.into_body().collect().await.unwrap();

    let req_la = Request::builder()
        .method("POST")
        .uri("/v1internal:loadCodeAssist")
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::AUTHORIZATION,
            "Bearer metadata_oauth_secret_1234567890",
        )
        .header(header::HOST, "127.0.0.1:24141")
        .header(header::CONTENT_LENGTH, "2")
        .header(header::COOKIE, "session=localhost-secret")
        .header("x-antigravity-csrf-token", "csrf-secret")
        .header("x-aicode-account-track", "consumer")
        .header("x-future-required-header", "future")
        .header(header::ACCEPT_ENCODING, "gzip, br")
        .body(Body::from("{}"))
        .unwrap();
    let resp_la = router.oneshot(req_la).await.unwrap();
    assert_eq!(resp_la.status(), StatusCode::OK);
    let _ = resp_la.into_body().collect().await.unwrap();

    state.shutdown_debug(Duration::from_secs(2)).await;
    upstream_handle.abort();

    let metadata_dir = debug_cache_dir.join("_metadata");
    let mut files: Vec<PathBuf> = fs::read_dir(&metadata_dir)
        .expect("metadata dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    files.retain(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(companion_core::dev_debug::is_metadata_capture_filename)
    });
    assert!(!files.is_empty(), "expected hourly metadata jsonl file(s)");
    let mut raw = String::new();
    for path in &files {
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap();
        assert!(
            companion_core::dev_debug::is_metadata_capture_filename(fname),
            "unexpected metadata filename: {fname}"
        );
        raw.push_str(&fs::read_to_string(path).expect("read metadata jsonl"));
    }
    assert!(!raw.contains("metadata_oauth_secret_1234567890"));
    assert!(!raw.contains("localhost-secret"));
    assert!(!raw.contains("csrf-secret"));
    assert!(!raw.contains("billing-project-id"));
    let mut records: Vec<DebugCaptureRecord> = raw
        .lines()
        .map(|line| serde_json::from_str(line).expect("parse metadata line"))
        .collect();
    assert_eq!(
        records.len(),
        2,
        "loadCodeAssist + fetchAvailableModels captures"
    );
    records.sort_by_key(|r| r.model.clone());
    let fetch_rec = records
        .iter()
        .find(|r| r.model.as_deref() == Some("fetchAvailableModels"))
        .expect("fetchAvailableModels capture");
    let la_rec = records
        .iter()
        .find(|r| r.model.as_deref() == Some("loadCodeAssist"))
        .expect("loadCodeAssist capture");

    for rec in [fetch_rec, la_rec] {
        assert_eq!(rec.provider, "antigravity");
        assert_eq!(
            rec.inbound_request.body.as_ref().unwrap().format,
            CapturedBodyFormat::Omitted
        );
        assert_eq!(rec.upstream_attempts.len(), 1);
        assert_eq!(
            rec.upstream_attempts[0]
                .request
                .body
                .as_ref()
                .unwrap()
                .format,
            CapturedBodyFormat::Omitted
        );
        assert_eq!(
            rec.upstream_attempts[0]
                .response
                .as_ref()
                .unwrap()
                .body
                .as_ref()
                .unwrap()
                .format,
            CapturedBodyFormat::Omitted
        );
        assert_eq!(
            rec.client_response
                .as_ref()
                .unwrap()
                .body
                .as_ref()
                .unwrap()
                .format,
            CapturedBodyFormat::Omitted
        );
        let req_headers = &rec.upstream_attempts[0].request.headers;
        assert_eq!(
            req_headers.get("authorization").map(String::as_str),
            Some("Bearer <redacted>")
        );
        assert_eq!(
            req_headers
                .get("x-aicode-account-track")
                .map(String::as_str),
            Some("consumer")
        );
        assert!(
            !req_headers.contains_key("x-future-required-header"),
            "custom upstream allowlist must drop unknown headers from the recorded outbound attempt"
        );
        assert_eq!(
            req_headers.get("accept-encoding").map(String::as_str),
            Some("identity")
        );
        for absent in [
            "host",
            "content-length",
            "cookie",
            "x-antigravity-csrf-token",
        ] {
            assert!(
                !req_headers.contains_key(absent),
                "outbound capture must not carry {absent}"
            );
        }
    }
    assert!(
        !fetch_rec.upstream_attempts[0]
            .request
            .headers
            .contains_key("x-goog-user-project"),
        "enterprise fetchAvailableModels must strip x-goog-user-project"
    );
    assert_eq!(
        fetch_rec.upstream_attempts[0].request.url,
        format!("{upstream_url}/v1internal:fetchAvailableModels")
    );
    assert_eq!(
        la_rec.upstream_attempts[0].request.url,
        format!("{upstream_url}/v1internal:loadCodeAssist")
    );

    // Wire-level check on what actually reached the mock upstream.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (uri, headers) in seen.iter() {
        assert!(uri.starts_with("/v1internal:"));
        assert_eq!(
            headers
                .get(header::ACCEPT_ENCODING)
                .and_then(|v| v.to_str().ok()),
            Some("identity")
        );
        assert_eq!(
            headers
                .get("x-aicode-account-track")
                .and_then(|v| v.to_str().ok()),
            Some("consumer")
        );
        assert!(!headers.contains_key("x-future-required-header"));
        for absent in ["cookie", "x-antigravity-csrf-token", "x-goog-user-project"] {
            assert!(
                !headers.contains_key(absent),
                "wire request must not carry {absent}"
            );
        }
        assert_ne!(
            headers.get(header::HOST).and_then(|v| v.to_str().ok()),
            Some("127.0.0.1:24141")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cloudcode_metadata_not_captured_when_debug_disabled() {
    use http::HeaderMap;

    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");
    // debug.json exists but enabled=false -> no capture directory or metadata file may be written.
    DebugConfig {
        schema_version: 1,
        enabled: false,
        ttl_secs: 3600,
    }
    .save_secure(&debug_config_path)
    .unwrap();

    let seen = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen);
    let upstream_app = Router::new().route(
        "/v1internal:loadCodeAssist",
        post(move |_: HeaderMap| {
            let seen = Arc::clone(&seen_clone);
            async move {
                seen.fetch_add(1, AtomicOrdering::SeqCst);
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"paidTier":{"id":"g1-pro-tier","usesGcpTos":false}}"#,
                )
            }
        }),
    );
    let (upstream_url, upstream_handle) = spawn_axum_upstream(upstream_app).await;
    let mut cfg = Config::default();
    cfg.cloudcode.upstream = CloudCodeUpstream::parse(&upstream_url).unwrap();
    cfg.save_secure(&config_path).unwrap();
    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();
    let router = build_router(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/v1internal:loadCodeAssist")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, "2")
        .body(Body::from("{}"))
        .unwrap();
    let resp = router.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = resp.into_body().collect().await.unwrap();
    assert_eq!(seen.load(AtomicOrdering::SeqCst), 1);
    state.shutdown_debug(Duration::from_secs(2)).await;
    upstream_handle.abort();
    assert!(
        !debug_cache_dir.join("_metadata").exists(),
        "debug disabled must not create metadata capture files"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn early_error_capture_records_unauthenticated_and_upstream_transport_failures() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");
    DebugConfig {
        schema_version: 1,
        enabled: true,
        ttl_secs: 3600,
    }
    .save_secure(&debug_config_path)
    .unwrap();

    let closed_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let mut cfg = Config::default();
    cfg.providers.gemini.base_url = format!("http://{closed_addr}");
    cfg.save_secure(&config_path).unwrap();
    let auth_store = Arc::new(MemoryAuthStore::with_gemini_key(
        ApiKey::parse_strict(concat!("AIza", "SyEarlyErrKey12345678901234567890")).unwrap(),
    ));

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            auth_store: Some(auth_store),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();
    let router = build_router(state.clone());

    // 1. Unauthenticated Codex -> 401 early error
    let req_unauth = Request::builder()
        .method("POST")
        .uri("/v1beta/models/codex--gpt-5.4:generateContent")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"contents":[]}"#))
        .unwrap();
    let resp_unauth = router.clone().oneshot(req_unauth).await.unwrap();
    assert_eq!(resp_unauth.status(), StatusCode::UNAUTHORIZED);

    // 2. Closed Gemini upstream -> 503 early error
    let req_conn_err = Request::builder()
        .method("POST")
        .uri("/v1beta/models/gemini-4-hydrogen:generateContent")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"contents":[]}"#))
        .unwrap();
    let resp_conn = router.oneshot(req_conn_err).await.unwrap();
    assert_eq!(resp_conn.status(), StatusCode::SERVICE_UNAVAILABLE);

    state.shutdown_debug(Duration::from_secs(2)).await;

    let records = read_capture_records(&debug_cache_dir);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].2.provider, "openai-codex");
    assert_eq!(records[0].2.client_response.as_ref().unwrap().status, 401);
    assert!(records[0].2.error.is_some());

    assert_eq!(records[1].2.provider, "gemini");
    assert_eq!(records[1].2.client_response.as_ref().unwrap().status, 503);
    assert!(records[1].2.error.is_some());
    assert_eq!(records[1].2.upstream_attempts.len(), 1);
    assert!(records[1].2.upstream_attempts[0].error.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_delay_streaming_and_drop_order_safety() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");
    DebugConfig {
        schema_version: 1,
        enabled: true,
        ttl_secs: 3600,
    }
    .save_secure(&debug_config_path)
    .unwrap();

    let release_chunk2 = Arc::new(Notify::new());
    let release_clone = Arc::clone(&release_chunk2);

    let upstream_app = Router::new().route(
        "/v1beta/models/{*rest}",
        post(move || {
            let notify = Arc::clone(&release_clone);
            async move {
                let s = async_stream_chunks(notify);
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(s))
                    .unwrap()
            }
        }),
    );
    let (upstream_url, upstream_handle) = spawn_axum_upstream(upstream_app).await;

    let mut cfg = Config::default();
    cfg.providers.gemini.base_url = upstream_url;
    cfg.save_secure(&config_path).unwrap();
    let auth_store = Arc::new(MemoryAuthStore::with_gemini_key(
        ApiKey::parse_strict(concat!("AIza", "SyZeroDelayKey12345678901234567890")).unwrap(),
    ));

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            auth_store: Some(auth_store),
            env_fallback: false,
            debug_config_path: Some(debug_config_path),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();
    let router = build_router(state.clone());

    let req = Request::builder()
        .method("POST")
        .uri("/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"contents":[]}"#))
        .unwrap();

    let resp = router.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    // Chunk 1 must arrive immediately even though chunk 2 has not been released yet (S4).
    let first_frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .expect("chunk 1 must not be delayed")
        .unwrap()
        .unwrap();
    let chunk1 = first_frame.into_data().unwrap();
    assert!(String::from_utf8_lossy(&chunk1).contains("chunk1"));

    // Drop the response body BEFORE chunk 2 arrives -> Drop-order safety must finalize
    // tee_upstream_stream into UpstreamDebugRecorder BEFORE snapshotting.
    drop(body);
    release_chunk2.notify_one();

    state.shutdown_debug(Duration::from_secs(2)).await;
    upstream_handle.abort();

    let records = read_capture_records(&debug_cache_dir);
    assert_eq!(records.len(), 1);
    let rec = &records[0].2;
    assert_eq!(rec.upstream_attempts.len(), 1);
    let up_resp = rec.upstream_attempts[0]
        .response
        .as_ref()
        .expect("upstream stream finalized before snapshot");
    assert_eq!(up_resp.status, 200);
    let up_body = up_resp.body.as_ref().unwrap();
    assert_eq!(up_body.format, CapturedBodyFormat::Sse);
    assert_eq!(up_body.events.as_ref().unwrap().len(), 1);
    assert_eq!(
        rec.client_response
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap()
            .events
            .as_ref()
            .unwrap()
            .len(),
        1
    );
}

fn async_stream_chunks(
    notify: Arc<Notify>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold((0u8, notify), |(stage, notify)| async move {
        match stage {
            0 => Some((
                Ok(Bytes::from_static(
                    b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"chunk1\"}]}}]}\n\n",
                )),
                (1, notify),
            )),
            1 => {
                notify.notified().await;
                Some((
                    Ok(Bytes::from_static(
                        b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"chunk2\"}]}}]}\n\n",
                    )),
                    (2, notify),
                ))
            }
            _ => None,
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_reload_fail_safe_and_periodic_ttl_cleanup_when_toggled_off() {
    let tmp = TempDir::new().unwrap();
    let config_path = tmp.path().join("config.json");
    let debug_config_path = tmp.path().join("debug.json");
    let debug_cache_dir = tmp.path().join("debug");

    let upstream_app = Router::new().route(
        "/v1beta/models/{*rest}",
        post(|| async move {
            axum::response::Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"candidates":[]}"#))
                .unwrap()
        }),
    );
    let (upstream_url, upstream_handle) = spawn_axum_upstream(upstream_app).await;

    let mut cfg = Config::default();
    cfg.providers.gemini.base_url = upstream_url;
    cfg.save_secure(&config_path).unwrap();
    let auth_store = Arc::new(MemoryAuthStore::with_gemini_key(
        ApiKey::parse_strict(concat!("AIza", "SyHotReloadKey12345678901234567890")).unwrap(),
    ));

    let state = ProxyState::from_config_with_options(
        cfg,
        Arc::new(NoopUsageSink),
        ProxyStateOptions {
            config_path: Some(config_path),
            auth_store: Some(auth_store),
            env_fallback: false,
            debug_config_path: Some(debug_config_path.clone()),
            debug_cache_dir: Some(debug_cache_dir.clone()),
            debug_sweep_interval: Some(Duration::from_millis(25)),
            ..Default::default()
        },
    )
    .unwrap();
    state.start_debug_background_tasks();
    let router = build_router(state.clone());

    // 1. Missing debug.json -> disabled.
    assert!(!state.dev_debug_enabled().await);
    let req1 = Request::builder()
        .method("POST")
        .uri("/v1beta/models/gemini-4-hydrogen:generateContent")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"contents":[]}"#))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req1).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(read_capture_records(&debug_cache_dir).is_empty());

    // 2. Enable via debug.json -> captures written.
    DebugConfig {
        schema_version: 1,
        enabled: true,
        ttl_secs: 2,
    }
    .save_secure(&debug_config_path)
    .unwrap();
    assert!(state.dev_debug_enabled().await);
    let req2 = Request::builder()
        .method("POST")
        .uri("/v1beta/models/gemini-4-hydrogen:generateContent")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"contents":[]}"#))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(req2).await.unwrap().status(),
        StatusCode::OK
    );

    // Wait briefly for async writer to persist capture #1.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !read_capture_records(&debug_cache_dir).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("capture file written");

    // 3. Corrupt debug.json -> fails safe to disabled, and restoring exact prior
    // valid bytes re-enables capture cleanly.
    let prior_enabled_bytes = fs::read(&debug_config_path).unwrap();
    fs::write(&debug_config_path, b"{not valid json").unwrap();
    assert!(!state.dev_debug_enabled().await);
    assert!(!state.dev_debug_enabled().await);
    fs::write(&debug_config_path, &prior_enabled_bytes).unwrap();
    assert!(state.dev_debug_controller().unwrap().is_enabled().await);

    // 4. Symlink debug.json -> fails safe to disabled, and restoring prior valid bytes
    // re-enables capture cleanly.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = tmp.path().join("target_debug.json");
        DebugConfig {
            schema_version: 1,
            enabled: true,
            ttl_secs: 2,
        }
        .save_secure(&target)
        .unwrap();
        fs::remove_file(&debug_config_path).unwrap();
        symlink(&target, &debug_config_path).unwrap();
        assert!(!state.dev_debug_enabled().await);
        fs::remove_file(&debug_config_path).unwrap();
        fs::write(&debug_config_path, &prior_enabled_bytes).unwrap();
        assert!(state.dev_debug_controller().unwrap().is_enabled().await);
    }

    // 5. Toggle back to disabled (ttl_secs = 2) -> no new captures, but periodic TTL sweeper
    // STILL deletes expired files!
    DebugConfig {
        schema_version: 1,
        enabled: false,
        ttl_secs: 2,
    }
    .save_secure(&debug_config_path)
    .unwrap();
    assert!(!state.dev_debug_enabled().await);

    let expired_file = debug_cache_dir.join("llm-debug-1000-p1-000099-gemini.json");
    fs::write(&expired_file, b"{}").unwrap();
    let old_mtime = SystemTime::now() - Duration::from_secs(60);
    fs::OpenOptions::new()
        .write(true)
        .open(&expired_file)
        .unwrap()
        .set_times(FileTimes::new().set_modified(old_mtime))
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !expired_file.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("periodic TTL sweeper deleted expired file even when toggled off");

    // 6. Delete debug.json -> still sweeps using DEFAULT_DEBUG_TTL_SECS.
    fs::remove_file(&debug_config_path).unwrap();
    assert!(!state.dev_debug_enabled().await);
    let expired_default = debug_cache_dir.join("llm-debug-1000-p1-000100-gemini.json");
    fs::write(&expired_default, b"{}").unwrap();
    let very_old = SystemTime::now() - Duration::from_secs(DEFAULT_DEBUG_TTL_SECS + 120);
    fs::OpenOptions::new()
        .write(true)
        .open(&expired_default)
        .unwrap()
        .set_times(FileTimes::new().set_modified(very_old))
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !expired_default.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("periodic TTL sweeper deleted expired file after debug.json deletion");

    state.shutdown_debug(Duration::from_secs(2)).await;
    upstream_handle.abort();
}
