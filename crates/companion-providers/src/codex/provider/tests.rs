use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use companion_core::{AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, SecretString};
use futures_util::StreamExt;
use tokio::net::TcpListener;

use super::*;
use crate::ByteStream;
use crate::codex::translate::CodexSseTranslator;
use crate::responses::parse_gemini_responses_path;

struct StubCodexAuth {
    initial: Mutex<Option<Result<CodexCredentials, String>>>,
    refreshed: Mutex<Option<Result<CodexCredentials, String>>>,
    force_refresh_calls: AtomicUsize,
    normal_calls: AtomicUsize,
}

impl StubCodexAuth {
    fn with_tokens(initial_token: &str, refreshed_token: &str) -> Self {
        Self {
            initial: Mutex::new(Some(Ok(sample_creds(initial_token, "acct_test_1234")))),
            refreshed: Mutex::new(Some(Ok(sample_creds(refreshed_token, "acct_test_1234")))),
            force_refresh_calls: AtomicUsize::new(0),
            normal_calls: AtomicUsize::new(0),
        }
    }

    fn unauthenticated() -> Self {
        Self {
            initial: Mutex::new(None),
            refreshed: Mutex::new(None),
            force_refresh_calls: AtomicUsize::new(0),
            normal_calls: AtomicUsize::new(0),
        }
    }
}

fn sample_creds(token: &str, account_id: &str) -> CodexCredentials {
    CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new(token),
        refresh_token: SecretString::new("refresh_tok_secret_value"),
        id_token: None,
        account_id: account_id.to_string(),
        expires_at_ms: 4_102_444_800_000,
        plan_type: Some("pro".to_string()),
        email_hint: Some("u***@example.com".to_string()),
        last_refresh_utc: "2026-11-26T00:00:00Z".to_string(),
        quota_binding: None,
    }
}

impl CodexAuth for StubCodexAuth {
    fn valid_credentials(
        &self,
        force_refresh: bool,
    ) -> BoxFuture<'_, Result<CodexCredentials, ProviderError>> {
        Box::pin(async move {
            if force_refresh {
                self.force_refresh_calls.fetch_add(1, Ordering::SeqCst);
                match self.refreshed.lock().unwrap().as_ref() {
                    Some(Ok(c)) => Ok(c.clone()),
                    Some(Err(msg)) => Err(ProviderError::AuthExpired(msg.clone())),
                    None => Err(ProviderError::NotAuthenticated(
                        "OpenAI Codex is not signed in".to_string(),
                    )),
                }
            } else {
                self.normal_calls.fetch_add(1, Ordering::SeqCst);
                match self.initial.lock().unwrap().as_ref() {
                    Some(Ok(c)) => Ok(c.clone()),
                    Some(Err(msg)) => Err(ProviderError::AuthExpired(msg.clone())),
                    None => Err(ProviderError::NotAuthenticated(
                        "OpenAI Codex is not signed in".to_string(),
                    )),
                }
            }
        })
    }
}

#[derive(Clone, Default)]
struct MockCodexState {
    calls: Arc<AtomicUsize>,
    captured_headers: Arc<Mutex<Vec<HashMap<String, String>>>>,
    captured_bodies: Arc<Mutex<Vec<serde_json::Value>>>,
    mode: Arc<Mutex<MockMode>>,
    quota_headers: Arc<Mutex<HeaderMap>>,
}

#[derive(Clone, Default)]
enum MockMode {
    #[default]
    SuccessSse,
    MalformedSse,
    UnauthorizedOnceThenSuccess,
    AlwaysUnauthorized,
    RateLimitedWithSecret,
    Redirect,
}

