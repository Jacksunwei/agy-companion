use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use companion_core::{
    CustomMaxTokensField, CustomReasoningRequestFormat, RoutingEffort, SecretString, WakeDetector,
};
use futures_util::StreamExt;
use http::header::{HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::{
    ForwardRequest, ProviderAdapter, ProviderError, spawn_instant_connect_fail_https_server,
};

#[derive(Clone, Default)]
struct RecordingObserver {
    events: Arc<Mutex<Vec<ObservedCallCost>>>,
}

impl RecordingObserver {
    fn snapshot(&self) -> Vec<ObservedCallCost> {
        self.events.lock().unwrap().clone()
    }
}

impl UsageCostObserver for RecordingObserver {
    fn on_call_usage(&self, observed: ObservedCallCost) {
        self.events.lock().unwrap().push(observed);
    }
}

#[derive(Clone)]
struct TestDialect {
    token: Option<String>,
    max_tokens_field: MaxTokensField,
    reasoning_format: ReasoningRequestFormat,
    roundtrip_reasoning: bool,
    extra_headers: Vec<(HeaderName, HeaderValue)>,
    inject_usage_include: bool,
    effort_override: Option<RoutingEffort>,
    observer: Option<Arc<dyn UsageCostObserver>>,
    not_found_hint: Option<&'static str>,
}

impl Default for TestDialect {
    fn default() -> Self {
        Self {
            token: Some("sk-test-token-123".to_string()),
            max_tokens_field: MaxTokensField::MaxTokens,
            reasoning_format: ReasoningRequestFormat::OpenRouterObject,
            roundtrip_reasoning: true,
            extra_headers: vec![(
                HeaderName::from_static("x-test-dialect"),
                HeaderValue::from_static("ok"),
            )],
            inject_usage_include: true,
            effort_override: None,
            observer: None,
            not_found_hint: None,
        }
    }
}

impl ChatCompletionDialect for TestDialect {
    fn provider_name(&self) -> &'static str {
        "testchat"
    }

    fn provider_display_name(&self) -> &'static str {
        "TestChat"
    }

    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-tc-"
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        if url_model == "invalid" {
            return Err(ProviderError::InvalidPath("invalid test model".to_string()));
        }
        Ok(ResolvedChatModel {
            upstream_model: format!("vendor/{url_model}"),
            canonical_model: format!("vendor/{url_model}"),
            effort_override: self.effort_override,
        })
    }

    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError> {
        match &self.token {
            Some(tok) => Ok(Some(SecretString::new(tok))),
            None => Err(ProviderError::NotAuthenticated("missing token".to_string())),
        }
    }

    fn extra_headers(&self) -> Vec<(HeaderName, HeaderValue)> {
        self.extra_headers.clone()
    }

    fn max_tokens_field(&self) -> MaxTokensField {
        self.max_tokens_field
    }

    fn reasoning_request_format(&self, _upstream_model: &str) -> ReasoningRequestFormat {
        self.reasoning_format
    }

    fn supports_reasoning_details_roundtrip(&self, _upstream_model: &str) -> bool {
        self.roundtrip_reasoning
    }

    fn customize_request_body(&self, body: &mut Map<String, Value>, _resolved: &ResolvedChatModel) {
        if self.inject_usage_include {
            body.insert("usage".to_string(), json!({ "include": true }));
        }
    }

    fn usage_cost_observer(&self) -> Option<Arc<dyn UsageCostObserver>> {
        self.observer.clone()
    }

    fn not_found_error_hint(&self) -> Option<&'static str> {
        self.not_found_hint
    }
}

fn resolved(model: &str, effort: Option<RoutingEffort>) -> ResolvedChatModel {
    ResolvedChatModel {
        upstream_model: model.to_string(),
        canonical_model: model.to_string(),
        effort_override: effort,
    }
}

#[test]
fn request_flushes_tool_messages_before_trailing_user_parts_and_normalizes_schema() {
    let dialect = TestDialect::default();
    let body = serde_json::to_vec(&json!({
        "systemInstruction": { "parts": [{ "text": "Be concise." }] },
        "contents": [
            { "role": "user", "parts": [{ "text": "Check weather" }] },
            {
                "role": "model",
                "parts": [
                    { "thought": true, "text": "internal thought should not leak as visible content" },
                    { "functionCall": { "name": "get_weather", "args": { "city": "NYC" } } }
                ]
            },
            {
                "role": "user",
                "parts": [
                    { "text": "And tell me what to wear." },
                    { "functionResponse": { "name": "get_weather", "response": { "temp": 72 } } }
                ]
            }
        ],
        "tools": [{
            "functionDeclarations": [{
                "name": "get_weather",
                "description": "Fetch weather",
                "parameters": {
                    "type": "OBJECT",
                    "propertyOrdering": ["city"],
                    "properties": {
                        "city": { "type": "STRING", "nullable": true, "format": "unsupported" }
                    },
                    "required": ["city"]
                }
            }]
        }],
        "toolConfig": {
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["get_weather"]
            }
        },
        "generationConfig": {
            "temperature": 0.4,
            "topP": 0.9,
            "maxOutputTokens": 1024,
            "stopSequences": ["END"],
            "responseSchema": {
                "type": "OBJECT",
                "properties": { "answer": { "type": "STRING" } }
            },
            "thinkingConfig": { "thinkingLevel": "HIGH" }
        }
    }))
    .unwrap();

    let out = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
        &body,
        true,
    )
    .unwrap();

    assert_eq!(out["model"], "anthropic/claude-sonnet-4.6");
    assert_eq!(out["stream"], true);
    assert_eq!(out["stream_options"]["include_usage"], true);
    assert_eq!(out["usage"]["include"], true);
    assert_eq!(out["max_tokens"], 1024);
    assert_eq!(out["reasoning"]["effort"], "high");
    assert_eq!(out["reasoning"]["exclude"], false);
    assert_eq!(out["response_format"]["type"], "json_schema");
    assert_eq!(out["response_format"]["json_schema"]["strict"], false);
    assert_eq!(
        out["response_format"]["json_schema"]["schema"]["type"],
        "object"
    );

    let messages = out["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], "Be concise.");
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[2]["role"], "assistant");
    assert!(messages[2]["content"].is_null());
    let call_id = messages[2]["tool_calls"][0]["id"].as_str().unwrap();
    // Ordering invariant: `role: "tool"` MUST precede trailing `role: "user"` text.
    assert_eq!(messages[3]["role"], "tool");
    assert_eq!(messages[3]["tool_call_id"], call_id);
    assert_eq!(messages[4]["role"], "user");
    assert_eq!(messages[4]["content"], "And tell me what to wear.");

    // Schema normalization & single-function tool_choice.
    let city_schema = &out["tools"][0]["function"]["parameters"]["properties"]["city"];
    assert_eq!(city_schema["type"], json!(["string", "null"]));
    assert!(city_schema.get("nullable").is_none());
    assert!(city_schema.get("format").is_none());
    assert_eq!(
        out["tool_choice"],
        json!({ "type": "function", "function": { "name": "get_weather" } })
    );
}

