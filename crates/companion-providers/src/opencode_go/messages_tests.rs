use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use companion_core::{
    OpenCodeGoCatalog, OpenCodeGoConfig, OpenCodeGoCredentials, RoutingEffort,
    install_opencode_go_catalog,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::dialect::{OPENCODE_GO_MESSAGES_PATH, OpenCodeGoMessagesDialect, is_claude_model_id};
use super::provider::{AuthSource, OpenCodeGoProvider, normalize_opencode_go_base_url};
use super::translate::sanitize_opencode_go_error_json;
use crate::anthropic_messages::{
    ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, AnthropicMessagesDialect,
    decode_anthropic_thinking_signature, scope_anthropic_thought_signature_prefix,
    translate_gemini_to_messages_request,
};
use crate::{ByteStream, ForwardRequest, ProviderAdapter, ProviderError};

/// Serializes tests that mutate the process-global `LIVE_CATALOG` and guarantees
/// restoration to `OpenCodeGoCatalog::seed()` even if a test panics.
struct LiveCatalogGuard {
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl LiveCatalogGuard {
    async fn acquire() -> Self {
        static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
        let lock = LOCK
            .get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await;
        Self { _lock: lock }
    }
}

impl Drop for LiveCatalogGuard {
    fn drop(&mut self) {
        install_opencode_go_catalog(OpenCodeGoCatalog::seed());
    }
}

type Seen = Arc<Mutex<Vec<(String, HeaderMap, Value)>>>;

trait NextBody {
    async fn next_body(self) -> String;
}

impl NextBody for ByteStream {
    async fn next_body(mut self) -> String {
        let mut out = Vec::new();
        while let Some(c) = self.next().await {
            out.extend_from_slice(&c.unwrap());
        }
        String::from_utf8(out).unwrap()
    }
}

fn provider(base_url: String) -> OpenCodeGoProvider {
    let cfg = OpenCodeGoConfig {
        base_url,
        ..OpenCodeGoConfig::default()
    };
    OpenCodeGoProvider::from_config_with_credentials(
        &cfg,
        Some(OpenCodeGoCredentials::parse("sk-test-opencode").unwrap()),
        Duration::from_secs(10),
    )
    .unwrap()
}

fn messages_dialect() -> OpenCodeGoMessagesDialect {
    OpenCodeGoMessagesDialect::new(AuthSource::Static(Some(
        OpenCodeGoCredentials::parse("sk-test-opencode").unwrap(),
    )))
}

async fn spawn_messages_mock(seen: Seen) -> String {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();

    let seen_msg = Arc::clone(&seen);
    let seen_chat = Arc::clone(&seen);

    let router = Router::new()
        .route(
            "/go/anthropic/v1/messages",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let seen = Arc::clone(&seen_msg);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    let stream = parsed["stream"].as_bool().unwrap_or(false);
                    let model = parsed["model"].as_str().unwrap_or("").to_string();
                    seen.lock()
                        .unwrap()
                        .push(("/anthropic/v1/messages".to_string(), headers, parsed));
                    if model == "denied-model" {
                        return Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                r#"{"type":"error","error":{"type":"permission_error","message":"Model access is disabled for denied-model in workspace ws-secret-999"}}"#,
                            ))
                            .unwrap();
                    }
                    if model == "overloaded-model" {
                        return Response::builder()
                            .status(StatusCode::from_u16(529).unwrap())
                            .header("content-type", "application/json")
                            .header("retry-after", "7")
                            .body(Body::from(
                                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded internal shard-42"}}"#,
                            ))
                            .unwrap();
                    }
                    if stream {
                        let sse = concat!(
                            "event: message_start\n",
                            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_sse_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-haiku-5-5\",\"content\":[],\"usage\":{\"input_tokens\":20,\"cache_creation_input_tokens\":5983,\"cache_read_input_tokens\":0,\"output_tokens\":0}}}\n\n",
                            "event: content_block_start\n",
                            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
                            "event: content_block_delta\n",
                            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Let me think.\"}}\n\n",
                            "event: content_block_delta\n",
                            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_sse_1\"}}\n\n",
                            "event: content_block_stop\n",
                            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                            "event: content_block_start\n",
                            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                            "event: content_block_delta\n",
                            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello from Haiku\"}}\n\n",
                            "event: content_block_stop\n",
                            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
                            "event: message_delta\n",
                            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":99,\"output_tokens_details\":{\"thinking_tokens\":20}}}\n\n",
                            "event: message_stop\n",
                            "data: {\"type\":\"message_stop\"}\n\n"
                        );
                        Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap()
                    } else {
                        let unary = json!({
                            "id": "msg_unary_1",
                            "type": "message",
                            "role": "assistant",
                            "model": model,
                            "content": [{
                                "type": "tool_use",
                                "id": "toolu_1",
                                "name": "call_mcp_tool",
                                "input": {
                                    "ServerName": "example",
                                    "Arguments": "{\"k\":1}"
                                }
                            }],
                            "stop_reason": "tool_use",
                            "usage": {
                                "input_tokens": 15,
                                "cache_creation_input_tokens": 300,
                                "cache_read_input_tokens": 50,
                                "output_tokens": 40,
                                "output_tokens_details": { "thinking_tokens": 10 }
                            }
                        });
                        Response::builder()
                            .header("content-type", "application/json")
                            .body(Body::from(serde_json::to_vec(&unary).unwrap()))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/go/openai/v1/chat/completions",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let seen = Arc::clone(&seen_chat);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    seen.lock()
                        .unwrap()
                        .push(("/openai/v1/chat/completions".to_string(), headers, parsed));
                    let unary = json!({
                        "id": "chatcmpl_fallback",
                        "choices": [{
                            "finish_reason": "stop",
                            "message": { "role": "assistant", "content": "chat-fallback" }
                        }],
                        "usage": { "prompt_tokens": 5, "completion_tokens": 2 }
                    });
                    Response::builder()
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_vec(&unary).unwrap()))
                        .unwrap()
                }
            }),
        );

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}/go")
}