async fn mock_responses_handler(
    State(state): State<MockCodexState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let call_num = state.calls.fetch_add(1, Ordering::SeqCst);
    let mut hmap = HashMap::new();
    for (k, v) in &headers {
        if let Ok(s) = v.to_str() {
            hmap.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }
    state.captured_headers.lock().unwrap().push(hmap);
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body) {
        state.captured_bodies.lock().unwrap().push(val);
    }

    let mode = state.mode.lock().unwrap().clone();
    let mut response = match mode {
        MockMode::SuccessSse => sse_ok_response(),
        MockMode::MalformedSse => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from("data: {not-valid-json\n\n"))
            .unwrap(),
        MockMode::UnauthorizedOnceThenSuccess => {
            if call_num == 0 {
                (
                    StatusCode::UNAUTHORIZED,
                    [(header::CONTENT_TYPE, "application/json")],
                    r#"{"error":{"code":"token_expired","message":"Bearer expired_tok_abc"}}"#,
                )
                    .into_response()
            } else {
                sse_ok_response()
            }
        }
        MockMode::AlwaysUnauthorized => (
            StatusCode::UNAUTHORIZED,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":{"code":"token_expired","message":"Bearer leaked_secret_tok_999"}}"#,
        )
            .into_response(),
        MockMode::RateLimitedWithSecret => (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"error":{"code":"rate_limit_exceeded","message":"secret-refresh-token-do-not-echo"}}"#,
        )
            .into_response(),
        MockMode::Redirect => Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, "https://evil.example.com/steal")
            .body(Body::empty())
            .unwrap(),
    };
    response
        .headers_mut()
        .extend(state.quota_headers.lock().unwrap().clone());
    response
}

fn sse_ok_response() -> Response {
    let payload = concat!(
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Plan step 1.\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_mock_1\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Plan step 1.\"}],\"encrypted_content\":\"gAAAAAB_mock_encrypted_1\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello \"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"world!\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":500,\"input_tokens_details\":{\"cached_tokens\":300},\"output_tokens\":40,\"output_tokens_details\":{\"reasoning_tokens\":15},\"total_tokens\":540}}}\n\n",
        "data: [DONE]\n\n"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(payload))
        .unwrap()
}

async fn spawn_mock_codex(mode: MockMode) -> (String, MockCodexState) {
    let state = MockCodexState {
        mode: Arc::new(Mutex::new(mode)),
        ..Default::default()
    };
    let app = Router::new()
        .route("/backend-api/codex/responses", post(mock_responses_handler))
        .with_state(state.clone());
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;
    (format!("http://127.0.0.1:{port}/backend-api/codex"), state)
}

async fn collect_stream(mut stream: ByteStream) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        out.extend_from_slice(&item.expect("stream chunk ok"));
    }
    out
}

fn quota_headers<const N: usize>(raw: [(&'static str, &'static str); N]) -> HeaderMap {
    raw.into_iter()
        .map(|(name, value)| {
            (
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            )
        })
        .collect()
}

