use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use companion_core::WakeDetector;
use futures_util::StreamExt;
use http::header::{self, HeaderValue};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;

use super::adapter::{ResponsesAdapter, parse_gemini_responses_path};
use super::dialect::{
    PreparedRequestAuth, ResolvedResponsesModel, ResponsesDialect, ResponsesTranslatorConfig,
    SystemPromptMode,
};
use super::reasoning::{
    RESPONSES_THOUGHT_SIGNATURE_PREFIX, decode_responses_reasoning_signature,
    encode_responses_reasoning_signature,
};
use super::request::translate_gemini_to_responses_request;
use super::response::{
    UnaryGeminiAggregator, sanitize_responses_error_json, translate_responses_unary_json,
};
use super::sse::{MAX_CONCURRENT_TOOL_CALLS, ResponsesSseTranslator};
use crate::{BoxFuture, ForwardRequest, ProviderAdapter, ProviderError};

type AuthCallLog = Arc<Mutex<Vec<(Option<String>, bool)>>>;
type ObservedResponseLog = Arc<Mutex<Vec<(u16, u64)>>>;
type RecordedRequestLog = Arc<Mutex<Vec<(String, String, Value)>>>;

/// Configurable non-Codex Responses dialect for unit & loopback integration tests.
#[derive(Clone)]
struct StandardTestDialect {
    api_key: String,
    responses_path: &'static str,
    store: Option<bool>,
    force_stream: bool,
    send_max_output_tokens: bool,
    send_prompt_cache_key: bool,
    system_prompt_mode: SystemPromptMode,
    default_reasoning_when_omitted: bool,
    include_reasoning_summary: bool,
    include_encrypted_reasoning: bool,
    thought_signature_prefix: &'static str,
    extra_body_field: Option<(&'static str, Value)>,
    effort_override: Option<String>,
    supports_refresh: bool,
    auth_calls: AuthCallLog,
    observed_responses: ObservedResponseLog,
    next_ctx_id: Arc<AtomicUsize>,
}

impl StandardTestDialect {
    fn new(api_key: &str) -> Self {
        Self {
            api_key: api_key.to_string(),
            responses_path: "/responses",
            store: Some(false),
            force_stream: false,
            send_max_output_tokens: true,
            send_prompt_cache_key: false,
            system_prompt_mode: SystemPromptMode::TopLevelInstructions,
            default_reasoning_when_omitted: false,
            include_reasoning_summary: false,
            include_encrypted_reasoning: false,
            thought_signature_prefix: RESPONSES_THOUGHT_SIGNATURE_PREFIX,
            extra_body_field: None,
            effort_override: None,
            supports_refresh: false,
            auth_calls: Arc::new(Mutex::new(Vec::new())),
            observed_responses: Arc::new(Mutex::new(Vec::new())),
            next_ctx_id: Arc::new(AtomicUsize::new(1)),
        }
    }
}

impl ResponsesDialect for StandardTestDialect {
    type AuthContext = u64;

    fn provider_name(&self) -> &'static str {
        "openai"
    }

    fn provider_display_name(&self) -> &'static str {
        "OpenAI"
    }

    fn responses_path(&self) -> &'static str {
        self.responses_path
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedResponsesModel, ProviderError> {
        if url_model == "unsupported-model" {
            return Err(ProviderError::InvalidPath("unsupported model".to_string()));
        }
        Ok(ResolvedResponsesModel {
            upstream_model: url_model.to_string(),
            canonical_model: url_model.to_string(),
            effort_override: self.effort_override.clone(),
            disable_reasoning: false,
        })
    }

    fn prepare_auth<'a>(
        &'a self,
        session_id: Option<&'a str>,
        force_refresh: bool,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>> {
        let session_owned = session_id.map(str::to_string);
        Box::pin(async move {
            self.auth_calls
                .lock()
                .expect("lock auth_calls")
                .push((session_owned, force_refresh));

            let token = if force_refresh {
                format!("{}-refreshed", self.api_key)
            } else {
                self.api_key.clone()
            };
            let mut auth_val = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| ProviderError::InvalidConfig("invalid test key".to_string()))?;
            auth_val.set_sensitive(true);
            let ctx = self.next_ctx_id.fetch_add(1, Ordering::SeqCst) as u64;
            Ok(PreparedRequestAuth {
                headers: vec![(header::AUTHORIZATION, auth_val)],
                context: ctx,
            })
        })
    }

    fn supports_auth_refresh_retry(&self) -> bool {
        self.supports_refresh
    }

    fn on_response(&self, status: u16, _headers: &HeaderMap, auth_ctx: Self::AuthContext) {
        self.observed_responses
            .lock()
            .expect("lock observed_responses")
            .push((status, auth_ctx));
    }

    fn system_prompt_mode(&self) -> SystemPromptMode {
        self.system_prompt_mode
    }

    fn force_stream(&self) -> bool {
        self.force_stream
    }

    fn store_responses(&self) -> Option<bool> {
        self.store
    }

    fn send_max_output_tokens(&self) -> bool {
        self.send_max_output_tokens
    }

    fn send_prompt_cache_key(&self) -> bool {
        self.send_prompt_cache_key
    }

    fn default_reasoning_when_omitted(&self) -> bool {
        self.default_reasoning_when_omitted
    }

    fn include_reasoning_summary(&self) -> bool {
        self.include_reasoning_summary
    }

    fn include_encrypted_reasoning(&self) -> bool {
        self.include_encrypted_reasoning
    }

    fn thought_signature_prefix(&self) -> &'static str {
        self.thought_signature_prefix
    }

    fn customize_request_body(
        &self,
        body: &mut Map<String, Value>,
        _resolved: &ResolvedResponsesModel,
    ) {
        if let Some((key, val)) = &self.extra_body_field {
            body.insert((*key).to_string(), val.clone());
        }
    }
}