#[test]
fn request_handles_images_rejects_file_data_and_supports_reasoning_formats() {
    let mut dialect = TestDialect {
        max_tokens_field: MaxTokensField::MaxCompletionTokens,
        reasoning_format: ReasoningRequestFormat::OpenAiEffort,
        ..TestDialect::default()
    };

    let image_req = serde_json::to_vec(&json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "text": "describe" },
                { "inlineData": { "mimeType": "image/png", "data": "iVBORw0KGgo=" } }
            ]
        }],
        "generationConfig": {
            "maxOutputTokens": 512,
            "responseMimeType": "application/json",
            "thinkingConfig": { "thinkingBudget": 4096 }
        }
    }))
    .unwrap();

    let out = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("openai/o3", None),
        &image_req,
        false,
    )
    .unwrap();
    assert_eq!(out["max_completion_tokens"], 512);
    assert_eq!(out["reasoning_effort"], "medium");
    assert_eq!(out["response_format"], json!({ "type": "json_object" }));
    assert!(out.get("stream_options").is_none());
    let content = out["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image_url");
    assert_eq!(
        content[1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0KGgo="
    );

    // Slug effort override takes precedence in OpenRouterObject mode.
    dialect.reasoning_format = ReasoningRequestFormat::OpenRouterObject;
    let out_override = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("anthropic/claude-opus-4.6", Some(RoutingEffort::XHigh)),
        &image_req,
        false,
    )
    .unwrap();
    assert_eq!(out_override["reasoning"]["effort"], "xhigh");

    // OpenAiEffort maps Off (omit), On (thinkingConfig fallback), Minimal/XHigh/Max verbatim.
    dialect.reasoning_format = ReasoningRequestFormat::OpenAiEffort;
    let out_oai_off = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("openai/o3", Some(RoutingEffort::Off)),
        &image_req,
        false,
    )
    .unwrap();
    assert!(out_oai_off.get("reasoning_effort").is_none());
    let out_oai_on = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("openai/o3", Some(RoutingEffort::On)),
        &image_req,
        false,
    )
    .unwrap();
    assert_eq!(out_oai_on["reasoning_effort"], "medium");
    let out_oai_min = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("openai/o3", Some(RoutingEffort::Minimal)),
        &image_req,
        false,
    )
    .unwrap();
    assert_eq!(out_oai_min["reasoning_effort"], "minimal");
    let out_oai_xhigh = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("openai/o3", Some(RoutingEffort::XHigh)),
        &image_req,
        false,
    )
    .unwrap();
    assert_eq!(out_oai_xhigh["reasoning_effort"], "xhigh");
    let out_oai_max = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("openai/o3", Some(RoutingEffort::Max)),
        &image_req,
        false,
    )
    .unwrap();
    assert_eq!(out_oai_max["reasoning_effort"], "max");
    dialect.reasoning_format = ReasoningRequestFormat::OpenRouterObject;

    // Disabled thinking (`thinkingBudget: 0` or `thinkingLevel: "NONE"`) omits `reasoning`
    // because mandatory-reasoning OpenRouter endpoints reject `effort: "none"` with HTTP 400.
    let disabled_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingBudget": 0 } }
    }))
    .unwrap();
    let out_disabled = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("meta/muse-ember-1.1:free", None),
        &disabled_req,
        false,
    )
    .unwrap();
    assert!(out_disabled.get("reasoning").is_none());

    let disabled_level_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "NONE" } }
    }))
    .unwrap();
    let out_disabled_level = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("meta/muse-ember-1.1:free", None),
        &disabled_level_req,
        false,
    )
    .unwrap();
    assert!(out_disabled_level.get("reasoning").is_none());

    // Dynamic thinking (`thinkingBudget: -1`) MUST NOT disable reasoning.
    let dynamic_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingBudget": -1 } }
    }))
    .unwrap();
    let out_dynamic = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
        &dynamic_req,
        false,
    )
    .unwrap();
    assert!(out_dynamic.get("reasoning").is_none());

    // Reject fileData and unsupported MIME types fail-closed.
    let bad_file = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "fileData": { "fileUri": "gs://x" } }] }]
    }))
    .unwrap();
    assert!(matches!(
        translate_gemini_to_chat_completions_request(
            &dialect,
            &resolved("a/b", None),
            &bad_file,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));

    let bad_mime = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "inlineData": { "mimeType": "application/pdf", "data": "AA==" } }] }]
    }))
    .unwrap();
    assert!(matches!(
        translate_gemini_to_chat_completions_request(
            &dialect,
            &resolved("a/b", None),
            &bad_mime,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));
}

#[test]
fn reasoning_details_codec_merges_polymorphically_and_ignores_foreign_signatures() {
    let mut acc = ReasoningDetailsAccumulator::new();
    let v1 = acc.push_details(&[
        json!({ "type": "reasoning.summary", "index": 0, "id": "rs_1", "summary": "Step 1. " }),
        json!({ "type": "reasoning.text", "index": 1, "id": "rt_1", "text": "Thinking ", "format": "anthropic-claude-v1" }),
        json!({ "type": "reasoning.encrypted", "index": 2, "id": "re_1", "data": "cipherA==", "vendor_ext": 42 }),
    ]);
    assert_eq!(v1, vec!["Step 1. ", "Thinking "]);

    let v2 = acc.push_details(&[
        json!({ "type": "reasoning.summary", "index": 0, "id": "rs_1", "summary": "Step 2." }),
        json!({ "type": "reasoning.text", "index": 1, "id": "rt_1", "text": "hard.", "signature": "sig_abc" }),
    ]);
    assert_eq!(v2, vec!["Step 2.", "hard."]);

    let sig = acc.encode_signature(CHAT_THOUGHT_SIGNATURE_PREFIX).unwrap();
    // Standard base64 only (passes Go protojson bytes decoder).
    assert!(
        sig.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    );

    let decoded = decode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, &sig).unwrap();
    assert_eq!(decoded.len(), 3);
    assert_eq!(decoded[0]["summary"], "Step 1. Step 2.");
    assert_eq!(decoded[1]["text"], "Thinking hard.");
    assert_eq!(decoded[1]["signature"], "sig_abc");
    assert_eq!(decoded[2]["data"], "cipherA==");
    assert_eq!(decoded[2]["vendor_ext"], 42);

    // Empty prefix rejected cleanly.
    assert!(decode_reasoning_details_signature("", &sig).is_none());

    // Foreign signatures are ignored cleanly.
    assert!(
        decode_reasoning_details_signature(
            CHAT_THOUGHT_SIGNATURE_PREFIX,
            "YWd5Yzpjb2RleDp2MTp7fQ=="
        )
        .is_none()
    );
    assert!(
        decode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, "not-valid").is_none()
    );

    // Large signature (> 512 KiB) and > 128 detail items round-trip cleanly.
    let large_items: Vec<Value> = (0..150)
        .map(|i| {
            json!({
                "type": "reasoning.encrypted",
                "index": i,
                "id": format!("re_{i}"),
                "data": "B".repeat(4096),
            })
        })
        .collect();
    let large_sig =
        encode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, &large_items).unwrap();
    assert!(large_sig.len() > 512 * 1024);
    let large_decoded =
        decode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, &large_sig).unwrap();
    assert_eq!(large_decoded.len(), 150);
    assert_eq!(large_decoded[149]["id"], "re_149");

    // Replay into outbound request deduplicates & ignores foreign signatures.
    let dialect = TestDialect::default();
    let req_body = serde_json::to_vec(&json!({
        "contents": [
            {
                "role": "model",
                "parts": [
                    { "thought": true, "text": "Step 1.", "thoughtSignature": sig },
                    { "text": "Final answer", "thoughtSignature": "YWd5Yzpjb2RleDp2MTp7fQ==" }
                ]
            },
            { "role": "user", "parts": [{ "text": "follow-up" }] }
        ]
    }))
    .unwrap();
    let translated = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("anthropic/claude-opus-4.6", None),
        &req_body,
        false,
    )
    .unwrap();
    let replayed = translated["messages"][0]["reasoning_details"]
        .as_array()
        .unwrap();
    assert_eq!(replayed.len(), 3);
    assert_eq!(replayed[2]["vendor_ext"], 42);
    assert_eq!(translated["messages"][0]["content"], "Final answer");

    // Large (> 512 KiB, > 128 items) signature also replays cleanly without truncation.
    let large_req_body = serde_json::to_vec(&json!({
        "contents": [
            {
                "role": "model",
                "parts": [
                    { "thought": true, "text": "", "thoughtSignature": large_sig },
                    { "text": "Large answer" }
                ]
            },
            { "role": "user", "parts": [{ "text": "next" }] }
        ]
    }))
    .unwrap();
    let large_translated = translate_gemini_to_chat_completions_request(
        &dialect,
        &resolved("anthropic/claude-opus-4.6", None),
        &large_req_body,
        false,
    )
    .unwrap();
    let large_replayed = large_translated["messages"][0]["reasoning_details"]
        .as_array()
        .unwrap();
    assert_eq!(large_replayed.len(), 150);
    assert_eq!(large_replayed[149]["id"], "re_149");
}