#[test]
fn codex_quota_headers_normalize_by_window_duration() {
    let mut headers = quota_headers([
        ("x-codex-primary-window-minutes", "10080"),
        ("x-codex-primary-used-percent", "42.5"),
        ("x-codex-primary-reset-at", "1893456000"),
        ("x-codex-secondary-window-minutes", "300"),
        ("x-codex-secondary-used-percent", "0"),
        ("x-codex-secondary-reset-at", "18446744073709551615"),
    ]);
    let limits = parse_codex_rate_limits(&headers, 1234);
    let window = |used_percent, resets_at| {
        Some(CodexRateLimitWindow {
            used_percent,
            resets_at,
            observed_at_ms: 1234,
        })
    };
    assert_eq!(limits.five_hour, window(0.0, None));
    assert_eq!(limits.weekly, window(42.5, Some(1_893_456_000)));

    for invalid in ["NaN", "inf", "-1", "100.1", "", "oops"] {
        headers.insert(
            "x-codex-primary-used-percent",
            HeaderValue::from_static(invalid),
        );
        let partial = parse_codex_rate_limits(&headers, 1234);
        assert!(partial.weekly.is_none(), "invalid percentage {invalid}");
        assert!(partial.five_hour.is_some());
    }
    headers.insert(
        "x-codex-secondary-window-minutes",
        HeaderValue::from_static("60"),
    );
    headers.insert(
        "x-codex-secondary-used-percent",
        HeaderValue::from_static("100"),
    );
    let unknown = parse_codex_rate_limits(&headers, 1234);
    assert!(unknown.five_hour.is_none() && unknown.weekly.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn captures_only_final_trusted_codex_quota_without_changing_forwarding() {
    let (base_url, mock) = spawn_mock_codex(MockMode::UnauthorizedOnceThenSuccess).await;
    let initial_binding = CodexSignInBinding::new_random();
    let refreshed_binding = CodexSignInBinding::new_random();
    let mut auth = StubCodexAuth::with_tokens("stale_tok", "fresh_tok");
    for (slot, binding) in [
        (&mut auth.initial, initial_binding),
        (&mut auth.refreshed, refreshed_binding),
    ] {
        slot.get_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .as_mut()
            .unwrap()
            .quota_binding = Some(binding);
    }
    let (sender, mut observations) = tokio::sync::mpsc::channel(1);
    let mut provider = CodexProvider::new(base_url, Arc::new(auth), 30)
        .unwrap()
        .with_quota_publisher(CodexQuotaPublisher::new(sender));
    *mock.quota_headers.lock().unwrap() = quota_headers([
        ("x-codex-primary-window-minutes", "10080"),
        ("x-codex-primary-used-percent", "42.5"),
    ]);
    let forward = |provider: CodexProvider| async move {
        let response = provider
            .forward_gemini(ForwardRequest {
                path_and_query: "/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse"
                    .to_string(),
                body: Bytes::from_static(
                    br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                ),
                content_type: None,
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .unwrap();
        let body = String::from_utf8(collect_stream(response.stream).await).unwrap();
        (response.status, body)
    };

    provider = provider.with_quota_loopback_fixture(true);
    let (status, body) = forward(provider.clone()).await;
    assert_eq!(status, 200);
    assert!(body.contains("Hello ") && body.contains("world!"));
    let observation = observations.try_recv().unwrap();
    assert_eq!(observation.binding, refreshed_binding);
    assert_eq!(observation.dispatch_seq, 2);
    assert_eq!(observation.limits.weekly.unwrap().used_percent, 42.5);
    assert!(observation.limits.five_hour.is_none());
    assert!(observations.try_recv().is_err());

    *mock.mode.lock().unwrap() = MockMode::RateLimitedWithSecret;
    let (status, body) = forward(provider.clone()).await;
    assert_eq!(status, 429);
    assert!(body.contains("ChatGPT Codex quota limit reached"));
    assert!(!body.contains("secret-refresh-token-do-not-echo"));
    let limited = observations.try_recv().unwrap();
    assert_eq!(limited.dispatch_seq, 3);
    assert_eq!(limited.limits.weekly.unwrap().used_percent, 42.5);

    mock.quota_headers.lock().unwrap().clear();
    assert_eq!(forward(provider.clone()).await.0, 429);
    assert!(
        observations.try_recv().is_err(),
        "bare 429 must not infer exhaustion"
    );

    *mock.quota_headers.lock().unwrap() = quota_headers([
        ("x-codex-primary-window-minutes", "300"),
        ("x-codex-primary-used-percent", "100"),
    ]);
    assert_eq!(forward(provider.clone()).await.0, 429);
    let (status, _) = tokio::time::timeout(Duration::from_secs(1), forward(provider.clone()))
        .await
        .expect("full observation channel must not block model responses");
    assert_eq!(status, 429);
    let captured = observations.try_recv().unwrap();
    assert_eq!(captured.limits.five_hour.unwrap().used_percent, 100.0);
    assert!(observations.try_recv().is_err());

    provider = provider.with_quota_loopback_fixture(false);
    assert_eq!(forward(provider.clone()).await.0, 429);
    assert!(
        observations.try_recv().is_err(),
        "custom upstream headers are not trusted"
    );
}

#[test]
fn enforces_s3_base_url_and_path_validation() {
    let auth: Arc<dyn CodexAuth> = Arc::new(StubCodexAuth::unauthenticated());
    assert!(CodexProvider::new("http://chatgpt.com/backend-api/codex", auth.clone(), 30).is_err());
    assert!(
        CodexProvider::new(
            "https://user:pass@chatgpt.com/backend-api/codex",
            auth.clone(),
            30
        )
        .is_err()
    );
    assert!(CodexProvider::new("https://chatgpt.com/backend-api/codex", auth.clone(), 0).is_err());
    assert!(CodexProvider::new("http://127.0.0.1:9999/codex", auth.clone(), 30).is_ok());
    let trusted = CodexProvider::new(format!("{DEFAULT_CODEX_BASE_URL}/"), auth.clone(), 30)
        .expect("trailing slash normalizes to the default backend");
    assert_eq!(trusted.normalized_base_url(), DEFAULT_CODEX_BASE_URL);
    assert!(trusted.adapter.dialect().default_backend);
    let same_host_other_path =
        CodexProvider::new(format!("{DEFAULT_CODEX_BASE_URL}/other/"), auth.clone(), 30)
            .expect("valid custom Codex backend");
    assert!(!same_host_other_path.adapter.dialect().default_backend);
    assert!(CodexProvider::new(format!(" {DEFAULT_CODEX_BASE_URL}/"), auth.clone(), 30).is_err());
    assert!(CodexProvider::new(format!("{DEFAULT_CODEX_BASE_URL}/?other=1"), auth, 30).is_err());

    let parse_codex_path = |path_and_query: &str| {
        let (raw_model, streaming) = parse_gemini_responses_path(path_and_query)?;
        let resolved = trusted.adapter.dialect().resolve_model(&raw_model)?;
        Ok::<_, ProviderError>((resolved.upstream_model, streaming))
    };

    let (model, streaming) =
        parse_codex_path("/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse")
            .expect("stream path");
    assert_eq!(model, "gpt-6.2-sol");
    assert!(streaming);

    let (model, streaming) =
        parse_codex_path("/v1beta/models/gpt-6.2-astra:generateContent").expect("unary path");
    assert_eq!(model, "gpt-6.2-astra");
    assert!(!streaming);

    assert!(parse_codex_path("/v1beta/models/gpt-6.2-sol:countTokens").is_err());
    assert!(parse_codex_path("/v1beta/models/gemini-4-hydrogen:generateContent").is_err());
    assert!(parse_codex_path("/v1beta/models/../etc:generateContent").is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_and_aggregates_unary_with_required_codex_headers() {
    let (base_url, mock) = spawn_mock_codex(MockMode::SuccessSse).await;
    let auth = Arc::new(StubCodexAuth::with_tokens("access_tok_1", "access_tok_2"));
    let provider = CodexProvider::new(&base_url, auth, 30).expect("provider");

    // 1. Streaming SSE with explicit conversation_id + systemInstruction
    let req = ForwardRequest {
        path_and_query: "/v1beta/models/gpt-6.2-astra:streamGenerateContent?alt=sse".to_string(),
        body: Bytes::from(
            json!({
                "systemInstruction": { "parts": [{ "text": "Follow workspace rules." }] },
                "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
                "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
            })
            .to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: Some("conv-cache-test-1234".to_string()),
    };
    let resp = provider.forward_gemini(req).await.expect("forward sse");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.content_type.as_deref(), Some("text/event-stream"));
    let raw = String::from_utf8(collect_stream(resp.stream).await).expect("utf8");
    assert!(raw.contains("\"thought\":true"));
    assert!(raw.contains("Plan step 1."));
    assert!(raw.contains("Hello "));
    assert!(raw.contains("world!"));
    assert!(raw.contains("\"cachedContentTokenCount\":300"));
    assert!(raw.contains("\"thoughtsTokenCount\":15"));

    // Verify required Codex headers + session_id + prompt_cache_key + developer SI placement.
    let hdrs = mock.captured_headers.lock().unwrap()[0].clone();
    assert_eq!(
        hdrs.get("authorization").map(String::as_str),
        Some("Bearer access_tok_1")
    );
    assert_eq!(
        hdrs.get("chatgpt-account-id").map(String::as_str),
        Some("acct_test_1234")
    );
    assert_eq!(
        hdrs.get("openai-beta").map(String::as_str),
        Some(CODEX_OPENAI_BETA_HEADER)
    );
    assert_eq!(
        hdrs.get("originator").map(String::as_str),
        Some(CODEX_ORIGINATOR_HEADER)
    );
    assert_eq!(
        hdrs.get("version").map(String::as_str),
        Some(CODEX_CLIENT_VERSION)
    );
    assert_eq!(
        hdrs.get("session_id").map(String::as_str),
        Some("conv-cache-test-1234")
    );
    let body0 = mock.captured_bodies.lock().unwrap()[0].clone();
    assert_eq!(body0["instructions"], crate::DEFAULT_CODEX_INSTRUCTIONS);
    assert_eq!(body0["prompt_cache_key"], "conv-cache-test-1234");
    assert_eq!(body0["input"][0]["role"], "developer");
    assert_eq!(
        body0["input"][0]["content"][0]["text"],
        "Follow workspace rules."
    );
    assert_eq!(body0["input"][1]["role"], "user");

    // 2. Unary :generateContent without conversation_id derives matching fallback session_id & prompt_cache_key.
    let unary_req = ForwardRequest {
        path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
        body: Bytes::from(
            json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }] }).to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };
    let unary_resp = provider
        .forward_gemini(unary_req)
        .await
        .expect("forward unary");
    assert_eq!(unary_resp.status, 200);
    assert_eq!(unary_resp.content_type.as_deref(), Some("application/json"));
    let hdrs1 = mock.captured_headers.lock().unwrap()[1].clone();
    let body1 = mock.captured_bodies.lock().unwrap()[1].clone();
    let fallback_key = body1["prompt_cache_key"]
        .as_str()
        .expect("fallback prompt_cache_key");
    assert!(fallback_key.starts_with("agyc-"));
    assert_eq!(
        hdrs1.get("session_id").map(String::as_str),
        Some(fallback_key)
    );
    let unary_bytes = collect_stream(unary_resp.stream).await;
    let unary_json: serde_json::Value =
        serde_json::from_slice(&unary_bytes).expect("valid unary json");
    let sig = unary_json["candidates"][0]["content"]["parts"][0]["thoughtSignature"]
        .as_str()
        .expect("unary thoughtSignature");
    assert!(
        !sig.is_empty()
            && sig
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='),
        "thoughtSignature must be proto3-compatible standard base64, got {sig}"
    );
    assert_eq!(
        unary_json["candidates"][0]["content"]["parts"][0]["text"],
        "Plan step 1."
    );
    assert_eq!(
        unary_json["candidates"][0]["content"]["parts"][0]["thought"],
        true
    );
    assert_eq!(
        unary_json["candidates"][0]["content"]["parts"][1],
        json!({ "text": "Hello world!" })
    );
    assert_eq!(unary_json["candidates"][0]["finishReason"], "STOP");
    assert_eq!(unary_json["usageMetadata"]["promptTokenCount"], 500);
    assert_eq!(unary_json["usageMetadata"]["cachedContentTokenCount"], 300);

    // 3. Turn 2 with THINKING_LEVEL_HIGH + circulated thoughtSignature replays reasoning item.
    let turn2_req = ForwardRequest {
        path_and_query: "/v1beta/models/gpt-6.2-astra:streamGenerateContent?alt=sse".to_string(),
        body: Bytes::from(
            json!({
                "contents": [
                    { "role": "user", "parts": [{ "text": "hi" }] },
                    {
                        "role": "model",
                        "parts": [
                            { "text": "Plan step 1.", "thought": true, "thoughtSignature": sig },
                            { "text": "Hello world!" }
                        ]
                    },
                    { "role": "user", "parts": [{ "text": "follow up" }] }
                ],
                "generationConfig": {
                    "thinkingConfig": { "thinkingLevel": "THINKING_LEVEL_HIGH" }
                }
            })
            .to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: Some("conv-cache-test-1234".to_string()),
    };
    let turn2_resp = provider
        .forward_gemini(turn2_req)
        .await
        .expect("forward turn 2");
    assert_eq!(turn2_resp.status, 200);
    let _ = collect_stream(turn2_resp.stream).await;
    let body2 = mock.captured_bodies.lock().unwrap()[2].clone();
    assert_eq!(
        body2["reasoning"],
        json!({ "effort": "high", "summary": "auto" })
    );
    assert_eq!(body2["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body2["input"][1]["type"], "reasoning");
    assert_eq!(body2["input"][1]["id"], "rs_mock_1");
    assert_eq!(
        body2["input"][1]["encrypted_content"],
        "gAAAAAB_mock_encrypted_1"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_401_exactly_once_with_forced_refresh_and_sanitizes_persistent_errors() {
    // Case A: 401 once -> forced refresh -> succeeds on 2nd attempt.
    let (base_url, mock) = spawn_mock_codex(MockMode::UnauthorizedOnceThenSuccess).await;
    let auth = Arc::new(StubCodexAuth::with_tokens("stale_tok", "fresh_tok"));
    let provider = CodexProvider::new(&base_url, auth.clone(), 30).expect("provider");
    let req = ForwardRequest {
        path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
        body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: None,
        api_key_override: None,
        conversation_id: None,
    };
    let resp = provider.forward_gemini(req).await.expect("retry succeeds");
    assert_eq!(resp.status, 200);
    assert_eq!(mock.calls.load(Ordering::SeqCst), 2);
    assert_eq!(auth.force_refresh_calls.load(Ordering::SeqCst), 1);
    let hdrs = mock.captured_headers.lock().unwrap().clone();
    assert_eq!(
        hdrs[0].get("authorization").map(String::as_str),
        Some("Bearer stale_tok")
    );
    assert_eq!(
        hdrs[1].get("authorization").map(String::as_str),
        Some("Bearer fresh_tok")
    );

    // Case B: Persistent 401 stops after 1 retry (2 total calls) and returns sanitized 401.
    let (base_url_b, mock_b) = spawn_mock_codex(MockMode::AlwaysUnauthorized).await;
    let auth_b = Arc::new(StubCodexAuth::with_tokens("stale_b", "still_bad_b"));
    let provider_b = CodexProvider::new(&base_url_b, auth_b.clone(), 30).expect("provider b");
    let resp_b = provider_b
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
            body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("persistent 401 sanitized");
    assert_eq!(resp_b.status, 401);
    assert_eq!(mock_b.calls.load(Ordering::SeqCst), 2);
    assert_eq!(auth_b.force_refresh_calls.load(Ordering::SeqCst), 1);
    let body_b = String::from_utf8(collect_stream(resp_b.stream).await).unwrap();
    assert!(body_b.contains("OpenAI Codex session expired"));
    assert!(!body_b.contains("leaked_secret_tok_999"));

    // Case C: 429 returns sanitized quota error without leaking body secrets.
    let (base_url_c, _) = spawn_mock_codex(MockMode::RateLimitedWithSecret).await;
    let auth_c = Arc::new(StubCodexAuth::with_tokens("tok_c", "tok_c2"));
    let provider_c = CodexProvider::new(&base_url_c, auth_c, 30).expect("provider c");
    let resp_c = provider_c
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse".to_string(),
            body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect("429 sanitized");
    assert_eq!(resp_c.status, 429);
    let body_c = String::from_utf8(collect_stream(resp_c.stream).await).unwrap();
    assert!(body_c.contains("ChatGPT Codex quota limit reached"));
    assert!(!body_c.contains("secret-refresh-token-do-not-echo"));

    // Case D: Unauthenticated returns NotAuthenticated.
    let provider_unauth =
        CodexProvider::new(&base_url_c, Arc::new(StubCodexAuth::unauthenticated()), 30)
            .expect("unauth provider");
    let err = provider_unauth
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/gpt-6.2-sol:generateContent".to_string(),
            body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .expect_err("unauth fails");
    assert!(matches!(err, ProviderError::NotAuthenticated(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_check_list_models_and_no_redirect_policy() {
    let (base_url, mock) = spawn_mock_codex(MockMode::UnauthorizedOnceThenSuccess).await;
    let auth = Arc::new(StubCodexAuth::with_tokens("stale", "fresh"));
    let provider = CodexProvider::new(&base_url, auth.clone(), 30).expect("provider");
    provider
        .health_check()
        .await
        .expect("health_check succeeds after 401 refresh");
    assert_eq!(auth.force_refresh_calls.load(Ordering::SeqCst), 1);
    assert!(
        !mock.captured_headers.lock().unwrap()[0].contains_key("session_id"),
        "health_check probe must not send session_id"
    );
    assert!(
        mock.captured_bodies.lock().unwrap()[0]
            .get("prompt_cache_key")
            .is_none(),
        "health_check probe must not send prompt_cache_key"
    );

    let models = provider.list_models(None).await.expect("list_models");
    assert_eq!(models.models.len(), CURATED_CODEX_MODELS.len());
    assert_eq!(models.models[0].name, "models/gpt-6.3-astra");

    // Redirects must not be followed (S3 Policy::none()).
    let (redir_url, redir_mock) = spawn_mock_codex(MockMode::Redirect).await;
    let redir_provider = CodexProvider::new(
        &redir_url,
        Arc::new(StubCodexAuth::with_tokens("tok", "tok2")),
        30,
    )
    .expect("redir provider");
    let err = redir_provider
        .health_check()
        .await
        .expect_err("302 must fail health check without following");
    assert!(matches!(err, ProviderError::Upstream(_)));
    assert_eq!(redir_mock.calls.load(Ordering::SeqCst), 1);
}

#[derive(Clone, Default)]
struct CapturingWarnSubscriber {
    events: Arc<Mutex<Vec<String>>>,
}

#[derive(Default)]
struct FieldCollector(Vec<String>);

impl tracing::field::Visit for FieldCollector {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        self.0.push(format!("{}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push(format!("{}={value}", field.name()));
    }
}

impl tracing::Subscriber for CapturingWarnSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() <= tracing::Level::WARN {
            let mut collector = FieldCollector::default();
            event.record(&mut collector);
            self.events.lock().unwrap().push(collector.0.join(" "));
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn logs_sanitized_codex_upstream_warnings_without_leaking_secrets() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime");

    let sub = CapturingWarnSubscriber::default();
    let captured = Arc::clone(&sub.events);
    // Keep callsite interest sensitive to the current dispatcher when another test
    // reaches a warning callsite first on a thread without the capture subscriber.
    let _parallel_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    tracing::subscriber::with_default(sub, || {
        rt.block_on(async {
            // 1. Non-2xx HTTP response logs sanitized status + error_code without secret message.
            let (base_url, mock) = spawn_mock_codex(MockMode::RateLimitedWithSecret).await;
            let auth = Arc::new(StubCodexAuth::with_tokens("tok_warn_1", "tok_warn_2"));
            let provider = CodexProvider::new(&base_url, auth, 30).expect("provider");
            let resp = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse"
                        .to_string(),
                    body: Bytes::from(
                        r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                    ),
                    content_type: None,
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect("429 response");
            assert_eq!(resp.status, 429);
            let _ = collect_stream(resp.stream).await;

            // 2. SSE response.failed logs event_type + mapped_status + error_code without secret message.
            let mut tr = CodexSseTranslator::new();
            let frames = tr
                .push_chunk(
                    b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"insufficient_quota\",\"type\":\"quota_error\",\"message\":\"Bearer eyJSECRET_PAYLOAD_SHOULD_NOT_LOG\"}}}\n\n",
                )
                .expect("sse error translates");
            assert_eq!(frames.len(), 1);

            // 3. Streaming SSE response logs sanitized stream error on malformed SSE JSON.
            *mock.mode.lock().unwrap() = MockMode::MalformedSse;
            let mut bad_resp = provider
                .forward_gemini(ForwardRequest {
                    path_and_query: "/v1beta/models/gpt-6.2-sol:streamGenerateContent?alt=sse"
                        .to_string(),
                    body: Bytes::from(
                        r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
                    ),
                    content_type: None,
                    api_key_override: None,
                    conversation_id: None,
                })
                .await
                .expect("200 malformed sse stream");
            let stream_item = bad_resp.stream.next().await;
            assert!(matches!(stream_item, Some(Err(ProviderError::Upstream(_)))));
        });
    });

    let logged = captured.lock().unwrap();
    assert!(
        logged.iter().any(|line| {
            line.contains("upstream_status=429")
                && line.contains("mapped_status=429")
                && line.contains("error_code=rate_limit_exceeded")
        }),
        "expected sanitized non-2xx warn log, got: {logged:?}"
    );
    assert!(
        logged.iter().any(|line| {
            line.contains("event_type=response.failed")
                && line.contains("mapped_status=429")
                && line.contains("error_code=insufficient_quota")
                && line.contains("error_type=quota_error")
        }),
        "expected sanitized SSE error warn log, got: {logged:?}"
    );
    assert!(
        logged
            .iter()
            .any(|line| { line.contains("error=") && line.contains("malformed JSON") }),
        "expected ResponsesSseByteStream error warn log, got: {logged:?}"
    );
    let joined = logged.join("\n");
    assert!(!joined.contains("secret-refresh-token-do-not-echo"));
    assert!(!joined.contains("eyJSECRET_PAYLOAD_SHOULD_NOT_LOG"));
    assert!(!joined.contains("Bearer"));
}

#[test]
fn codex_dialect_resolves_canonical_slugs_efforts_and_suppresses_reasoning_on_off() {
    let auth: Arc<dyn CodexAuth> = Arc::new(StubCodexAuth::with_tokens("tok", "tok2"));
    let dialect = CodexDialect::new(auth, true);

    // 1. Canonical slug with ~exhigh and ~emax (clamped to xhigh).
    let xhigh = dialect.resolve_model("codex--gpt-6.2-sol~exhigh").unwrap();
    assert_eq!(xhigh.upstream_model, "gpt-6.2-sol");
    assert_eq!(xhigh.canonical_model, "gpt-6.2-sol");
    assert_eq!(xhigh.effort_override.as_deref(), Some("xhigh"));
    assert!(!xhigh.disable_reasoning);

    let max = dialect.resolve_model("codex--gpt-6.2-sol~emax").unwrap();
    assert_eq!(max.effort_override.as_deref(), Some("xhigh"));
    assert!(!max.disable_reasoning);

    // 2. ~eon defers to thinkingConfig / default_reasoning_when_omitted.
    let on = dialect.resolve_model("codex--gpt-6.2-sol~eon").unwrap();
    assert_eq!(on.effort_override, None);
    assert!(!on.disable_reasoning);

    let plain_body = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
    }))
    .unwrap();
    let low_no_summary_body = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": {
            "thinkingConfig": { "thinkingLevel": "LOW", "includeThoughts": false }
        }
    }))
    .unwrap();
    let high_body = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();
    let translated_on = crate::responses::translate_gemini_to_responses_request(
        &dialect,
        &on,
        &plain_body,
        true,
        None,
    )
    .unwrap();
    assert!(translated_on.get("reasoning").is_some());
    assert_eq!(
        translated_on["include"],
        json!(["reasoning.encrypted_content"])
    );
    let translated_on_cfg = crate::responses::translate_gemini_to_responses_request(
        &dialect,
        &on,
        &low_no_summary_body,
        true,
        None,
    )
    .unwrap();
    assert_eq!(translated_on_cfg["reasoning"], json!({ "effort": "low" }));
    assert_eq!(
        translated_on_cfg["include"],
        json!(["reasoning.encrypted_content"])
    );

    // 3. ~eoff sets disable_reasoning: true, suppressing both `reasoning` and `include` even with default_reasoning_when_omitted = true or explicit thinkingConfig.
    let off = dialect.resolve_model("codex--gpt-6.2-sol~eoff").unwrap();
    assert_eq!(off.effort_override, None);
    assert!(off.disable_reasoning);
    for body in [&plain_body, &high_body] {
        let translated_off = crate::responses::translate_gemini_to_responses_request(
            &dialect, &off, body, true, None,
        )
        .unwrap();
        assert!(translated_off.get("reasoning").is_none());
        assert!(translated_off.get("include").is_none());
    }

    // 4. Explicit cross-provider canonical routing (`codex--gemini-4-hydrogen~ehigh`) bypasses gemini* collision guard,
    //    while legacy bare `gemini-4-hydrogen` is rejected and legacy bare `gpt-6.2-sol` still resolves.
    let cross = dialect
        .resolve_model("codex--gemini-4-hydrogen~ehigh")
        .unwrap();
    assert_eq!(cross.upstream_model, "gemini-4-hydrogen");
    assert_eq!(cross.effort_override.as_deref(), Some("high"));
    let translated_cross = crate::responses::translate_gemini_to_responses_request(
        &dialect,
        &cross,
        &plain_body,
        true,
        None,
    )
    .unwrap();
    assert_eq!(translated_cross["model"], "gemini-4-hydrogen");
    assert_eq!(translated_cross["reasoning"]["effort"], "high");
    assert!(dialect.resolve_model("gemini-4-hydrogen").is_err());
    assert!(dialect.resolve_model("codex--bad~z").is_err());

    let legacy = dialect.resolve_model("gpt-6.2-sol").unwrap();
    assert_eq!(legacy.upstream_model, "gpt-6.2-sol");
    assert_eq!(legacy.effort_override, None);
    assert!(!legacy.disable_reasoning);
}