fn resolved(model: &str) -> ResolvedResponsesModel {
    ResolvedResponsesModel {
        upstream_model: model.to_string(),
        canonical_model: model.to_string(),
        effort_override: None,
        disable_reasoning: false,
    }
}

#[test]
fn standard_dialect_request_uses_top_level_instructions_and_max_output_tokens() {
    let dialect = StandardTestDialect::new("sk-test");
    let body = serde_json::to_vec(&json!({
        "systemInstruction": { "parts": [{ "text": "Be concise." }] },
        "contents": [{ "role": "user", "parts": [{ "text": "Hello" }] }],
        "generationConfig": { "maxOutputTokens": 512 }
    }))
    .expect("serialize request");

    let out =
        translate_gemini_to_responses_request(&dialect, &resolved("gpt-5"), &body, false, None)
            .expect("translate request");

    assert_eq!(out["model"], "gpt-5");
    assert_eq!(out["instructions"], "Be concise.");
    assert_eq!(out["store"], false);
    assert_eq!(out["stream"], false);
    assert_eq!(out["max_output_tokens"], 512);
    assert!(out.get("prompt_cache_key").is_none());
    assert!(out.get("reasoning").is_none());
    assert!(out.get("include").is_none());
    let input = out["input"].as_array().expect("input array");
    assert_eq!(input.len(), 1);
    assert_eq!(input[0]["role"], "user");
}

#[test]
fn standard_dialect_omits_blank_instructions_and_zero_max_tokens_and_supports_store_none() {
    let mut dialect = StandardTestDialect::new("sk-test");
    dialect.store = None;
    dialect.extra_body_field = Some(("metadata", json!({ "source": "test" })));

    let body = serde_json::to_vec(&json!({
        "systemInstruction": { "parts": [{ "text": "   " }] },
        "contents": [{ "role": "user", "parts": [{ "text": "Hi" }] }],
        "generationConfig": { "maxOutputTokens": 0 }
    }))
    .expect("serialize request");

    let out =
        translate_gemini_to_responses_request(&dialect, &resolved("gpt-5"), &body, true, None)
            .expect("translate request");

    assert!(out.get("instructions").is_none());
    assert!(out.get("store").is_none());
    assert!(out.get("max_output_tokens").is_none());
    assert_eq!(out["stream"], true);
    assert_eq!(out["metadata"], json!({ "source": "test" }));
}

#[test]
fn standard_dialect_reasoning_effort_without_summary_or_encrypted_include() {
    let dialect = StandardTestDialect::new("sk-test");
    let body = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "Solve" }] }],
        "generationConfig": {
            "thinkingConfig": { "thinkingLevel": "HIGH" }
        }
    }))
    .expect("serialize request");

    let out = translate_gemini_to_responses_request(&dialect, &resolved("o3"), &body, false, None)
        .expect("translate request");

    assert_eq!(out["reasoning"], json!({ "effort": "high" }));
    assert!(out.get("include").is_none());

    // Explicit effort_override on ResolvedResponsesModel overrides thinkingConfig.
    let mut r = resolved("o3");
    r.effort_override = Some("low".to_string());
    let out_override = translate_gemini_to_responses_request(&dialect, &r, &body, false, None)
        .expect("translate with override");
    assert_eq!(out_override["reasoning"], json!({ "effort": "low" }));
}

#[test]
fn codex_mode_config_matches_developer_input_prompt_cache_and_encrypted_reasoning() {
    let mut dialect = StandardTestDialect::new("sk-test");
    dialect.system_prompt_mode =
        SystemPromptMode::DeveloperInputWithConstantInstructions("You are a helpful assistant.");
    dialect.force_stream = true;
    dialect.send_max_output_tokens = false;
    dialect.send_prompt_cache_key = true;
    dialect.default_reasoning_when_omitted = true;
    dialect.include_reasoning_summary = true;
    dialect.include_encrypted_reasoning = true;
    dialect.thought_signature_prefix = "agyc:codex:v1:";

    let sig = encode_responses_reasoning_signature(
        "agyc:codex:v1:",
        Some("rs_1"),
        vec![json!({ "type": "summary_text", "text": "step 1" })],
        "enc_blob_123",
    )
    .expect("encode sig");
    assert!(
        decode_responses_reasoning_signature("agyc:codex:v1:", &sig).is_some(),
        "encoded signature should decode with matching prefix"
    );
    assert!(
        decode_responses_reasoning_signature(RESPONSES_THOUGHT_SIGNATURE_PREFIX, &sig).is_none(),
        "signature with different namespace prefix must not decode"
    );

    let body = serde_json::to_vec(&json!({
        "systemInstruction": { "parts": [{ "text": "Custom system prompt" }] },
        "contents": [
            { "role": "user", "parts": [{ "text": "First" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "thinking...", "thought": true, "thoughtSignature": sig },
                    { "text": "Answer" }
                ]
            },
            { "role": "user", "parts": [{ "text": "Follow-up" }] }
        ],
        "generationConfig": { "maxOutputTokens": 4096 }
    }))
    .expect("serialize request");

    let out = translate_gemini_to_responses_request(
        &dialect,
        &resolved("gpt-5.4"),
        &body,
        false,
        Some("conv_abc_123"),
    )
    .expect("translate codex-mode request");

    assert_eq!(out["instructions"], "You are a helpful assistant.");
    assert_eq!(out["stream"], true);
    assert_eq!(out["store"], false);
    assert_eq!(out["prompt_cache_key"], "conv_abc_123");
    assert!(out.get("max_output_tokens").is_none());
    assert_eq!(out["reasoning"], json!({ "summary": "auto" }));
    assert_eq!(out["include"], json!(["reasoning.encrypted_content"]));

    let input = out["input"].as_array().expect("input array");
    assert_eq!(input[0]["role"], "developer");
    assert_eq!(input[0]["content"][0]["text"], "Custom system prompt");
    assert_eq!(input[2]["type"], "reasoning");
    assert_eq!(input[2]["id"], "rs_1");
    assert_eq!(input[2]["encrypted_content"], "enc_blob_123");
}