#[test]
fn sse_translator_handles_keepalives_post_finish_usage_and_byok_cost_once() {
    let observer = Arc::new(RecordingObserver::default());
    let dialect = TestDialect {
        observer: Some(observer.clone()),
        ..TestDialect::default()
    };
    let mut tx = ChatCompletionSseTranslator::from_dialect(
        &dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
    );

    let sse = concat!(
        ": OPENROUTER PROCESSING\n\n",
        "data: {\"id\":\"gen-12345\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"dup\",\"reasoning_details\":[{\"type\":\"reasoning.text\",\"index\":0,\"text\":\"plan\"}]}}]}\n\n",
        "data: {\"id\":\"gen-12345\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        "data: {\"id\":\"gen-12345\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"gen-12345\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":25,\"total_tokens\":125,\"prompt_tokens_details\":{\"cached_tokens\":40,\"cache_write_tokens\":10},\"completion_tokens_details\":{\"reasoning_tokens\":15},\"cost\":0.0005,\"cost_details\":{\"upstream_inference_cost\":0.0042},\"is_byok\":true}}\n\n",
        "data: [DONE]\n\n"
    );

    let mut chunks = tx.push_chunk(sse.as_bytes()).unwrap();
    chunks.extend(tx.finish().unwrap());

    // Expected chunks: thought("plan"), thoughtSignature, text("Hello"), finish("STOP"), usageMetadata.
    assert_eq!(chunks.len(), 5);
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["thought"],
        true
    );
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["text"],
        "plan"
    );
    assert!(chunks[1]["candidates"][0]["content"]["parts"][0]["thoughtSignature"].is_string());
    assert_eq!(
        chunks[2]["candidates"][0]["content"]["parts"][0]["text"],
        "Hello"
    );
    assert_eq!(chunks[3]["candidates"][0]["finishReason"], "STOP");
    assert!(chunks[3].get("usageMetadata").is_none());
    // Trailing usage chunk must NOT duplicate finishReason.
    assert!(chunks[4].get("candidates").is_none());
    assert_eq!(chunks[4]["usageMetadata"]["promptTokenCount"], 100);
    assert_eq!(chunks[4]["usageMetadata"]["cachedContentTokenCount"], 40);
    // OpenAI `completion_tokens` (25) already includes `reasoning_tokens` (15); previous
    // assertion of `25` double-counted reasoning tokens against `thoughtsTokenCount`.
    assert_eq!(chunks[4]["usageMetadata"]["candidatesTokenCount"], 10);
    assert_eq!(chunks[4]["usageMetadata"]["thoughtsTokenCount"], 15);
    assert_eq!(chunks[4]["usageMetadata"]["totalTokenCount"], 125);
    for c in &chunks {
        assert_eq!(c["responseId"], "gen-12345");
    }

    let observed = observer.snapshot();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].response_id.as_deref(), Some("gen-12345"));
    assert_eq!(observed[0].cache_write_tokens, 10);
    assert_eq!(observed[0].cost_usd, Some(0.0005));
    assert_eq!(observed[0].upstream_inference_cost_usd, Some(0.0042));
    assert!(observed[0].is_byok);
}

#[test]
fn sse_translator_handles_tool_calls_empty_vs_malformed_and_encrypted_sig_on_call() {
    let dialect = TestDialect::default();
    let mut tx =
        ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("openai/gpt-5.4", None));

    // Encrypted reasoning only + 0-arg tool call (`arguments: ""` -> `{}`).
    let sse = concat!(
        "data: {\"id\":\"gen-tool\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_details\":[{\"type\":\"reasoning.encrypted\",\"index\":0,\"data\":\"enc_blob\"}]}}]}\n\n",
        "data: {\"id\":\"gen-tool\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_0\",\"type\":\"function\",\"function\":{\"name\":\"ping\",\"arguments\":\"\"}}]}}]}\n\n",
        "data: {\"id\":\"gen-tool\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let mut chunks = tx.push_chunk(sse.as_bytes()).unwrap();
    chunks.extend(tx.finish().unwrap());
    assert_eq!(chunks.len(), 1);
    let part = &chunks[0]["candidates"][0]["content"]["parts"][0];
    assert_eq!(part["functionCall"]["id"], "call_0");
    assert_eq!(part["functionCall"]["name"], "ping");
    assert_eq!(part["functionCall"]["args"], json!({}));
    assert!(part["thoughtSignature"].is_string());
    assert_eq!(chunks[0]["candidates"][0]["finishReason"], "STOP");

    // Malformed JSON tool arguments fail closed.
    let mut bad_tx =
        ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("openai/gpt-5.4", None));
    let bad_sse = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"f\",\"arguments\":\"{bad\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n"
    );
    assert!(matches!(
        bad_tx.push_chunk(bad_sse.as_bytes()),
        Err(ProviderError::Upstream(_))
    ));

    // Non-object JSON tool arguments fail closed.
    let mut arr_tx =
        ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("openai/gpt-5.4", None));
    let arr_sse = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"f\",\"arguments\":\"[1,2]\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n"
    );
    assert!(matches!(
        arr_tx.push_chunk(arr_sse.as_bytes()),
        Err(ProviderError::Upstream(_))
    ));
}

#[test]
fn sse_translator_aborts_on_eof_or_done_before_finish_or_midstream_error() {
    let dialect = TestDialect::default();

    // 1. Mid-stream EOF before finish_reason.
    let mut tx1 = ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("a/b", None));
    tx1.push_chunk(b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n")
        .unwrap();
    assert!(matches!(tx1.finish(), Err(ProviderError::Upstream(_))));

    // 2. Bare [DONE] before finish_reason.
    let mut tx2 = ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("a/b", None));
    tx2.push_chunk(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
    )
    .unwrap();
    assert!(matches!(tx2.finish(), Err(ProviderError::Upstream(_))));

    // 3. finish_reason == "error".
    let mut tx3 = ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("a/b", None));
    assert!(matches!(
        tx3.push_chunk(
            b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"error\"}]}\n\n"
        ),
        Err(ProviderError::Upstream(_))
    ));

    // 4. Mid-stream HTTP 200 JSON error (integer code + secret message/metadata stripped).
    let mut tx4 = ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("a/b", None));
    let err = tx4
        .push_chunk(
            b"data: {\"error\":{\"code\":502,\"message\":\"SECRET_PROMPT_LEAK\",\"metadata\":{\"raw\":\"SECRET_META\"}}}\n\n",
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(!msg.contains("SECRET_PROMPT_LEAK"));
    assert!(!msg.contains("SECRET_META"));
}