#[test]
fn normalize_opencode_go_base_url_strips_messages_before_anthropic_v1() {
    assert_eq!(
        normalize_opencode_go_base_url("https://opencode.ai/inference/go/anthropic/v1/messages/")
            .unwrap(),
        "https://opencode.ai/inference/go"
    );
    assert_eq!(
        normalize_opencode_go_base_url("https://opencode.ai/inference/go/anthropic/v1").unwrap(),
        "https://opencode.ai/inference/go"
    );
    assert_eq!(
        normalize_opencode_go_base_url("https://opencode.ai/inference/go/openai/v1/responses/")
            .unwrap(),
        "https://opencode.ai/inference/go"
    );

    let cfg = OpenCodeGoConfig {
        base_url: "https://opencode.ai/inference/go/anthropic/v1/messages/".into(),
        ..OpenCodeGoConfig::default()
    };
    let p = OpenCodeGoProvider::from_config_with_credentials(&cfg, None, Duration::from_secs(5))
        .unwrap();
    assert_eq!(
        p.messages.messages_url().as_str(),
        "https://opencode.ai/inference/go/anthropic/v1/messages"
    );
    assert_eq!(
        p.chat.completions_url().as_str(),
        "https://opencode.ai/inference/go/openai/v1/chat/completions"
    );
    assert_eq!(
        p.responses.responses_url().as_str(),
        "https://opencode.ai/inference/go/openai/v1/responses"
    );
}