#[test]
fn unary_json_translates_text_reasoning_tool_calls_usage_and_incomplete() {
    let mut cfg = ResponsesTranslatorConfig::standard("OpenAI");
    cfg.include_encrypted_reasoning = true;

    let payload = serde_json::to_vec(&json!({
        "id": "resp_abc123",
        "status": "incomplete",
        "incomplete_details": { "reason": "max_output_tokens" },
        "output": [
            {
                "type": "reasoning",
                "id": "rs_merged",
                "summary": [
                    { "type": "summary_text", "text": "First paragraph." },
                    { "type": "summary_text", "text": "Second paragraph." }
                ],
                "encrypted_content": "enc_merged"
            },
            {
                "type": "reasoning",
                "id": "rs_sig_only",
                "summary": [],
                "encrypted_content": "enc_only"
            },
            {
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Hello world" }]
            },
            {
                "type": "function_call",
                "id": "fc_1",
                "call_id": "call_1",
                "name": "lookup",
                "arguments": "{\"q\":\"rust\"}"
            },
            {
                "type": "function_call",
                "name": "ping",
                "arguments": ""
            }
        ],
        "usage": {
            "input_tokens": 100,
            "input_tokens_details": { "cached_tokens": 40 },
            "output_tokens": 25,
            "output_tokens_details": { "reasoning_tokens": 10 },
            "total_tokens": 125
        }
    }))
    .expect("serialize unary response");

    let (status, out) = translate_responses_unary_json(&cfg, &payload).expect("translate unary");
    assert_eq!(status, 200);
    assert_eq!(out["responseId"], "resp_abc123");
    assert_eq!(out["candidates"][0]["finishReason"], "MAX_TOKENS");
    assert_eq!(
        out["usageMetadata"],
        json!({
            "promptTokenCount": 100,
            "cachedContentTokenCount": 40,
            // OpenAI `output_tokens` (25) already includes `reasoning_tokens` (10); previous
            // assertion of `25` double-counted reasoning tokens against `thoughtsTokenCount`.
            "candidatesTokenCount": 15,
            "thoughtsTokenCount": 10,
            "totalTokenCount": 125
        })
    );

    let parts = out["candidates"][0]["content"]["parts"]
        .as_array()
        .expect("parts array");
    assert_eq!(parts.len(), 5);
    assert_eq!(parts[0]["thought"], true);
    assert_eq!(parts[0]["text"], "First paragraph.\n\nSecond paragraph.");
    assert!(parts[0]["thoughtSignature"].as_str().is_some());

    assert_eq!(parts[1]["thought"], true);
    assert_eq!(parts[1]["text"], "");
    assert!(parts[1]["thoughtSignature"].as_str().is_some());

    assert_eq!(parts[2], json!({ "text": "Hello world" }));
    assert_eq!(
        parts[3],
        json!({
            "functionCall": {
                "id": "call_1",
                "name": "lookup",
                "args": { "q": "rust" }
            }
        })
    );
    assert_eq!(
        parts[4],
        json!({
            "functionCall": {
                "id": "call_out_1",
                "name": "ping",
                "args": {}
            }
        })
    );
}

#[test]
fn unary_json_maps_failed_response_and_rejects_malformed_input() {
    let cfg = ResponsesTranslatorConfig::standard("OpenAI");

    let failed = serde_json::to_vec(&json!({
        "status": "failed",
        "error": {
            "code": "rate_limit_exceeded",
            "message": "secret sk-1234567890 should never leak"
        }
    }))
    .expect("serialize failed");
    let (status, err_json) = translate_responses_unary_json(&cfg, &failed).expect("failed json");
    assert_eq!(status, 429);
    assert_eq!(err_json["error"]["status"], "RESOURCE_EXHAUSTED");
    assert_eq!(
        err_json["error"]["message"],
        "OpenAI rate limit or quota reached"
    );
    assert!(!err_json.to_string().contains("sk-1234567890"));

    assert!(translate_responses_unary_json(&cfg, b"not json").is_err());
    assert!(translate_responses_unary_json(&cfg, b"[1, 2, 3]").is_err());
}