#[test]
fn error_sanitization_handles_integer_and_string_codes_and_strips_message_metadata() {
    // OpenRouter 402 integer code.
    let (status, json) = sanitize_chat_completion_error_json(
        "OpenRouter",
        402,
        br#"{"error":{"code":402,"message":"Insufficient credits for user@example.com","metadata":{"raw":"sk-or-secret"}}}"#,
    );
    assert_eq!(status, 402);
    assert_eq!(json["error"]["status"], "RESOURCE_EXHAUSTED");
    assert_eq!(
        json["error"]["message"],
        "OpenRouter account has insufficient credits"
    );
    let dumped = json.to_string();
    assert!(!dumped.contains("user@example.com"));
    assert!(!dumped.contains("sk-or-secret"));

    // HTTP 200 with embedded integer code 502.
    let (status_502, json_502) = sanitize_chat_completion_error_json(
        "OpenRouter",
        200,
        br#"{"error":{"code":502,"message":"provider raw crash","metadata":{"provider":"x"}}}"#,
    );
    assert_eq!(status_502, 503);
    assert_eq!(json_502["error"]["status"], "UNAVAILABLE");
    assert!(!json_502.to_string().contains("provider raw crash"));

    // String error code mapping.
    let (status_ctx, json_ctx) = sanitize_chat_completion_error_json(
        "OpenRouter",
        400,
        br#"{"error":{"code":"context_length_exceeded","message":"too many tokens"}}"#,
    );
    assert_eq!(status_ctx, 400);
    assert_eq!(json_ctx["error"]["status"], "INVALID_ARGUMENT");
    assert!(
        json_ctx["error"]["message"]
            .as_str()
            .unwrap()
            .contains("context limit")
    );
}

#[test]
fn error_sanitization_with_hint_augments_404_and_model_not_found_only() {
    let hint = "Zero Data Retention is enabled — this model may have no eligible ZDR endpoint for your account";

    // HTTP 404 receives hint.
    let (status_404, json_404) = sanitize_chat_completion_error_json_with_hint(
        "OpenRouter",
        404,
        br#"{"error":{"code":404,"message":"No endpoints found matching your data policy"}}"#,
        Some(hint),
    );
    assert_eq!(status_404, 404);
    assert_eq!(
        json_404["error"]["message"],
        format!("OpenRouter endpoint or model not found ({hint})")
    );
    assert!(!json_404.to_string().contains("No endpoints found"));

    // String `model_not_found` code also maps to 404 and receives hint.
    let (status_mnf, json_mnf) = sanitize_chat_completion_error_json_with_hint(
        "OpenRouter",
        400,
        br#"{"error":{"code":"model_not_found","message":"raw secret"}}"#,
        Some(hint),
    );
    assert_eq!(status_mnf, 404);
    assert_eq!(
        json_mnf["error"]["message"],
        format!("Requested OpenRouter model is not available ({hint})")
    );

    // Non-404 status ignores hint.
    let (status_402, json_402) = sanitize_chat_completion_error_json_with_hint(
        "OpenRouter",
        402,
        br#"{"error":{"code":402}}"#,
        Some(hint),
    );
    assert_eq!(status_402, 402);
    assert_eq!(
        json_402["error"]["message"],
        "OpenRouter account has insufficient credits"
    );

    // Unary HTTP 200 embedded 404 passes dialect.not_found_error_hint() through.
    let dialect = TestDialect {
        not_found_hint: Some(hint),
        ..TestDialect::default()
    };
    let (u_status, u_json) = translate_chat_completion_unary_response(
        &dialect,
        &resolved("qwen/qwen4-max", None),
        br#"{"error":{"code":404,"message":"raw upstream policy detail"}}"#,
    )
    .unwrap();
    assert_eq!(u_status, 404);
    assert_eq!(
        u_json["error"]["message"],
        format!("TestChat endpoint or model not found ({hint})")
    );
    assert!(!u_json.to_string().contains("raw upstream policy detail"));
}