#[test]
fn messages_dialect_snapshots_capabilities_and_claude_flags() {
    let dialect = messages_dialect();
    assert_eq!(dialect.messages_path(), OPENCODE_GO_MESSAGES_PATH);
    assert!(dialect.repair_stringified_tool_args());
    assert!(is_claude_model_id("claude-haiku-5-5"));
    assert!(!is_claude_model_id("qwen4-max"));

    let claude = dialect.resolve_model("ocgo-claude-haiku-5-5-high").unwrap();
    assert_eq!(claude.upstream_model, "claude-haiku-5-5");
    assert_eq!(claude.canonical_model, "claude-haiku-5-5");
    assert_eq!(claude.effort_override, Some(RoutingEffort::High));
    assert!(claude.caps.adaptive_summarized_display);
    assert!(claude.caps.mutually_exclusive_temp_and_top_p);
    assert!(claude.caps.strict_thinking_tool_chain);
    assert!(claude.caps.supports_pdf);
    assert!(claude.caps.supports_explicit_cache);
    assert!(!claude.caps.supports_temperature);
    assert!(!claude.caps.supports_top_p);
    assert!(!claude.caps.supports_top_k);
    assert!(claude.caps.reasoning_toggle);
    assert!(!claude.caps.reasoning_budget_supported);

    let qwen = dialect.resolve_model("ocgo-qwen4-max").unwrap();
    assert_eq!(qwen.upstream_model, "qwen4-max");
    assert_eq!(qwen.canonical_model, "qwen4-max");
    assert_eq!(qwen.effort_override, None);
    assert!(!qwen.caps.adaptive_summarized_display);
    assert!(!qwen.caps.mutually_exclusive_temp_and_top_p);
    assert!(!qwen.caps.strict_thinking_tool_chain);
    assert!(!qwen.caps.supports_pdf);
    assert!(qwen.caps.supports_explicit_cache);
    assert!(qwen.caps.reasoning_budget_supported);
    assert_eq!(qwen.caps.reasoning_budget_max, Some(131_072));

    let minimax = dialect.resolve_model("ocgo-minimax-m3").unwrap();
    assert_eq!(minimax.upstream_model, "minimax-m3");
    assert!(!minimax.caps.strict_thinking_tool_chain);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn messages_provider_routes_streaming_and_unary_with_auth_and_extra_usage() {
    let _guard = LiveCatalogGuard::acquire().await;
    let seen: Seen = Arc::default();
    let p = provider(spawn_messages_mock(Arc::clone(&seen)).await);

    // 1. Streaming SSE to POST /anthropic/v1/messages
    let stream_req = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-claude-haiku-5-5:streamGenerateContent?alt=sse".into(),
        body: Bytes::from(
            json!({
                "systemInstruction": { "parts": [{ "text": "Be concise." }] },
                "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
                "generationConfig": {
                    "thinkingConfig": { "thinkingLevel": "HIGH", "includeThoughts": true }
                },
                "tools": [{
                    "functionDeclarations": [{
                        "name": "lookup",
                        "parameters": { "type": "OBJECT", "properties": { "q": { "type": "STRING" } } }
                    }]
                }]
            })
            .to_string(),
        ),
        content_type: Some("application/json".into()),
        api_key_override: Some("AIza-must-not-leak".into()),
        conversation_id: Some("conv-msg-1".into()),
    };

    let stream_resp = p.forward_gemini(stream_req).await.unwrap();
    assert_eq!(stream_resp.status, 200);
    let extra_usage = Arc::clone(
        stream_resp
            .extra_usage
            .as_ref()
            .expect("messages adapter sets extra_usage"),
    );
    let sse_text = stream_resp.stream.next_body().await;
    assert!(
        sse_text.contains("\"text\":\"Let me think.\""),
        "{sse_text}"
    );
    assert!(
        sse_text.contains("\"text\":\"Hello from Haiku\""),
        "{sse_text}"
    );
    let sig = sse_text
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
        .find_map(|frame| {
            frame
                .pointer("/candidates/0/content/parts/0/thoughtSignature")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| panic!("expected thoughtSignature frame in SSE: {sse_text}"));
    let haiku_prefix = scope_anthropic_thought_signature_prefix(
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX,
        "claude-haiku-5-5",
    );
    let decoded = decode_anthropic_thinking_signature(&haiku_prefix, &sig).expect(
        "thoughtSignature must decode with model-scoped agyc:anthropic:v1:claude-haiku-5-5: prefix",
    );
    assert_eq!(decoded.len(), 1);
    assert_eq!(
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &sig),
        None,
        "unscoped prefix must reject model-scoped signature"
    );
    let qwen_prefix =
        scope_anthropic_thought_signature_prefix(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, "qwen4-max");
    assert_eq!(
        decode_anthropic_thinking_signature(&qwen_prefix, &sig),
        None,
        "foreign-model prefix must reject claude-haiku-5-5 signature"
    );
    assert!(sse_text.contains("\"promptTokenCount\":6003"), "{sse_text}");
    assert!(sse_text.contains("\"thoughtsTokenCount\":20"), "{sse_text}");
    assert!(
        sse_text.contains("\"candidatesTokenCount\":79"),
        "{sse_text}"
    );
    assert_eq!(extra_usage.cache_write_tokens(), 5983);

    let (path, headers, sent_body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(path, "/anthropic/v1/messages");
    assert_eq!(headers["x-api-key"], "sk-test-opencode");
    assert!(headers.get("authorization").is_none());
    assert_eq!(headers["anthropic-version"], "2023-06-01");
    assert_eq!(headers["x-opencode-session"], "conv-msg-1");
    assert!(!format!("{headers:?}").contains("AIza"));
    assert_eq!(sent_body["model"], "claude-haiku-5-5");
    assert_eq!(sent_body["stream"], true);
    assert_eq!(
        sent_body["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(sent_body["output_config"], json!({ "effort": "high" }));
    assert_eq!(
        sent_body["system"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        sent_body["tools"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );

    // 2. Unary JSON repairs stringified MCP tool args and populates extra_usage
    let unary_req = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-claude-haiku-5-5:generateContent".into(),
        body: Bytes::from(
            json!({
                "contents": [{ "role": "user", "parts": [{ "text": "run tool" }] }],
                "tools": [{
                    "functionDeclarations": [{
                        "name": "call_mcp_tool",
                        "parameters": {
                            "type": "OBJECT",
                            "properties": {
                                "ServerName": { "type": "STRING" },
                                "Arguments": { "description": "raw args" }
                            }
                        }
                    }]
                }]
            })
            .to_string(),
        ),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: Some("conv-msg-2".into()),
    };
    let unary_resp = p.forward_gemini(unary_req).await.unwrap();
    assert_eq!(unary_resp.status, 200);
    let unary_extra = Arc::clone(unary_resp.extra_usage.as_ref().unwrap());
    let unary_json: Value = serde_json::from_str(&unary_resp.stream.next_body().await).unwrap();
    assert_eq!(unary_extra.cache_write_tokens(), 300);
    assert_eq!(unary_json["usageMetadata"]["promptTokenCount"], 365);
    assert_eq!(unary_json["usageMetadata"]["cachedContentTokenCount"], 50);
    assert_eq!(unary_json["usageMetadata"]["thoughtsTokenCount"], 10);
    assert_eq!(unary_json["usageMetadata"]["candidatesTokenCount"], 30);
    assert_eq!(
        unary_json["candidates"][0]["content"]["parts"][0]["functionCall"]["args"]["Arguments"],
        json!({ "k": 1 })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_catalog_n_plus_1_routes_non_seed_messages_model_and_fails_closed_on_unknown() {
    let _guard = LiveCatalogGuard::acquire().await;
    let seen: Seen = Arc::default();
    let p = provider(spawn_messages_mock(Arc::clone(&seen)).await);

    // Seed mode (`catalog.live == false`): unknown custom model falls back to ChatCompletions.
    let seed_unknown = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-custom-unlisted:generateContent".into(),
        body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: None,
    };
    let seed_resp = p.forward_gemini(seed_unknown).await.unwrap();
    assert_eq!(seed_resp.status, 200);
    let _ = seed_resp.stream.next_body().await;
    let (seed_path, _, seed_body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(seed_path, "/openai/v1/chat/completions");
    assert_eq!(seed_body["model"], "custom-unlisted");

    // Live mode (`catalog.live == true`): install live catalog containing seed models plus a
    // brand-new non-seed `api.messages` model ("future-claude-6").
    let parsed_live = OpenCodeGoCatalog::from_models_json(
        br#"{"object":"list","data":[
            {"id":"future-claude-6","name":"Future Claude 6","type":"chat",
             "limit":{"context":1000000,"output":128000},
             "modalities":{"input":["text","image","application/pdf"],"output":["text"]},
             "capabilities":{"reasoning":{"supported":true,"toggle":true,"effort":["low","high"]}},
             "api":{"messages":{"capabilities":{"tools":{"choice":["auto","none","required","tool"]}}}},
             "recommended_api":"messages"}
        ]}"#,
    )
    .unwrap();
    let mut live = OpenCodeGoCatalog::seed();
    live.models.extend(parsed_live.models);
    live.live = true;
    install_opencode_go_catalog(live);

    // Non-seed `api.messages` model routes to POST /anthropic/v1/messages.
    let live_msg = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-future-claude-6:generateContent".into(),
        body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: None,
    };
    let live_resp = p.forward_gemini(live_msg).await.unwrap();
    assert_eq!(live_resp.status, 200);
    let _ = live_resp.stream.next_body().await;
    let (live_path, _, live_body) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(live_path, "/anthropic/v1/messages");
    assert_eq!(live_body["model"], "future-claude-6");

    // Unknown model under live catalog fails closed with InvalidPath and sends zero HTTP calls.
    let before_err_count = seen.lock().unwrap().len();
    let live_unknown = ForwardRequest {
        path_and_query: "/v1beta/models/ocgo-custom-unlisted:generateContent".into(),
        body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
        content_type: Some("application/json".into()),
        api_key_override: None,
        conversation_id: None,
    };
    let err = p.forward_gemini(live_unknown).await.unwrap_err();
    assert!(
        matches!(err, ProviderError::InvalidPath(ref msg) if msg.contains("unsupported OpenCode Go model")),
        "expected InvalidPath, got {err:?}"
    );
    assert_eq!(seen.lock().unwrap().len(), before_err_count);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_error_slugs_and_529_map_without_leaking_error_message() {
    let dialect = messages_dialect();

    // Direct slug mapping tests (all matched before `(400, _)`).
    let (st, val) = sanitize_opencode_go_error_json(
        400,
        br#"{"type":"error","error":{"type":"permission_error","message":"workspace ws-secret-999"}}"#,
    );
    assert_eq!(st, 403);
    assert_eq!(val["error"]["status"], "PERMISSION_DENIED");
    assert!(
        !val["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ws-secret-999")
    );

    let (st, val) = sanitize_opencode_go_error_json(
        400,
        br#"{"type":"error","error":{"type":"not_found_error","message":"missing secret-path"}}"#,
    );
    assert_eq!(st, 404);
    assert_eq!(val["error"]["status"], "NOT_FOUND");
    assert!(
        !val["error"]["message"]
            .as_str()
            .unwrap()
            .contains("secret-path")
    );

    let (st, val) = sanitize_opencode_go_error_json(
        400,
        br#"{"type":"error","error":{"type":"request_too_large","message":"huge prompt text"}}"#,
    );
    assert_eq!(st, 413);
    assert!(
        !val["error"]["message"]
            .as_str()
            .unwrap()
            .contains("huge prompt")
    );

    let (st, val) = sanitize_opencode_go_error_json(
        400,
        br#"{"type":"error","error":{"type":"rate_limit_error","message":"org-123 limited"}}"#,
    );
    assert_eq!(st, 429);
    assert_eq!(val["error"]["status"], "RESOURCE_EXHAUSTED");
    assert!(
        !val["error"]["message"]
            .as_str()
            .unwrap()
            .contains("org-123")
    );

    for (status, body) in [
        (529u16, br#"{}"#.as_slice()),
        (
            400u16,
            br#"{"type":"error","error":{"type":"overloaded_error","message":"shard-9"}}"#
                .as_slice(),
        ),
        (
            500u16,
            br#"{"type":"error","error":{"type":"api_error","message":"stacktrace"}}"#.as_slice(),
        ),
    ] {
        let (st, val) = dialect.sanitize_error_json(status, body).unwrap();
        assert_eq!(st, 503);
        assert_eq!(val["error"]["status"], "UNAVAILABLE");
        let msg = val["error"]["message"].as_str().unwrap();
        assert!(
            !msg.contains("shard-9") && !msg.contains("stacktrace"),
            "{msg}"
        );
    }

    // End-to-end HTTP 403 permission_error and 529 overloaded_error through OpenCodeGoProvider.
    let _guard = LiveCatalogGuard::acquire().await;
    let parsed_live = OpenCodeGoCatalog::from_models_json(
        br#"{"object":"list","data":[
            {"id":"denied-model","name":"Denied Model","type":"chat","api":{"messages":{}},"recommended_api":"messages"},
            {"id":"overloaded-model","name":"Overloaded Model","type":"chat","api":{"messages":{}},"recommended_api":"messages"}
        ]}"#,
    )
    .unwrap();
    let mut live = OpenCodeGoCatalog::seed();
    live.models.extend(parsed_live.models);
    live.live = true;
    install_opencode_go_catalog(live);

    let p = provider(spawn_messages_mock(Arc::default()).await);
    let denied_resp = p
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/ocgo-denied-model:generateContent".into(),
            body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(denied_resp.status, 403);
    let denied_body = denied_resp.stream.next_body().await;
    assert!(denied_body.contains("PERMISSION_DENIED"), "{denied_body}");
    assert!(!denied_body.contains("ws-secret-999"), "{denied_body}");

    let overloaded_resp = p
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/ocgo-overloaded-model:generateContent".into(),
            body: Bytes::from(r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(overloaded_resp.status, 503);
    assert_eq!(overloaded_resp.retry_after.as_deref(), Some("7"));
    let overloaded_body = overloaded_resp.stream.next_body().await;
    assert!(overloaded_body.contains("UNAVAILABLE"), "{overloaded_body}");
    assert!(overloaded_body.contains("RetryInfo"), "{overloaded_body}");
    assert!(!overloaded_body.contains("shard-42"), "{overloaded_body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn canonical_ocgo_messages_slugs_resolve_efforts_and_preserve_literal_max() {
    let _guard = LiveCatalogGuard::acquire().await;
    let dialect = messages_dialect();
    let plain = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }]
    }))
    .unwrap();
    let with_high_cfg = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH", "includeThoughts": true } }
    }))
    .unwrap();

    // 1. Canonical `ocgo--claude-haiku-5-5~ehigh`
    let high = dialect
        .resolve_model("ocgo--claude-haiku-5-5~ehigh")
        .unwrap();
    assert_eq!(high.upstream_model, "claude-haiku-5-5");
    assert_eq!(high.canonical_model, "claude-haiku-5-5");
    assert_eq!(high.effort_override, Some(RoutingEffort::High));
    let out_high = translate_gemini_to_messages_request(&dialect, &high, &plain, true).unwrap();
    assert_eq!(out_high["model"], "claude-haiku-5-5");
    assert_eq!(
        out_high["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(out_high["output_config"], json!({ "effort": "high" }));

    // 2. Canonical `ocgo--claude-haiku-5-5~eoff` forces disabled even with thinkingConfig
    let off = dialect
        .resolve_model("ocgo--claude-haiku-5-5~eoff")
        .unwrap();
    assert_eq!(off.upstream_model, "claude-haiku-5-5");
    assert_eq!(off.canonical_model, "claude-haiku-5-5");
    assert_eq!(off.effort_override, Some(RoutingEffort::Off));
    let out_off =
        translate_gemini_to_messages_request(&dialect, &off, &with_high_cfg, true).unwrap();
    assert_eq!(out_off["thinking"], json!({ "type": "disabled" }));
    assert!(out_off.get("output_config").is_none());

    // 3. Canonical `ocgo--claude-haiku-5-5~eon` falls through to thinkingConfig (never treated as Off)
    let on = dialect.resolve_model("ocgo--claude-haiku-5-5~eon").unwrap();
    assert_eq!(on.upstream_model, "claude-haiku-5-5");
    assert_eq!(on.canonical_model, "claude-haiku-5-5");
    assert_eq!(on.effort_override, Some(RoutingEffort::On));
    let out_on_cfg =
        translate_gemini_to_messages_request(&dialect, &on, &with_high_cfg, true).unwrap();
    assert_eq!(
        out_on_cfg["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(out_on_cfg["output_config"], json!({ "effort": "high" }));
    let out_on_plain = translate_gemini_to_messages_request(&dialect, &on, &plain, true).unwrap();
    assert!(out_on_plain.get("thinking").is_none());

    // 4. Canonical `ocgo--qwen4-max` preserves literal `-max` without effort extraction
    let qwen_max = dialect.resolve_model("ocgo--qwen4-max").unwrap();
    assert_eq!(qwen_max.upstream_model, "qwen4-max");
    assert_eq!(qwen_max.canonical_model, "qwen4-max");
    assert_eq!(qwen_max.effort_override, None);
    let out_qwen = translate_gemini_to_messages_request(&dialect, &qwen_max, &plain, true).unwrap();
    assert_eq!(out_qwen["model"], "qwen4-max");
    assert!(out_qwen.get("thinking").is_none());

    // 5. Legacy `ocgo-claude-haiku-5-5-high` continues resolving identically
    let legacy = dialect.resolve_model("ocgo-claude-haiku-5-5-high").unwrap();
    assert_eq!(legacy.upstream_model, "claude-haiku-5-5");
    assert_eq!(legacy.canonical_model, "claude-haiku-5-5");
    assert_eq!(legacy.effort_override, Some(RoutingEffort::High));

    // 6. End-to-end 3-way dispatch via OpenCodeGoProvider::forward_gemini
    let seen: Seen = Arc::default();
    let p = provider(spawn_messages_mock(Arc::clone(&seen)).await);
    for (slug, body, expected_model, expected_thinking) in [
        (
            "ocgo--claude-haiku-5-5~ehigh",
            &plain,
            "claude-haiku-5-5",
            Some(json!({ "type": "adaptive", "display": "summarized" })),
        ),
        (
            "ocgo--claude-haiku-5-5~eoff",
            &with_high_cfg,
            "claude-haiku-5-5",
            Some(json!({ "type": "disabled" })),
        ),
        (
            "ocgo--claude-haiku-5-5~eon",
            &with_high_cfg,
            "claude-haiku-5-5",
            Some(json!({ "type": "adaptive", "display": "summarized" })),
        ),
        ("ocgo--qwen4-max", &plain, "qwen4-max", None),
    ] {
        let resp = p
            .forward_gemini(ForwardRequest {
                path_and_query: format!("/v1beta/models/{slug}:generateContent"),
                body: Bytes::from(body.clone()),
                content_type: Some("application/json".into()),
                api_key_override: None,
                conversation_id: None,
            })
            .await
            .unwrap();
        assert_eq!(resp.status, 200);
        let _ = resp.stream.next_body().await;
        let (path, _, sent_body) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(path, "/anthropic/v1/messages");
        assert_eq!(sent_body["model"], expected_model);
        assert_eq!(sent_body.get("thinking").cloned(), expected_thinking);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_switching_between_qwen_and_claude_isolates_signatures_and_retains_qwen_tool_thinking()
 {
    let _guard = LiveCatalogGuard::acquire().await;
    let seen: Seen = Arc::default();
    let p = provider(spawn_messages_mock(Arc::clone(&seen)).await);

    // 1. Turn 1 on claude-haiku-5-5 emits a model-scoped thoughtSignature (`agyc:anthropic:v1:claude-haiku-5-5:`).
    let haiku_resp = p
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/ocgo-claude-haiku-5-5:streamGenerateContent?alt=sse"
                .into(),
            body: Bytes::from(
                json!({
                    "contents": [{ "role": "user", "parts": [{ "text": "plan" }] }],
                    "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
                })
                .to_string(),
            ),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: Some("conv-switch".into()),
        })
        .await
        .unwrap();
    let haiku_sse = haiku_resp.stream.next_body().await;
    let haiku_sig = haiku_sse
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
        .find_map(|frame| {
            frame
                .pointer("/candidates/0/content/parts/0/thoughtSignature")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap();
    let _ = seen.lock().unwrap().pop().unwrap();

    // 2. Switch same session to qwen4-max on a `tool_result` turn carrying Haiku's thoughtSignature:
    //    - Foreign Haiku signature is dropped (not replayed to Qwen).
    //    - Qwen (`strict_thinking_tool_chain: false`) retains active `thinking` on the `tool_result` turn.
    let qwen_turn_body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "plan" }] },
            { "role": "model", "parts": [
                { "thought": true, "text": "Let me think.", "thoughtSignature": haiku_sig },
                { "text": "Calling tool" },
                { "functionCall": { "id": "call_1", "name": "lookup", "args": { "q": "rust" } } }
            ]},
            { "role": "user", "parts": [
                { "functionResponse": { "id": "call_1", "name": "lookup", "response": { "ok": true } } }
            ]}
        ],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    })
    .to_string();

    let qwen_resp = p
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/ocgo-qwen4-max:streamGenerateContent?alt=sse".into(),
            body: Bytes::from(qwen_turn_body.clone()),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: Some("conv-switch".into()),
        })
        .await
        .unwrap();
    let _ = qwen_resp.stream.next_body().await;
    let (_, _, sent_qwen) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(sent_qwen["model"], "qwen4-max");
    let qwen_assistant_blocks = sent_qwen["messages"][1]["content"].as_array().unwrap();
    assert!(
        !qwen_assistant_blocks
            .iter()
            .any(|b| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"))),
        "switching to qwen4-max must drop foreign claude-haiku-5-5 signature: {sent_qwen}"
    );
    assert_eq!(
        sent_qwen["thinking"]["type"], "enabled",
        "qwen4-max must retain enabled thinking on tool_result turn without thinking signature"
    );

    // 3. Switch back to claude-haiku-5-5 with the same Haiku signature:
    //    - Haiku signature replays cleanly on assistant turn.
    //    - Claude (`strict_thinking_tool_chain: true`) keeps thinking active because the replayed signature is present.
    let back_to_haiku = p
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/ocgo-claude-haiku-5-5:streamGenerateContent?alt=sse"
                .into(),
            body: Bytes::from(qwen_turn_body),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: Some("conv-switch".into()),
        })
        .await
        .unwrap();
    let _ = back_to_haiku.stream.next_body().await;
    let (_, _, sent_haiku) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(sent_haiku["model"], "claude-haiku-5-5");
    let haiku_assistant_blocks = sent_haiku["messages"][1]["content"].as_array().unwrap();
    assert_eq!(haiku_assistant_blocks[0]["type"], "thinking");
    assert_eq!(haiku_assistant_blocks[0]["signature"], "sig_sse_1");
    assert_eq!(sent_haiku["thinking"]["type"], "adaptive");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_go_messages_off_and_on_suffixes_map_to_disabled_or_enabled_thinking() {
    let _guard = LiveCatalogGuard::acquire().await;
    let seen: Seen = Arc::default();
    let p = provider(spawn_messages_mock(Arc::clone(&seen)).await);

    let with_high_cfg = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    })
    .to_string();
    let plain = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
    })
    .to_string();

    // `~eoff` on Messages models with `reasoning_toggle` emits `thinking: {"type":"disabled"}`
    // and no `output_config`, even when the inbound request carries `thinkingLevel: "HIGH"`.
    for (slug, expected_model) in [
        ("ocgo--claude-haiku-5-5~eoff", "claude-haiku-5-5"),
        ("ocgo--qwen4-max~eoff", "qwen4-max"),
        ("ocgo--qwen3.7-plus~eoff", "qwen3.7-plus"),
        ("ocgo--minimax-m3~eoff", "minimax-m3"),
    ] {
        let resp = p
            .forward_gemini(ForwardRequest {
                path_and_query: format!("/v1beta/models/{slug}:generateContent"),
                body: Bytes::from(with_high_cfg.clone()),
                content_type: Some("application/json".into()),
                api_key_override: None,
                conversation_id: Some("conv-toggle-off".into()),
            })
            .await
            .unwrap();
        assert_eq!(resp.status, 200, "{slug}");
        let _ = resp.stream.next_body().await;
        let (_, _, sent) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(sent["model"], expected_model, "{slug}");
        assert_eq!(
            sent["thinking"],
            json!({ "type": "disabled" }),
            "{slug}: {sent}"
        );
        assert!(sent.get("output_config").is_none(), "{slug}: {sent}");
    }

    // `~eon` on toggle-only / budget+toggle Messages models does not disable thinking.
    for (slug, expected_model) in [
        ("ocgo--minimax-m3~eon", "minimax-m3"),
        ("ocgo--qwen3.7-plus~eon", "qwen3.7-plus"),
    ] {
        let resp = p
            .forward_gemini(ForwardRequest {
                path_and_query: format!("/v1beta/models/{slug}:generateContent"),
                body: Bytes::from(plain.clone()),
                content_type: Some("application/json".into()),
                api_key_override: None,
                conversation_id: Some("conv-toggle-on-plain".into()),
            })
            .await
            .unwrap();
        assert_eq!(resp.status, 200, "{slug}");
        let _ = resp.stream.next_body().await;
        let (_, _, sent) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(sent["model"], expected_model, "{slug}");
        assert!(sent.get("thinking").is_none(), "{slug}: {sent}");
    }

    // `ocgo--qwen3.7-plus~eon` with inbound `thinkingLevel: "HIGH"` enables budget thinking.
    let resp = p
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/ocgo--qwen3.7-plus~eon:generateContent".into(),
            body: Bytes::from(with_high_cfg),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: Some("conv-toggle-on-budget".into()),
        })
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    let _ = resp.stream.next_body().await;
    let (_, _, sent) = seen.lock().unwrap().pop().unwrap();
    assert_eq!(sent["model"], "qwen3.7-plus");
    assert_eq!(sent["thinking"]["type"], "enabled");
    assert!(sent["thinking"]["budget_tokens"].as_u64().unwrap() >= 1024);
}