#[test]
fn sse_translator_handles_text_tools_reasoning_and_oom_bounds() {
    let cfg = ResponsesTranslatorConfig::standard("OpenAI");
    let mut translator = ResponsesSseTranslator::with_config(cfg.clone());
    let sse = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi \"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"there\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2,\"total_tokens\":12}}}\n\n",
    );
    let mut agg = UnaryGeminiAggregator::new();
    for chunk in translator.push_chunk(sse.as_bytes()).expect("push sse") {
        agg.push_chunk(chunk).expect("agg push");
    }
    for chunk in translator.finish().expect("finish sse") {
        agg.push_chunk(chunk).expect("agg finish push");
    }
    let (status, merged) = agg.finish().expect("agg finish");
    assert_eq!(status, 200);
    assert_eq!(merged["responseId"], "resp_1");
    assert_eq!(
        merged["candidates"][0]["content"]["parts"][0]["text"],
        "Hi there"
    );
    assert_eq!(merged["candidates"][0]["finishReason"], "STOP");

    // Verify concurrent tool call cap.
    let mut bounded = ResponsesSseTranslator::with_config_and_limits(cfg, 64 * 1024, 1024);
    for i in 0..MAX_CONCURRENT_TOOL_CALLS {
        let ev = format!(
            "data: {{\"type\":\"response.output_item.added\",\"output_index\":{i},\"item\":{{\"type\":\"function_call\",\"id\":\"fc_{i}\",\"call_id\":\"c_{i}\",\"name\":\"f\"}}}}\n\n"
        );
        bounded.push_chunk(ev.as_bytes()).expect("within cap");
    }
    let overflow = format!(
        "data: {{\"type\":\"response.output_item.added\",\"output_index\":{MAX_CONCURRENT_TOOL_CALLS},\"item\":{{\"type\":\"function_call\",\"id\":\"fc_over\",\"call_id\":\"c_over\",\"name\":\"f\"}}}}\n\n"
    );
    assert!(bounded.push_chunk(overflow.as_bytes()).is_err());
}

#[test]
fn adapter_enforces_s3_url_and_responses_path_validation() {
    let wake = Arc::new(WakeDetector::new());

    // Valid remote HTTPS with duplicate trailing `/responses` strips cleanly.
    let adapter = ResponsesAdapter::new(
        "https://api.openai.com/v1/responses/responses/",
        StandardTestDialect::new("sk-test"),
        Duration::from_secs(30),
        Arc::clone(&wake),
    )
    .expect("valid https url");
    assert_eq!(adapter.normalized_base_url(), "https://api.openai.com/v1");
    assert_eq!(
        adapter.responses_url().as_str(),
        "https://api.openai.com/v1/responses"
    );

    // Debug output must not contain the API key (S2).
    let dbg = format!("{adapter:?}");
    assert!(!dbg.contains("sk-test"));
    assert!(dbg.contains("ResponsesAdapter"));

    // Custom responses_path stripping.
    let mut custom = StandardTestDialect::new("sk-test");
    custom.responses_path = "/openai/v1/responses";
    let custom_adapter = ResponsesAdapter::new(
        "https://example.com/proxy/openai/v1/responses",
        custom,
        Duration::from_secs(30),
        Arc::clone(&wake),
    )
    .expect("valid custom path");
    assert_eq!(
        custom_adapter.normalized_base_url(),
        "https://example.com/proxy"
    );
    assert_eq!(
        custom_adapter.responses_url().as_str(),
        "https://example.com/proxy/openai/v1/responses"
    );

    // Reject non-HTTPS remote URL (S3).
    assert!(
        ResponsesAdapter::new(
            "http://api.openai.com/v1",
            StandardTestDialect::new("sk-test"),
            Duration::from_secs(30),
            Arc::clone(&wake),
        )
        .is_err()
    );

    // Reject query / fragment / credentials (S3).
    for bad in [
        "https://api.openai.com/v1?foo=bar",
        "https://api.openai.com/v1#frag",
        "https://user:pass@api.openai.com/v1",
    ] {
        assert!(
            ResponsesAdapter::new(
                bad,
                StandardTestDialect::new("sk-test"),
                Duration::from_secs(30),
                Arc::clone(&wake),
            )
            .is_err(),
            "expected rejection for {bad}"
        );
    }

    // Reject zero timeout.
    assert!(
        ResponsesAdapter::new(
            "https://api.openai.com/v1",
            StandardTestDialect::new("sk-test"),
            Duration::ZERO,
            Arc::clone(&wake),
        )
        .is_err()
    );

    // Reject invalid responses_path values.
    for bad_path in ["", "responses", "/responses/", "/"] {
        let mut d = StandardTestDialect::new("sk-test");
        d.responses_path = bad_path;
        assert!(
            ResponsesAdapter::new(
                "https://api.openai.com/v1",
                d,
                Duration::from_secs(30),
                Arc::clone(&wake),
            )
            .is_err(),
            "expected rejection for responses_path={bad_path:?}"
        );
    }
}

#[test]
fn parse_gemini_responses_path_validates_format() {
    assert_eq!(
        parse_gemini_responses_path("/v1beta/models/gpt-5:streamGenerateContent?alt=sse")
            .expect("valid stream path"),
        ("gpt-5".to_string(), true)
    );
    assert_eq!(
        parse_gemini_responses_path("/v1beta/models/models/gpt-5:generateContent")
            .expect("valid unary path"),
        ("gpt-5".to_string(), false)
    );
    assert!(parse_gemini_responses_path("/v1/models/gpt-5:generateContent").is_err());
    assert!(parse_gemini_responses_path("/v1beta/models/:generateContent").is_err());
    assert!(parse_gemini_responses_path("/v1beta/models/gpt-5:countTokens").is_err());
    assert!(parse_gemini_responses_path("/v1beta/models/a/b:generateContent").is_err());
}

#[test]
fn sanitize_responses_error_json_never_reflects_secrets() {
    let raw = br#"{"error":{"code":"invalid_api_key","message":"Invalid key sk-secret-999"}}"#;
    let (status, out) = sanitize_responses_error_json("OpenAI", 401, raw);
    assert_eq!(status, 401);
    assert_eq!(out["error"]["status"], "UNAUTHENTICATED");
    assert_eq!(
        out["error"]["message"],
        "OpenAI authentication failed — check API key or session"
    );
    assert!(!out.to_string().contains("sk-secret-999"));
}