#[test]
fn unary_response_translation_synthesizes_response_id_and_invokes_observer() {
    let observer = Arc::new(RecordingObserver::default());
    let dialect = TestDialect {
        observer: Some(observer.clone()),
        ..TestDialect::default()
    };

    let body = serde_json::to_vec(&json!({
        "choices": [{
            "index": 0,
            "finish_reason": "stop",
            "message": {
                "role": "assistant",
                "content": "42",
                "reasoning_details": [
                    { "type": "reasoning.summary", "summary": "Computed." },
                    { "type": "reasoning.encrypted", "data": "xyz" }
                ]
            }
        }],
        "usage": {
            "prompt_tokens": 12,
            "completion_tokens": 3,
            "cost": 0.0012
        }
    }))
    .unwrap();

    let (status, out) = translate_chat_completion_unary_response(
        &dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
        &body,
    )
    .unwrap();
    assert_eq!(status, 200);
    let resp_id = out["responseId"].as_str().unwrap();
    assert!(resp_id.starts_with("agyc-tc-"));
    let parts = out["candidates"][0]["content"]["parts"].as_array().unwrap();
    assert_eq!(parts[0]["thought"], true);
    assert_eq!(parts[0]["text"], "Computed.");
    assert!(parts[0]["thoughtSignature"].is_string());
    assert_eq!(parts[1]["text"], "42");
    assert_eq!(out["usageMetadata"]["totalTokenCount"], 15);

    let events = observer.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].response_id.as_deref(), Some(resp_id));
    assert_eq!(events[0].cost_usd, Some(0.0012));
    assert!(!events[0].is_byok);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_forwards_sse_unary_errors_retry_after_and_ignores_api_key_override() {
    type SeenHeaderPair = (Option<String>, Option<String>);
    let seen_headers: Arc<Mutex<Vec<SeenHeaderPair>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_headers.clone();

    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, body: Bytes| {
            let seen = seen_clone.clone();
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let custom = headers
                    .get("x-test-dialect")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                seen.lock().unwrap().push((auth, custom));

                let req: Value = serde_json::from_slice(&body).unwrap();
                let model = req["model"].as_str().unwrap_or("");
                if model.ends_with("rate-limit") {
                    return Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header(header::RETRY_AFTER, "7")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"error":{"code":429,"message":"raw"}}"#))
                        .unwrap();
                }
                if req["stream"].as_bool() == Some(true) {
                    let sse = concat!(
                        ": keep-alive\n\n",
                        "data: {\"id\":\"gen-wire\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\n",
                        "data: {\"id\":\"gen-wire\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: {\"id\":\"gen-wire\",\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"cost\":0.0001}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        sse,
                    )
                        .into_response()
                } else {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"id":"gen-unary","choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"pong"}}],"usage":{"prompt_tokens":4,"completion_tokens":1}}"#,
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

    let observer = Arc::new(RecordingObserver::default());
    let dialect = TestDialect {
        observer: Some(observer.clone()),
        ..TestDialect::default()
    };
    let adapter = ChatCompletionAdapter::new(
        &format!("http://{addr}/v1"),
        dialect,
        Duration::from_secs(10),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();

    // 1. Streaming call with decoy `api_key_override` that MUST be ignored.
    let resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/demo:streamGenerateContent?alt=sse".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: Some("AIzaShouldNeverBeSentToChatUpstream".into()),
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.content_type.as_deref(), Some("text/event-stream"));
    let mut stream = resp.stream;
    let mut wire = Vec::new();
    while let Some(item) = stream.next().await {
        wire.extend_from_slice(&item.unwrap());
    }
    let wire_str = String::from_utf8(wire).unwrap();
    assert!(wire_str.contains("\"text\":\"ok\""));
    assert!(wire_str.contains("\"promptTokenCount\":5"));

    // 2. Unary call.
    let unary = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/demo:generateContent".into(),
            body: Bytes::from_static(
                br#"{"contents":[{"role":"user","parts":[{"text":"ping"}]}]}"#,
            ),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(unary.status, 200);
    let mut u_bytes = Vec::new();
    let mut u_stream = unary.stream;
    while let Some(item) = u_stream.next().await {
        u_bytes.extend_from_slice(&item.unwrap());
    }
    let u_json: Value = serde_json::from_slice(&u_bytes).unwrap();
    assert_eq!(
        u_json["candidates"][0]["content"]["parts"][0]["text"],
        "pong"
    );

    // 3. 429 + Retry-After -> attaches google.rpc.RetryInfo.
    let rl = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/rate-limit:generateContent".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(rl.status, 429);
    assert_eq!(rl.retry_after.as_deref(), Some("7"));
    let mut rl_bytes = Vec::new();
    let mut rl_stream = rl.stream;
    while let Some(item) = rl_stream.next().await {
        rl_bytes.extend_from_slice(&item.unwrap());
    }
    let rl_json: Value = serde_json::from_slice(&rl_bytes).unwrap();
    assert_eq!(
        rl_json["error"]["details"][0]["@type"],
        "type.googleapis.com/google.rpc.RetryInfo"
    );
    assert_eq!(rl_json["error"]["details"][0]["retryDelay"], "7s");

    // Verify Bearer header came strictly from dialect, never `api_key_override`.
    let recorded = seen_headers.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    for (auth, custom) in recorded.iter() {
        assert_eq!(auth.as_deref(), Some("Bearer sk-test-token-123"));
        assert_eq!(custom.as_deref(), Some("ok"));
    }
    assert_eq!(observer.snapshot().len(), 2);
}

#[tokio::test]
async fn adapter_enforces_s3_and_retries_precommit_connect_once() {
    for bad_url in [
        "http://example.com/v1",
        "http://[::1]:8080/v1",
        "https://user:pass@example.com/v1",
    ] {
        assert!(
            matches!(
                ChatCompletionAdapter::new(
                    bad_url,
                    TestDialect::default(),
                    Duration::from_secs(5),
                    Arc::new(WakeDetector::new()),
                ),
                Err(ProviderError::InvalidConfig(_))
            ),
            "expected InvalidConfig for {bad_url}"
        );
    }

    let (url, accepted, handle) = spawn_instant_connect_fail_https_server().await;
    let adapter = ChatCompletionAdapter::new(
        &url,
        TestDialect::default(),
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap()
    .with_connect_retry_delay(Duration::from_millis(5));

    let err = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/demo:generateContent".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Upstream(_)));
    assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 2);
    handle.abort();
}

#[test]
fn reasoning_details_many_small_deltas_and_large_payloads_roundtrip_cleanly() {
    let mut acc = ReasoningDetailsAccumulator::new();
    for _ in 0..5_000 {
        let visible = acc.push_details(&[json!({
            "type": "reasoning.text",
            "index": 0,
            "id": "rt_many",
            "format": "anthropic-claude-v1",
            "text": "abcd"
        })]);
        assert_eq!(visible, vec!["abcd"]);
    }
    acc.push_details(&[json!({
        "type": "reasoning.text",
        "index": 0,
        "id": "rt_many",
        "signature": "sig_final_anthropic_crypto"
    })]);

    let sig = acc
        .encode_signature(CHAT_THOUGHT_SIGNATURE_PREFIX)
        .expect("5,000 small deltas (20 KB) must encode cleanly");
    let decoded = decode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, &sig).unwrap();
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0]["text"].as_str().unwrap().len(), 20_000);
    assert_eq!(decoded[0]["signature"], "sig_final_anthropic_crypto");

    // > 380 KiB raw / > 512 KiB base64 and > 128 distinct items accumulate and round-trip cleanly.
    let mut large_acc = ReasoningDetailsAccumulator::new();
    let big_chunk = "x".repeat(40 * 1024);
    for _ in 0..15 {
        let visible = large_acc.push_details(&[json!({
            "type": "reasoning.text",
            "index": 0,
            "id": "rt_big",
            "text": big_chunk
        })]);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].len(), 40 * 1024);
    }
    for i in 1..=140 {
        let visible = large_acc.push_details(&[json!({
            "type": "reasoning.summary",
            "index": i,
            "id": format!("rs_{i}"),
            "summary": format!("step {i}")
        })]);
        assert_eq!(visible, vec![format!("step {i}")]);
    }
    assert_eq!(large_acc.to_values().len(), 141);
    let large_sig = large_acc
        .encode_signature(CHAT_THOUGHT_SIGNATURE_PREFIX)
        .expect("> 380 KiB / > 512 KiB / > 128 items must encode cleanly");
    assert!(large_sig.len() > 512 * 1024);
    let large_decoded =
        decode_reasoning_details_signature(CHAT_THOUGHT_SIGNATURE_PREFIX, &large_sig).unwrap();
    assert_eq!(large_decoded.len(), 141);
    assert_eq!(
        large_decoded[0]["text"].as_str().unwrap().len(),
        15 * 40 * 1024
    );
    assert_eq!(large_decoded[140]["summary"], "step 140");
}

#[test]
fn reasoning_details_merge_overwrites_initial_null_metadata_fields() {
    let mut acc = ReasoningDetailsAccumulator::new();
    acc.push_details(&[json!({
        "type": "reasoning.text",
        "index": 0,
        "id": "rt_null",
        "format": null,
        "vendor_ext": null,
        "text": "part1 "
    })]);
    acc.push_details(&[json!({
        "type": "reasoning.text",
        "index": 0,
        "id": "rt_null",
        "format": "anthropic-claude-v1",
        "vendor_ext": { "k": "v" },
        "text": "part2"
    })]);

    let values = acc.to_values();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["text"], "part1 part2");
    assert_eq!(values[0]["format"], "anthropic-claude-v1");
    assert_eq!(values[0]["vendor_ext"], json!({ "k": "v" }));
}

#[test]
fn sse_translator_observer_uses_final_usage_and_skips_aborted_streams() {
    // 1. Intermediate usage chunk followed by final choices: [] usage chunk with cost ->
    // observer fires ONCE on completion with the FINAL usage & cost.
    let observer = Arc::new(RecordingObserver::default());
    let dialect = TestDialect {
        observer: Some(observer.clone()),
        ..TestDialect::default()
    };
    let mut tx = ChatCompletionSseTranslator::from_dialect(
        &dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
    );
    let sse = concat!(
        "data: {\"id\":\"gen-final\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
        "data: {\"id\":\"gen-final\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"gen-final\",\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":25,\"total_tokens\":35,\"cost\":0.0042}}\n\n",
        "data: [DONE]\n\n"
    );
    tx.push_chunk(sse.as_bytes()).unwrap();
    tx.finish().unwrap();

    let observed = observer.snapshot();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].completion_tokens, 25);
    assert_eq!(observed[0].cost_usd, Some(0.0042));

    // 2. Mid-stream EOF after an intermediate usage chunk -> observer MUST NOT fire.
    let abort_observer = Arc::new(RecordingObserver::default());
    let abort_dialect = TestDialect {
        observer: Some(abort_observer.clone()),
        ..TestDialect::default()
    };
    let mut abort_tx = ChatCompletionSseTranslator::from_dialect(
        &abort_dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
    );
    abort_tx
        .push_chunk(
            b"data: {\"id\":\"gen-abort\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"cost\":0.001}}\n\n",
        )
        .unwrap();
    assert!(matches!(abort_tx.finish(), Err(ProviderError::Upstream(_))));
    assert!(abort_observer.snapshot().is_empty());

    // 3. Mid-stream HTTP 200 JSON error after a usage chunk -> observer MUST NOT fire.
    let err_observer = Arc::new(RecordingObserver::default());
    let err_dialect = TestDialect {
        observer: Some(err_observer.clone()),
        ..TestDialect::default()
    };
    let mut err_tx = ChatCompletionSseTranslator::from_dialect(
        &err_dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
    );
    err_tx
        .push_chunk(
            b"data: {\"id\":\"gen-err\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"cost\":0.001}}\n\n",
        )
        .unwrap();
    assert!(matches!(
        err_tx.push_chunk(b"data: {\"error\":{\"code\":502,\"message\":\"boom\"}}\n\n"),
        Err(ProviderError::Upstream(_))
    ));
    assert!(err_observer.snapshot().is_empty());
}