#[derive(Clone)]
struct MockUpstreamState {
    requests: RecordedRequestLog,
    attempts: Arc<AtomicUsize>,
    fail_first_401: bool,
    always_401: bool,
}

async fn mock_responses_handler(
    State(state): State<MockUpstreamState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let attempt = state.attempts.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    state
        .requests
        .lock()
        .expect("lock requests")
        .push((auth, accept.clone(), parsed.clone()));

    if state.always_401 || (state.fail_first_401 && attempt == 0) {
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"error":{"code":"invalid_api_key","message":"bad token sk-leak"}}"#,
            ))
            .expect("build 401 response");
    }

    if parsed.get("stream").and_then(Value::as_bool) == Some(true) {
        let sse = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Streamed ok\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_stream_1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2,\"total_tokens\":7}}}\n\n",
        );
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(sse))
            .expect("build sse response")
    } else {
        let unary = json!({
            "id": "resp_unary_1",
            "status": "completed",
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Unary ok" }]
            }],
            "usage": {
                "input_tokens": 8,
                "output_tokens": 3,
                "total_tokens": 11
            }
        });
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(unary.to_string()))
            .expect("build unary response")
    }
}

async fn spawn_mock_server(state: MockUpstreamState) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/v1/responses", post(mock_responses_handler))
        .with_state(state);
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), handle)
}

async fn collect_body(mut resp: crate::ForwardResponse) -> Bytes {
    let mut out = Vec::new();
    while let Some(chunk) = resp.stream.next().await {
        out.extend_from_slice(&chunk.expect("stream chunk"));
    }
    Bytes::from(out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_forwards_streaming_and_unary_and_isolates_api_key_override() {
    let state = MockUpstreamState {
        requests: Arc::new(Mutex::new(Vec::new())),
        attempts: Arc::new(AtomicUsize::new(0)),
        fail_first_401: false,
        always_401: false,
    };
    let (base_url, handle) = spawn_mock_server(state.clone()).await;

    let dialect = StandardTestDialect::new("sk-dialect-key");
    let adapter = ResponsesAdapter::new(
        &base_url,
        dialect,
        Duration::from_secs(10),
        Arc::new(WakeDetector::new()),
    )
    .expect("build adapter")
    .with_connect_retry_delay(Duration::from_millis(1));

    // 1. Non-force_stream unary request -> stream: false, Accept: application/json.
    let unary_req = ForwardRequest {
        path_and_query: "/v1beta/models/gpt-5:generateContent".to_string(),
        body: Bytes::from(
            json!({ "contents": [{ "role": "user", "parts": [{ "text": "ping" }] }] }).to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: Some("AIzaShouldNeverLeak".to_string()),
        conversation_id: None,
    };
    let unary_resp = adapter.forward_gemini(unary_req).await.expect("unary call");
    assert_eq!(unary_resp.status, 200);
    assert_eq!(unary_resp.content_type.as_deref(), Some("application/json"));
    let unary_bytes = collect_body(unary_resp).await;
    let unary_json: Value = serde_json::from_slice(&unary_bytes).expect("parse unary json");
    assert_eq!(
        unary_json["candidates"][0]["content"]["parts"][0]["text"],
        "Unary ok"
    );
    assert_eq!(unary_json["responseId"], "resp_unary_1");

    // 2. Streaming request -> stream: true, Accept: text/event-stream.
    let stream_req = ForwardRequest {
        path_and_query: "/v1beta/models/gpt-5:streamGenerateContent?alt=sse".to_string(),
        body: Bytes::from(
            json!({ "contents": [{ "role": "user", "parts": [{ "text": "ping" }] }] }).to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: Some("AIzaShouldNeverLeak".to_string()),
        conversation_id: None,
    };
    let stream_resp = adapter
        .forward_gemini(stream_req)
        .await
        .expect("stream call");
    assert_eq!(stream_resp.status, 200);
    assert_eq!(
        stream_resp.content_type.as_deref(),
        Some("text/event-stream")
    );
    let stream_bytes = collect_body(stream_resp).await;
    let stream_text = String::from_utf8(stream_bytes.to_vec()).expect("utf8 sse");
    assert!(stream_text.contains("Streamed ok"));
    assert!(stream_text.contains("resp_stream_1"));

    // Verify S2/S3 api_key_override isolation & headers.
    {
        let recorded = state.requests.lock().expect("lock requests");
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].0, "Bearer sk-dialect-key");
        assert_eq!(recorded[0].1, "application/json");
        assert_eq!(recorded[0].2["stream"], false);
        assert_eq!(recorded[1].0, "Bearer sk-dialect-key");
        assert_eq!(recorded[1].1, "text/event-stream");
        assert_eq!(recorded[1].2["stream"], true);
    }

    // 3. health_check checks prepare_auth without issuing an HTTP request.
    adapter.health_check().await.expect("health check ok");
    assert_eq!(state.attempts.load(Ordering::SeqCst), 2);

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_401_retry_respects_dialect_capability_and_passes_auth_context() {
    // A. API-key dialect (`supports_refresh == false`): 401 does NOT retry.
    let state_no_retry = MockUpstreamState {
        requests: Arc::new(Mutex::new(Vec::new())),
        attempts: Arc::new(AtomicUsize::new(0)),
        fail_first_401: false,
        always_401: true,
    };
    let (base_no_retry, handle_a) = spawn_mock_server(state_no_retry.clone()).await;
    let dialect_a = StandardTestDialect::new("sk-static");
    let adapter_a = ResponsesAdapter::new(
        &base_no_retry,
        dialect_a.clone(),
        Duration::from_secs(10),
        Arc::new(WakeDetector::new()),
    )
    .expect("adapter_a");

    let req = ForwardRequest {
        path_and_query: "/v1beta/models/gpt-5:generateContent".to_string(),
        body: Bytes::from(
            json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }] }).to_string(),
        ),
        content_type: Some("application/json".to_string()),
        api_key_override: None,
        conversation_id: None,
    };
    let resp_a = adapter_a
        .forward_gemini(req.clone())
        .await
        .expect("401 response");
    assert_eq!(resp_a.status, 401);
    let body_a = collect_body(resp_a).await;
    let json_a: Value = serde_json::from_slice(&body_a).expect("parse 401");
    assert_eq!(
        json_a["error"]["message"],
        "OpenAI authentication failed — check API key or session"
    );
    assert!(!body_a.windows(7).any(|w| w == b"sk-leak"));
    assert_eq!(state_no_retry.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        *dialect_a.observed_responses.lock().expect("lock"),
        vec![(401, 1)]
    );
    handle_a.abort();

    // B. Refresh-capable dialect (`supports_refresh == true`): 401 retries once with force_refresh.
    let state_retry = MockUpstreamState {
        requests: Arc::new(Mutex::new(Vec::new())),
        attempts: Arc::new(AtomicUsize::new(0)),
        fail_first_401: true,
        always_401: false,
    };
    let (base_retry, handle_b) = spawn_mock_server(state_retry.clone()).await;
    let mut dialect_b = StandardTestDialect::new("sk-oauth");
    dialect_b.supports_refresh = true;
    dialect_b.force_stream = true;
    let adapter_b = ResponsesAdapter::new(
        &base_retry,
        dialect_b.clone(),
        Duration::from_secs(10),
        Arc::new(WakeDetector::new()),
    )
    .expect("adapter_b");

    let resp_b = adapter_b
        .forward_gemini(req)
        .await
        .expect("retried response");
    assert_eq!(resp_b.status, 200);
    let body_b = collect_body(resp_b).await;
    let json_b: Value = serde_json::from_slice(&body_b).expect("parse aggregated");
    assert_eq!(
        json_b["candidates"][0]["content"]["parts"][0]["text"],
        "Streamed ok"
    );
    assert_eq!(state_retry.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        *dialect_b.auth_calls.lock().expect("lock auth_calls"),
        vec![(None, false), (None, true)]
    );
    assert_eq!(
        *dialect_b.observed_responses.lock().expect("lock observed"),
        vec![(401, 1), (200, 2)]
    );
    let reqs = state_retry.requests.lock().expect("lock reqs");
    assert_eq!(reqs[0].0, "Bearer sk-oauth");
    assert_eq!(reqs[1].0, "Bearer sk-oauth-refreshed");
    handle_b.abort();
}

#[test]
fn sse_translator_handles_reasoning_text_delta_and_repairs_tool_args() {
    let config = ResponsesTranslatorConfig::standard("OpenCode Go");
    let request = json!({
        "tools": [{
            "type": "function",
            "name": "call_mcp_tool",
            "parameters": {
                "type": "object",
                "properties": {
                    "ServerName": { "type": "string" },
                    "Arguments": {}
                }
            }
        }]
    });
    let schemas = Arc::new(crate::tool_args::ToolSchemas::from_upstream_request(
        &request,
    ));
    let mut tx = ResponsesSseTranslator::with_config(config).with_tool_schemas(schemas);
    let sse = concat!(
        "data: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"thinking...\"}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"call_mcp_tool\",\"arguments\":\"\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":0,\"delta\":\"{\\\"ServerName\\\":\\\"{\\\\\\\"x\\\\\\\":1}\\\",\\\"Arguments\\\":\\\"{\\\\\\\"user\\\\\\\":1}\\\"}\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"call_mcp_tool\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
    );
    let mut chunks = tx.push_chunk(sse.as_bytes()).expect("push");
    chunks.extend(tx.finish().expect("finish"));
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["thought"],
        true
    );
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["text"],
        "thinking..."
    );
    let args = &chunks[1]["candidates"][0]["content"]["parts"][0]["functionCall"]["args"];
    assert_eq!(args["Arguments"], json!({ "user": 1 }));
    assert_eq!(args["ServerName"], json!("{\"x\":1}"));
}

#[test]
fn request_translator_forwards_sampling_params_and_gemini_customization() {
    struct SamplingDialect;
    impl ResponsesDialect for SamplingDialect {
        type AuthContext = ();
        fn provider_name(&self) -> &'static str {
            "sampling"
        }
        fn provider_display_name(&self) -> &'static str {
            "Sampling"
        }
        fn resolve_model(&self, url_model: &str) -> Result<ResolvedResponsesModel, ProviderError> {
            Ok(ResolvedResponsesModel {
                upstream_model: url_model.to_string(),
                canonical_model: url_model.to_string(),
                effort_override: None,
                disable_reasoning: false,
            })
        }
        fn prepare_auth<'a>(
            &'a self,
            _session_id: Option<&'a str>,
            _force_refresh: bool,
        ) -> crate::BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>>
        {
            Box::pin(async {
                Ok(PreparedRequestAuth {
                    headers: Vec::new(),
                    context: (),
                })
            })
        }
        fn send_sampling_params(&self) -> bool {
            true
        }
        fn customize_request_from_gemini(
            &self,
            body: &mut serde_json::Map<String, Value>,
            _resolved: &ResolvedResponsesModel,
            gemini_root: &serde_json::Map<String, Value>,
        ) {
            if gemini_root.contains_key("generationConfig") {
                body.insert("reasoning".to_string(), json!({ "effort": "max" }));
            }
        }
    }

    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "temperature": 0.4, "topP": 0.9, "maxOutputTokens": 256 }
    });
    let resolved = ResolvedResponsesModel {
        upstream_model: "m1".to_string(),
        canonical_model: "m1".to_string(),
        effort_override: None,
        disable_reasoning: false,
    };
    let out = translate_gemini_to_responses_request(
        &SamplingDialect,
        &resolved,
        &serde_json::to_vec(&body).unwrap(),
        false,
        None,
    )
    .expect("translate");
    assert_eq!(out["temperature"], json!(0.4));
    assert_eq!(out["top_p"], json!(0.9));
    assert_eq!(out["max_output_tokens"], json!(256));
    assert_eq!(out["reasoning"]["effort"], json!("max"));
}