#[test]
fn sse_translator_rejects_oversized_tool_call_name_and_id() {
    let dialect = TestDialect::default();

    // Oversized tool call id (> 256 bytes) fails closed.
    let mut id_tx =
        ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("openai/gpt-5.4", None));
    let long_id = "c".repeat(300);
    let id_sse = format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"{long_id}\",\"function\":{{\"name\":\"f\",\"arguments\":\"\"}}}}]}}}}]}}\n\n"
    );
    assert!(matches!(
        id_tx.push_chunk(id_sse.as_bytes()),
        Err(ProviderError::Upstream(_))
    ));

    // Oversized incremental tool call name (> 1024 bytes) fails closed.
    let mut name_tx =
        ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("openai/gpt-5.4", None));
    let chunk_name = "n".repeat(400);
    let mut overflowed = false;
    for i in 0..4 {
        let piece = format!("{chunk_name}{i}");
        let name_sse = format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"function\":{{\"name\":\"{piece}\"}}}}]}}}}]}}\n\n"
        );
        if matches!(
            name_tx.push_chunk(name_sse.as_bytes()),
            Err(ProviderError::Upstream(_))
        ) {
            overflowed = true;
            break;
        }
    }
    assert!(
        overflowed,
        "expected oversized tool call name to fail closed"
    );
}

#[test]
fn sse_translator_repairs_stringified_nested_tool_args_against_declared_schemas() {
    let dialect = TestDialect::default();
    let request = json!({
        "tools": [{ "type": "function", "function": {
            "name": "call_mcp_tool",
            "parameters": { "type": "object", "properties": {
                "ServerName": { "type": "string" },
                "Arguments": {}
            }}
        }}]
    });
    let schemas = Arc::new(crate::tool_args::ToolSchemas::from_upstream_request(
        &request,
    ));
    let mut tx =
        ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("deepseek/v4", None))
            .with_tool_schemas(schemas);
    let sse = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"call_mcp_tool\",\"arguments\":\"{\\\"ServerName\\\":\\\"{\\\\\\\"x\\\\\\\":1}\\\",\\\"Arguments\\\":\\\"{\\\\\\\"user\\\\\\\":1}\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let mut chunks = tx.push_chunk(sse.as_bytes()).unwrap();
    chunks.extend(tx.finish().unwrap());
    let args = &chunks[0]["candidates"][0]["content"]["parts"][0]["functionCall"]["args"];
    // Untyped raw-JSON parameter is unwrapped; string-typed parameter stays a string.
    assert_eq!(args["Arguments"], json!({ "user": 1 }));
    assert_eq!(args["ServerName"], json!("{\"x\":1}"));
}

struct EchoDialect;

impl ChatCompletionDialect for EchoDialect {
    fn provider_name(&self) -> &'static str {
        "echo"
    }

    fn provider_display_name(&self) -> &'static str {
        "Echo"
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        Ok(resolved(url_model, None))
    }

    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError> {
        Ok(None)
    }

    fn customize_request_from_gemini(
        &self,
        body: &mut Map<String, Value>,
        _resolved: &ResolvedChatModel,
        gemini_root: &Map<String, Value>,
    ) {
        if gemini_root.contains_key("generationConfig") {
            body.insert("reasoning_effort".to_string(), json!("max"));
        }
    }

    fn reasoning_text_echo_field(&self, upstream_model: &str) -> Option<&'static str> {
        (upstream_model == "thinker").then_some("reasoning_content")
    }
}

#[test]
fn request_echoes_thought_text_and_applies_gemini_aware_customization_per_dialect() {
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "q" }] },
            { "role": "model", "parts": [
                { "text": "let me look", "thought": true },
                { "functionCall": { "name": "f", "args": {} } }
            ]},
            { "role": "user", "parts": [{ "functionResponse": { "name": "f", "response": { "ok": true } } }] }
        ],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    });
    let bytes = serde_json::to_vec(&body).unwrap();

    let out = translate_gemini_to_chat_completions_request(
        &EchoDialect,
        &resolved("thinker", None),
        &bytes,
        false,
    )
    .unwrap();
    assert_eq!(out["messages"][1]["role"], "assistant");
    assert_eq!(out["messages"][1]["reasoning_content"], "let me look");
    assert!(out["messages"][1]["content"].is_null());
    assert_eq!(out["reasoning_effort"], "max");

    // Models without an echo field never resend thought text.
    let plain = translate_gemini_to_chat_completions_request(
        &EchoDialect,
        &resolved("plain", None),
        &bytes,
        false,
    )
    .unwrap();
    assert!(plain["messages"][1].get("reasoning_content").is_none());
}