#[test]
fn unary_translator_extracts_reasoning_text_content_parts() {
    let config = ResponsesTranslatorConfig::standard("OpenCode Go");
    let body = json!({
        "id": "resp_r1",
        "status": "completed",
        "output": [
            {
                "type": "reasoning",
                "id": "rs_1",
                "content": [{ "type": "reasoning_text", "text": "step by step" }]
            },
            {
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "answer" }]
            }
        ]
    });
    let (status, out) =
        translate_responses_unary_json(&config, &serde_json::to_vec(&body).unwrap())
            .expect("unary");
    assert_eq!(status, 200);
    let parts = out["candidates"][0]["content"]["parts"].as_array().unwrap();
    assert_eq!(parts[0]["thought"], true);
    assert_eq!(parts[0]["text"], "step by step");
    assert_eq!(parts[1]["text"], "answer");
}

#[test]
fn sse_translator_deduplicates_reasoning_text_after_summary_for_same_item() {
    let config = ResponsesTranslatorConfig::standard("OpenCode Go");
    let mut tx = ResponsesSseTranslator::with_config(config);
    let sse = concat!(
        // Item 0: emits reasoning_summary_text.delta first; subsequent reasoning_text.delta
        // and output_item.done for the same item must be deduplicated.
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"output_index\":0,\"delta\":\"summary thought\"}\n\n",
        "data: {\"type\":\"response.reasoning_text.delta\",\"item_id\":\"rs_1\",\"output_index\":0,\"delta\":\"raw duplicate thought\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"summary thought\"}],\"content\":[{\"type\":\"reasoning_text\",\"text\":\"raw duplicate thought\"}]}}\n\n",
        // Item 1: emits only reasoning_text.delta (no summary) — must be emitted normally.
        "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"rs_2\",\"type\":\"reasoning\"}}\n\n",
        "data: {\"type\":\"response.reasoning_text.delta\",\"item_id\":\"rs_2\",\"output_index\":1,\"delta\":\"second item raw thought\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"rs_2\",\"type\":\"reasoning\",\"content\":[{\"type\":\"reasoning_text\",\"text\":\"second item raw thought\"}]}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
    );
    let mut chunks = tx.push_chunk(sse.as_bytes()).expect("push");
    chunks.extend(tx.finish().expect("finish"));

    let thoughts: Vec<&str> = chunks
        .iter()
        .filter_map(|c| {
            let part = c.pointer("/candidates/0/content/parts/0")?;
            (part.get("thought").and_then(Value::as_bool) == Some(true))
                .then(|| part.get("text").and_then(Value::as_str))
                .flatten()
        })
        .collect();
    assert_eq!(thoughts, vec!["summary thought", "second item raw thought"]);
}

#[test]
fn request_omits_tool_choice_when_tools_are_empty_and_emits_when_non_empty() {
    let dialect = StandardTestDialect::new("sk-test");
    let res = resolved("gpt-6-luna");

    // No `tools` declared, but `toolConfig` sets mode ANY -> `tool_choice` must be omitted.
    let without_tools = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "toolConfig": { "functionCallingConfig": { "mode": "ANY" } }
    });
    let out_without = translate_gemini_to_responses_request(
        &dialect,
        &res,
        &serde_json::to_vec(&without_tools).unwrap(),
        false,
        None,
    )
    .expect("translate without tools");
    assert!(out_without.get("tools").is_none());
    assert!(
        out_without.get("tool_choice").is_none(),
        "orphan tool_choice must not be emitted without tools: {out_without}"
    );

    // `tools` declared but filtered to empty by `allowedFunctionNames` -> `tool_choice` omitted.
    let filtered_empty = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "tools": [{ "functionDeclarations": [{ "name": "lookup", "parameters": { "type": "object" } }] }],
        "toolConfig": {
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["nonexistent"]
            }
        }
    });
    let out_filtered = translate_gemini_to_responses_request(
        &dialect,
        &res,
        &serde_json::to_vec(&filtered_empty).unwrap(),
        false,
        None,
    )
    .expect("translate with filtered-out tools");
    assert!(out_filtered.get("tools").is_none());
    assert!(out_filtered.get("tool_choice").is_none());

    // Non-empty `tools` -> `tool_choice` is emitted.
    let with_tools = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "tools": [{ "functionDeclarations": [{ "name": "lookup", "parameters": { "type": "object" } }] }],
        "toolConfig": { "functionCallingConfig": { "mode": "ANY" } }
    });
    let out_with = translate_gemini_to_responses_request(
        &dialect,
        &res,
        &serde_json::to_vec(&with_tools).unwrap(),
        false,
        None,
    )
    .expect("translate with tools");
    assert_eq!(out_with["tools"].as_array().map(Vec::len), Some(1));
    assert_eq!(out_with["tool_choice"], "required");
}