#[test]
fn request_keeps_function_responses_that_antigravity_sends_in_model_turns() {
    // Antigravity places tool results in `role: "model"` turns (as the Codex translator also
    // handles); dropping them leaves the model with calls that never return output.
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "ping" }] },
            { "role": "model", "parts": [
                { "text": "checking" },
                { "functionCall": { "id": "c1", "name": "run", "args": { "cmd": "echo ping" } } }
            ]},
            { "role": "model", "parts": [
                { "functionResponse": { "id": "c1", "name": "run", "response": { "output": "ping" } } }
            ]},
            { "role": "model", "parts": [
                { "functionCall": { "id": "c2", "name": "run", "args": { "cmd": "ls" } } },
                { "functionResponse": { "id": "c2", "name": "run", "response": { "output": "a.txt" } } },
                { "text": "done" }
            ]}
        ]
    });
    let out = translate_gemini_to_chat_completions_request(
        &TestDialect::default(),
        &resolved("vendor/m", None),
        &serde_json::to_vec(&body).unwrap(),
        false,
    )
    .unwrap();
    let msgs = out["messages"].as_array().unwrap();
    let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(
        roles,
        [
            "user",
            "assistant",
            "tool",
            "assistant",
            "tool",
            "assistant"
        ],
        "{msgs:#?}"
    );
    assert_eq!(msgs[1]["tool_calls"][0]["id"], "c1");
    assert_eq!(msgs[2]["tool_call_id"], "c1");
    assert_eq!(msgs[2]["content"], r#"{"output":"ping"}"#);
    assert_eq!(msgs[3]["tool_calls"][0]["id"], "c2");
    assert_eq!(msgs[4]["tool_call_id"], "c2");
    assert_eq!(msgs[4]["content"], r#"{"output":"a.txt"}"#);
    assert_eq!(msgs[5]["content"], "done");
}

#[test]
fn sse_translator_splits_compact_usage_from_oversized_terminal_thought_signature_chunks() {
    let observer = Arc::new(RecordingObserver::default());
    let dialect = TestDialect {
        observer: Some(observer.clone()),
        ..TestDialect::default()
    };

    // 1. Thinking-only > 2 MiB `reasoning.text` + `finish_reason: "length"` with inline `usage`.
    let mut thinking_tx = ChatCompletionSseTranslator::from_dialect(
        &dialect,
        &resolved("anthropic/claude-sonnet-4.6", None),
    );
    let piece = "t".repeat(128 * 1024);
    let mut thinking_chunks = Vec::new();
    for _ in 0..18 {
        let ev = format!(
            "data: {{\"id\":\"gen-think-max\",\"choices\":[{{\"index\":0,\"delta\":{{\"reasoning_details\":[{{\"type\":\"reasoning.text\",\"index\":0,\"id\":\"rt_max\",\"text\":\"{piece}\"}}]}}}}]}}\n\n"
        );
        thinking_chunks.extend(thinking_tx.push_chunk(ev.as_bytes()).unwrap());
    }
    let thinking_finish_sse = concat!(
        "data: {\"id\":\"gen-think-max\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":200,\"total_tokens\":300,\"completion_tokens_details\":{\"reasoning_tokens\":200},\"cost\":0.0025}}\n\n",
        "data: [DONE]\n\n"
    );
    thinking_chunks.extend(
        thinking_tx
            .push_chunk(thinking_finish_sse.as_bytes())
            .unwrap(),
    );
    thinking_chunks.extend(thinking_tx.finish().unwrap());

    assert_eq!(thinking_chunks.len(), 20);
    let sig_finish = &thinking_chunks[18];
    assert_eq!(sig_finish["candidates"][0]["finishReason"], "MAX_TOKENS");
    assert_eq!(sig_finish["responseId"], "gen-think-max");
    assert!(sig_finish.get("usageMetadata").is_none());
    let sig_str = sig_finish["candidates"][0]["content"]["parts"][0]["thoughtSignature"]
        .as_str()
        .expect("terminal thoughtSignature");
    assert!(sig_str.len() > 2 * 1024 * 1024);

    let usage_chunk = &thinking_chunks[19];
    assert!(usage_chunk.get("candidates").is_none());
    assert_eq!(usage_chunk["responseId"], "gen-think-max");
    assert_eq!(usage_chunk["usageMetadata"]["promptTokenCount"], 100);
    // OpenAI `completion_tokens` (200) already includes `reasoning_tokens` (200); previous
    // assertion of `200` double-counted reasoning tokens against `thoughtsTokenCount`.
    assert_eq!(usage_chunk["usageMetadata"]["candidatesTokenCount"], 0);
    assert_eq!(usage_chunk["usageMetadata"]["thoughtsTokenCount"], 200);
    assert_eq!(usage_chunk["usageMetadata"]["totalTokenCount"], 300);
    assert!(serde_json::to_vec(usage_chunk).unwrap().len() < 2048);

    // 2. Encrypted-only > 2 MiB `reasoning.encrypted` + `tool_calls` + `finish_reason: "tool_calls"` with inline `usage`.
    let mut tool_tx =
        ChatCompletionSseTranslator::from_dialect(&dialect, &resolved("openai/gpt-5.4", None));
    let enc_piece = "e".repeat(128 * 1024);
    let mut tool_chunks = Vec::new();
    for _ in 0..18 {
        let ev = format!(
            "data: {{\"id\":\"gen-enc-tool\",\"choices\":[{{\"index\":0,\"delta\":{{\"reasoning_details\":[{{\"type\":\"reasoning.encrypted\",\"index\":0,\"id\":\"re_big\",\"data\":\"{enc_piece}\"}}]}}}}]}}\n\n"
        );
        tool_chunks.extend(tool_tx.push_chunk(ev.as_bytes()).unwrap());
    }
    let tool_finish_sse = concat!(
        "data: {\"id\":\"gen-enc-tool\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_big\",\"type\":\"function\",\"function\":{\"name\":\"ping\",\"arguments\":\"\"}}]}}]}\n\n",
        "data: {\"id\":\"gen-enc-tool\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":10,\"total_tokens\":60}}\n\n",
        "data: [DONE]\n\n"
    );
    tool_chunks.extend(tool_tx.push_chunk(tool_finish_sse.as_bytes()).unwrap());
    tool_chunks.extend(tool_tx.finish().unwrap());

    assert_eq!(tool_chunks.len(), 2);
    let call_chunk = &tool_chunks[0];
    assert_eq!(call_chunk["candidates"][0]["finishReason"], "STOP");
    assert_eq!(call_chunk["responseId"], "gen-enc-tool");
    assert!(call_chunk.get("usageMetadata").is_none());
    let call_part = &call_chunk["candidates"][0]["content"]["parts"][0];
    assert_eq!(call_part["functionCall"]["id"], "call_big");
    assert_eq!(call_part["functionCall"]["name"], "ping");
    assert!(
        call_part["thoughtSignature"]
            .as_str()
            .expect("attached thoughtSignature")
            .len()
            > 2 * 1024 * 1024
    );

    let tool_usage_chunk = &tool_chunks[1];
    assert!(tool_usage_chunk.get("candidates").is_none());
    assert_eq!(tool_usage_chunk["responseId"], "gen-enc-tool");
    assert_eq!(tool_usage_chunk["usageMetadata"]["promptTokenCount"], 50);
    assert_eq!(
        tool_usage_chunk["usageMetadata"]["candidatesTokenCount"],
        10
    );
    assert_eq!(tool_usage_chunk["usageMetadata"]["totalTokenCount"], 60);
    assert!(serde_json::to_vec(tool_usage_chunk).unwrap().len() < 2048);

    let observed = observer.snapshot();
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0].response_id.as_deref(), Some("gen-think-max"));
    assert_eq!(observed[0].cost_usd, Some(0.0025));
    assert_eq!(observed[1].response_id.as_deref(), Some("gen-enc-tool"));
}

#[test]
fn usage_metadata_subtracts_reasoning_tokens_without_underflow_unary_and_sse() {
    struct Case {
        name: &'static str,
        completion_tokens: u64,
        details: Option<Value>,
        total_tokens: u64,
        expected_candidates: u64,
        expected_thoughts: u64,
    }

    let cases = [
        Case {
            name: "reasoning_present",
            completion_tokens: 100,
            details: Some(json!({ "reasoning_tokens": 40 })),
            total_tokens: 200,
            expected_candidates: 60,
            expected_thoughts: 40,
        },
        Case {
            name: "reasoning_zero",
            completion_tokens: 50,
            details: Some(json!({ "reasoning_tokens": 0 })),
            total_tokens: 150,
            expected_candidates: 50,
            expected_thoughts: 0,
        },
        Case {
            name: "details_omitted",
            completion_tokens: 50,
            details: None,
            total_tokens: 150,
            expected_candidates: 50,
            expected_thoughts: 0,
        },
        Case {
            name: "malformed_reasoning_exceeds_output",
            completion_tokens: 10,
            details: Some(json!({ "reasoning_tokens": 25 })),
            total_tokens: 110,
            expected_candidates: 0,
            expected_thoughts: 25,
        },
    ];

    for case in cases {
        let mut usage = Map::new();
        usage.insert("prompt_tokens".to_string(), json!(100));
        usage.insert(
            "completion_tokens".to_string(),
            json!(case.completion_tokens),
        );
        usage.insert("total_tokens".to_string(), json!(case.total_tokens));
        if let Some(details) = case.details {
            usage.insert("completion_tokens_details".to_string(), details);
        }
        let usage_val = Value::Object(usage);

        // 1. Unary response path
        let observer = Arc::new(RecordingObserver::default());
        let dialect = TestDialect {
            observer: Some(observer.clone()),
            ..TestDialect::default()
        };
        let unary_body = serde_json::to_vec(&json!({
            "id": format!("gen-unary-{}", case.name),
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": "ok" }
            }],
            "usage": usage_val
        }))
        .unwrap();
        let (status, unary_out) = translate_chat_completion_unary_response(
            &dialect,
            &resolved("openai/gpt-5.4", None),
            &unary_body,
        )
        .unwrap();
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
        let unary_observed = observer.snapshot();
        assert_eq!(unary_observed.len(), 1, "unary observer for {}", case.name);
        assert_eq!(
            unary_observed[0].completion_tokens, case.completion_tokens,
            "ObservedCallCost.completion_tokens must remain raw for unary {}",
            case.name
        );

        // 2. Streaming SSE path
        let sse_observer = Arc::new(RecordingObserver::default());
        let sse_dialect = TestDialect {
            observer: Some(sse_observer.clone()),
            ..TestDialect::default()
        };
        let mut tx = ChatCompletionSseTranslator::from_dialect(
            &sse_dialect,
            &resolved("openai/gpt-5.4", None),
        );
        let sse = format!(
            "data: {{\"id\":\"gen-sse-{name}\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"ok\"}}}}]}}\n\n\
             data: {{\"id\":\"gen-sse-{name}\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
             data: {{\"id\":\"gen-sse-{name}\",\"choices\":[],\"usage\":{usage}}}\n\n\
             data: [DONE]\n\n",
            name = case.name,
            usage = serde_json::to_string(&usage_val).unwrap(),
        );
        let mut chunks = tx.push_chunk(sse.as_bytes()).unwrap();
        chunks.extend(tx.finish().unwrap());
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
        let sse_observed = sse_observer.snapshot();
        assert_eq!(sse_observed.len(), 1, "SSE observer for {}", case.name);
        assert_eq!(
            sse_observed[0].completion_tokens, case.completion_tokens,
            "ObservedCallCost.completion_tokens must remain raw for SSE {}",
            case.name
        );
    }
}