#[test]
fn reasoning_signature_codec_round_trips_large_encrypted_content_and_many_summary_items() {
    let large_encrypted = "E".repeat(600 * 1024);
    let summary: Vec<Value> = (0..150)
        .map(|i| json!({ "type": "summary_text", "text": format!("step {i}") }))
        .collect();

    let sig = encode_responses_reasoning_signature(
        RESPONSES_THOUGHT_SIGNATURE_PREFIX,
        Some("rs_large"),
        summary,
        &large_encrypted,
    )
    .expect("large signature should encode cleanly");
    assert!(sig.len() > 512 * 1024);

    let decoded = decode_responses_reasoning_signature(RESPONSES_THOUGHT_SIGNATURE_PREFIX, &sig)
        .expect("large signature should decode cleanly");
    assert_eq!(decoded.id.as_deref(), Some("rs_large"));
    assert_eq!(decoded.summary.len(), 150);
    assert_eq!(decoded.summary[149]["text"], "step 149");
    assert_eq!(decoded.encrypted_content.len(), 600 * 1024);

    // Oversized reasoning ID (> 256 bytes) is still rejected on decode / dropped on encode.
    let long_id = "r".repeat(257);
    let sig_long_id = encode_responses_reasoning_signature(
        RESPONSES_THOUGHT_SIGNATURE_PREFIX,
        Some(&long_id),
        vec![],
        "enc_ok",
    )
    .expect("encodes without oversized id");
    let decoded_no_id =
        decode_responses_reasoning_signature(RESPONSES_THOUGHT_SIGNATURE_PREFIX, &sig_long_id)
            .expect("decodes without id");
    assert!(decoded_no_id.id.is_none());

    // Malformed and foreign signatures remain rejected.
    assert!(
        decode_responses_reasoning_signature(RESPONSES_THOUGHT_SIGNATURE_PREFIX, "not-base64!")
            .is_none()
    );
    assert!(decode_responses_reasoning_signature("agyc:codex:v1:", &sig).is_none());
}

#[test]
fn usage_metadata_subtracts_reasoning_tokens_without_underflow_unary_and_sse() {
    struct Case {
        name: &'static str,
        output_tokens: u64,
        details: Option<Value>,
        total_tokens: u64,
        expected_candidates: u64,
        expected_thoughts: u64,
    }

    let cases = [
        Case {
            name: "reasoning_present",
            output_tokens: 100,
            details: Some(json!({ "reasoning_tokens": 40 })),
            total_tokens: 200,
            expected_candidates: 60,
            expected_thoughts: 40,
        },
        Case {
            name: "reasoning_zero",
            output_tokens: 50,
            details: Some(json!({ "reasoning_tokens": 0 })),
            total_tokens: 150,
            expected_candidates: 50,
            expected_thoughts: 0,
        },
        Case {
            name: "details_omitted",
            output_tokens: 50,
            details: None,
            total_tokens: 150,
            expected_candidates: 50,
            expected_thoughts: 0,
        },
        Case {
            name: "malformed_reasoning_exceeds_output",
            output_tokens: 10,
            details: Some(json!({ "reasoning_tokens": 25 })),
            total_tokens: 110,
            expected_candidates: 0,
            expected_thoughts: 25,
        },
    ];

    let cfg = ResponsesTranslatorConfig::standard("OpenAI");

    for case in cases {
        let mut usage = Map::new();
        usage.insert("input_tokens".to_string(), json!(100));
        usage.insert("output_tokens".to_string(), json!(case.output_tokens));
        usage.insert("total_tokens".to_string(), json!(case.total_tokens));
        if let Some(details) = case.details {
            usage.insert("output_tokens_details".to_string(), details);
        }
        let usage_val = Value::Object(usage);

        // 1. Unary response path
        let unary_payload = serde_json::to_vec(&json!({
            "id": format!("resp_unary_{}", case.name),
            "status": "completed",
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "ok" }]
            }],
            "usage": usage_val
        }))
        .unwrap();
        let (status, unary_out) = translate_responses_unary_json(&cfg, &unary_payload).unwrap();
        assert_eq!(status, 200, "unary status for {}", case.name);
        assert_eq!(
            unary_out["usageMetadata"],
            json!({
                "promptTokenCount": 100,
                "cachedContentTokenCount": 0,
                "candidatesTokenCount": case.expected_candidates,
                "thoughtsTokenCount": case.expected_thoughts,
                "totalTokenCount": case.total_tokens,
            }),
            "unary usageMetadata mismatch for {}",
            case.name
        );

        // 2. Streaming SSE path
        let mut translator = ResponsesSseTranslator::with_config(cfg.clone());
        let sse = format!(
            "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}}\n\n\
             data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_sse_{name}\",\"usage\":{usage}}}}}\n\n",
            name = case.name,
            usage = serde_json::to_string(&usage_val).unwrap(),
        );
        let mut chunks = translator.push_chunk(sse.as_bytes()).unwrap();
        chunks.extend(translator.finish().unwrap());
        let usage_chunk = chunks
            .iter()
            .find(|c| c.get("usageMetadata").is_some())
            .expect("SSE stream must emit usageMetadata chunk");
        assert_eq!(
            usage_chunk["usageMetadata"],
            json!({
                "promptTokenCount": 100,
                "cachedContentTokenCount": 0,
                "candidatesTokenCount": case.expected_candidates,
                "thoughtsTokenCount": case.expected_thoughts,
                "totalTokenCount": case.total_tokens,
            }),
            "SSE usageMetadata mismatch for {}",
            case.name
        );
    }
}