#[derive(Clone, Default)]
struct DeepSeekReasonerTestDialect {
    echo_field: Option<&'static str>,
    effort_override: Option<RoutingEffort>,
}

impl ChatCompletionDialect for DeepSeekReasonerTestDialect {
    fn provider_name(&self) -> &'static str {
        "custom"
    }

    fn provider_display_name(&self) -> &'static str {
        "Custom OpenAI"
    }

    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-custom-"
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        Ok(ResolvedChatModel {
            upstream_model: url_model.to_string(),
            canonical_model: url_model.to_string(),
            effort_override: self.effort_override,
        })
    }

    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError> {
        Ok(None)
    }

    fn reasoning_request_format(&self, _upstream_model: &str) -> ReasoningRequestFormat {
        ReasoningRequestFormat::OpenAiEffort
    }

    fn reasoning_text_echo_field(&self, _upstream_model: &str) -> Option<&'static str> {
        self.echo_field
    }
}

#[test]
fn custom_capability_enum_conversions_map_all_variants() {
    assert_eq!(
        MaxTokensField::from(CustomMaxTokensField::MaxTokens),
        MaxTokensField::MaxTokens
    );
    assert_eq!(
        MaxTokensField::from(CustomMaxTokensField::MaxCompletionTokens),
        MaxTokensField::MaxCompletionTokens
    );
    assert_eq!(
        ReasoningRequestFormat::from(CustomReasoningRequestFormat::None),
        ReasoningRequestFormat::None
    );
    assert_eq!(
        ReasoningRequestFormat::from(CustomReasoningRequestFormat::OpenAiEffort),
        ReasoningRequestFormat::OpenAiEffort
    );
    assert_eq!(
        ReasoningRequestFormat::from(CustomReasoningRequestFormat::OpenRouterObject),
        ReasoningRequestFormat::OpenRouterObject
    );
}

#[test]
fn deepseek_reasoner_multi_turn_reasoning_content_and_tool_calls_roundtrip_end_to_end() {
    let dialect = DeepSeekReasonerTestDialect {
        echo_field: Some("reasoning_content"),
        effort_override: None,
    };
    let model = resolved("deepseek-reasoner", None);

    // 1. Streaming SSE parse: `delta.reasoning_content` + `delta.tool_calls` -> Gemini parts.
    let mut sse_tx = ChatCompletionSseTranslator::from_dialect(&dialect, &model);
    let sse_payload = concat!(
        "data: {\"id\":\"ds-chat-1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"Let me check \"}}]}\n\n",
        "data: {\"id\":\"ds-chat-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"the weather first.\"}}]}\n\n",
        "data: {\"id\":\"ds-chat-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_ds_1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\n\n",
        "data: {\"id\":\"ds-chat-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Tokyo\\\"}\"}}]}}]}\n\n",
        "data: {\"id\":\"ds-chat-1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":15,\"total_tokens\":35,\"completion_tokens_details\":{\"reasoning_tokens\":7}}}\n\n",
        "data: [DONE]\n\n"
    );
    let mut sse_frames = sse_tx.push_chunk(sse_payload.as_bytes()).unwrap();
    sse_frames.extend(sse_tx.finish().unwrap());

    let mut collected_model_parts: Vec<Value> = Vec::new();
    for frame in &sse_frames {
        if let Some(parts) = frame
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        {
            collected_model_parts.extend(parts.iter().cloned());
        }
    }
    assert_eq!(
        collected_model_parts,
        vec![
            json!({ "text": "Let me check ", "thought": true }),
            json!({ "text": "the weather first.", "thought": true }),
            json!({
                "functionCall": {
                    "id": "call_ds_1",
                    "name": "get_weather",
                    "args": { "city": "Tokyo" }
                }
            }),
        ]
    );

    // 2. Unary parse produces equivalent `thought: true` + `functionCall` parts.
    let unary_body = serde_json::to_vec(&json!({
        "id": "ds-chat-unary-1",
        "choices": [{
            "index": 0,
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": null,
                "reasoning_content": "Let me check the weather first.",
                "tool_calls": [{
                    "id": "call_ds_1",
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "arguments": "{\"city\":\"Tokyo\"}"
                    }
                }]
            }
        }],
        "usage": {
            "prompt_tokens": 20,
            "completion_tokens": 15,
            "total_tokens": 35,
            "completion_tokens_details": { "reasoning_tokens": 7 }
        }
    }))
    .unwrap();
    let (status, unary_gemini) =
        translate_chat_completion_unary_response(&dialect, &model, &unary_body).unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        unary_gemini["candidates"][0]["content"]["parts"],
        json!([
            { "text": "Let me check the weather first.", "thought": true },
            {
                "functionCall": {
                    "id": "call_ds_1",
                    "name": "get_weather",
                    "args": { "city": "Tokyo" }
                }
            }
        ])
    );

    // 3. Multi-turn outbound request echoes concatenated `reasoning_content` onto the
    //    assistant `tool_calls` message, followed immediately by `role: "tool"`.
    let turn2_gemini_req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "What is the weather in Tokyo?" }] },
            { "role": "model", "parts": collected_model_parts },
            {
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "call_ds_1",
                        "name": "get_weather",
                        "response": { "temp_c": 22 }
                    }
                }]
            }
        ]
    }))
    .unwrap();

    let outbound =
        translate_gemini_to_chat_completions_request(&dialect, &model, &turn2_gemini_req, true)
            .unwrap();
    let msgs = outbound["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(
        msgs[0],
        json!({ "role": "user", "content": "What is the weather in Tokyo?" })
    );
    assert_eq!(
        msgs[1],
        json!({
            "role": "assistant",
            "content": null,
            "reasoning_content": "Let me check the weather first.",
            "tool_calls": [{
                "id": "call_ds_1",
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "arguments": "{\"city\":\"Tokyo\"}"
                }
            }]
        })
    );
    assert_eq!(
        msgs[2],
        json!({
            "role": "tool",
            "tool_call_id": "call_ds_1",
            "content": "{\"temp_c\":22}"
        })
    );

    // 4. Verify OpenAiEffort omits `reasoning_effort` for Off/On and emits verbatim for Low/Medium/High/XHigh/Max.
    for (eff, expected) in [
        (Some(RoutingEffort::Off), None),
        (Some(RoutingEffort::On), None),
        (Some(RoutingEffort::Low), Some("low")),
        (Some(RoutingEffort::Medium), Some("medium")),
        (Some(RoutingEffort::High), Some("high")),
        (Some(RoutingEffort::XHigh), Some("xhigh")),
        (Some(RoutingEffort::Max), Some("max")),
    ] {
        let out = translate_gemini_to_chat_completions_request(
            &dialect,
            &resolved("deepseek-reasoner", eff),
            &turn2_gemini_req,
            false,
        )
        .unwrap();
        assert_eq!(
            out.get("reasoning_effort").and_then(Value::as_str),
            expected,
            "reasoning_effort mismatch for {eff:?}"
        );
    }
}
