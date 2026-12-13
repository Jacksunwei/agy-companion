use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use bytes::Bytes;
use companion_core::{RoutingEffort, WakeDetector};
use futures_util::StreamExt;
use http::header::{HeaderName, HeaderValue};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::responses::PreparedRequestAuth;
use crate::{
    BoxFuture, ExtraUsageSlot, ForwardRequest, ProviderAdapter, ProviderError,
    spawn_instant_connect_fail_https_server,
};

type AuthCallLog = Arc<Mutex<Vec<(Option<String>, bool)>>>;
type QueuedResponses = Arc<Mutex<Vec<(StatusCode, Vec<(&'static str, &'static str)>, String)>>>;

#[derive(Clone)]
struct TestDialect {
    api_key: String,
    messages_path: &'static str,
    caps: AnthropicModelCapabilities,
    effort_override: Option<RoutingEffort>,
    repair_tool_args: bool,
    supports_refresh: bool,
    auth_calls: AuthCallLog,
}

impl Default for TestDialect {
    fn default() -> Self {
        Self {
            api_key: "sk-ant-test-secret".to_string(),
            messages_path: DEFAULT_ANTHROPIC_MESSAGES_PATH,
            caps: claude_haiku_caps(),
            effort_override: None,
            repair_tool_args: true,
            supports_refresh: false,
            auth_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

fn claude_haiku_caps() -> AnthropicModelCapabilities {
    AnthropicModelCapabilities {
        max_output_tokens: 128_000,
        reasoning_supported: true,
        reasoning_toggle: true,
        reasoning_budget_supported: false,
        reasoning_budget_max: None,
        efforts: vec!["low", "medium", "high", "xhigh", "max"],
        tool_choices: Some(vec!["auto", "none", "required", "tool"]),
        supports_temperature: false,
        supports_top_p: false,
        supports_top_k: false,
        supports_pdf: true,
        supports_explicit_cache: true,
        strict_thinking_tool_chain: true,
        adaptive_summarized_display: true,
        mutually_exclusive_temp_and_top_p: true,
    }
}

fn qwen_budget_caps() -> AnthropicModelCapabilities {
    AnthropicModelCapabilities {
        max_output_tokens: 131_072,
        reasoning_supported: true,
        reasoning_toggle: true,
        reasoning_budget_supported: true,
        reasoning_budget_max: Some(131_072),
        efforts: vec!["low", "high", "xhigh"],
        tool_choices: Some(vec!["auto", "none", "tool"]),
        supports_temperature: true,
        supports_top_p: true,
        supports_top_k: true,
        supports_pdf: false,
        supports_explicit_cache: true,
        strict_thinking_tool_chain: false,
        adaptive_summarized_display: false,
        mutually_exclusive_temp_and_top_p: false,
    }
}

fn minimax_toggle_caps() -> AnthropicModelCapabilities {
    AnthropicModelCapabilities {
        max_output_tokens: 131_072,
        reasoning_supported: true,
        reasoning_toggle: true,
        reasoning_budget_supported: false,
        reasoning_budget_max: None,
        efforts: Vec::new(),
        tool_choices: Some(vec!["auto"]),
        supports_temperature: true,
        supports_top_p: true,
        supports_top_k: false,
        supports_pdf: false,
        supports_explicit_cache: false,
        strict_thinking_tool_chain: false,
        adaptive_summarized_display: false,
        mutually_exclusive_temp_and_top_p: false,
    }
}

impl AnthropicMessagesDialect for TestDialect {
    type AuthContext = ();

    fn provider_name(&self) -> &'static str {
        "test-anthropic"
    }

    fn provider_display_name(&self) -> &'static str {
        "TestAnthropic"
    }

    fn messages_path(&self) -> &'static str {
        self.messages_path
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedMessagesModel, ProviderError> {
        if url_model == "unsupported" {
            return Err(ProviderError::InvalidPath("unsupported model".to_string()));
        }
        Ok(ResolvedMessagesModel {
            upstream_model: url_model.to_string(),
            canonical_model: format!("ocgo-{url_model}"),
            effort_override: self.effort_override,
            caps: self.caps.clone(),
        })
    }

    fn prepare_auth<'a>(
        &'a self,
        session_id: Option<&'a str>,
        force_refresh: bool,
    ) -> BoxFuture<'a, Result<PreparedRequestAuth<Self::AuthContext>, ProviderError>> {
        let key = if force_refresh {
            format!("{}-refreshed", self.api_key)
        } else {
            self.api_key.clone()
        };
        self.auth_calls
            .lock()
            .unwrap()
            .push((session_id.map(str::to_string), force_refresh));
        Box::pin(async move {
            let mut hv = HeaderValue::from_str(&key).unwrap();
            hv.set_sensitive(true);
            Ok(PreparedRequestAuth {
                headers: vec![(HeaderName::from_static("x-api-key"), hv)],
                context: (),
            })
        })
    }

    fn supports_auth_refresh_retry(&self) -> bool {
        self.supports_refresh
    }

    fn repair_stringified_tool_args(&self) -> bool {
        self.repair_tool_args
    }
}

fn resolved_with(
    caps: AnthropicModelCapabilities,
    effort_override: Option<RoutingEffort>,
) -> ResolvedMessagesModel {
    ResolvedMessagesModel {
        upstream_model: "claude-haiku-5-5".to_string(),
        canonical_model: "claude-haiku-5-5".to_string(),
        effort_override,
        caps,
    }
}

// --- Reasoning / thoughtSignature tests ---

#[test]
fn thinking_signature_roundtrip_and_deny_unknown_fields() {
    let blocks = vec![
        AnthropicThinkingBlock::Thinking {
            thinking: String::new(),
            signature: "sig-empty-thought".to_string(),
        },
        AnthropicThinkingBlock::RedactedThinking {
            data: "opaque-redacted".to_string(),
        },
    ];
    let encoded =
        encode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &blocks).unwrap();
    let decoded =
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &encoded).unwrap();
    assert_eq!(decoded, blocks);

    // Foreign prefixes must return None.
    for foreign_prefix in [
        "agyc:codex:v1:",
        "agyc:ocgo:v1:",
        "agyc:chat:v1:",
        "agyc:resp:v1:",
    ] {
        let foreign = STANDARD.encode(format!(
            "{foreign_prefix}[{{\"type\":\"thinking\",\"thinking\":\"x\",\"signature\":\"s\"}}]"
        ));
        assert_eq!(
            decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &foreign),
            None
        );
    }

    // `deny_unknown_fields` must reject injected `cache_control` or extra fields.
    let tampered = STANDARD.encode(format!(
        "{ANTHROPIC_THOUGHT_SIGNATURE_PREFIX}[{{\"type\":\"thinking\",\"thinking\":\"ok\",\"signature\":\"s\",\"cache_control\":{{\"type\":\"ephemeral\"}}}}]"
    ));
    assert_eq!(
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &tampered),
        None
    );
}

#[test]
fn thinking_accumulator_roundtrips_large_multi_block_signatures_cleanly() {
    let mut acc = AnthropicThinkingAccumulator::new();
    let big_thinking = "x".repeat(300 * 1024);
    acc.push_block(AnthropicThinkingBlock::Thinking {
        thinking: big_thinking.clone(),
        signature: "sig-1".to_string(),
    });
    acc.push_block(AnthropicThinkingBlock::Thinking {
        thinking: big_thinking.clone(),
        signature: "sig-2".to_string(),
    });
    let sig = acc
        .drain_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX)
        .expect("large > 512 KiB thinking blocks must encode without overflow");
    assert!(sig.len() > 512 * 1024);
    let decoded =
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &sig).unwrap();
    assert_eq!(decoded.len(), 2);
    assert_eq!(
        decoded[0],
        AnthropicThinkingBlock::Thinking {
            thinking: big_thinking.clone(),
            signature: "sig-1".to_string(),
        }
    );
    assert_eq!(
        decoded[1],
        AnthropicThinkingBlock::Thinking {
            thinking: big_thinking,
            signature: "sig-2".to_string(),
        }
    );

    let mut acc_count = AnthropicThinkingAccumulator::new();
    for i in 0..=80 {
        acc_count.push_block(AnthropicThinkingBlock::Thinking {
            thinking: format!("t{i}"),
            signature: format!("s{i}"),
        });
    }
    let count_sig = acc_count
        .drain_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX)
        .expect("> 64 thinking blocks must encode without truncation or overflow");
    let count_decoded =
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &count_sig)
            .unwrap();
    assert_eq!(count_decoded.len(), 81);
}

// --- Request translation tests ---

#[test]
fn request_step1_handles_roles_inline_data_tool_correlation_and_partitioning() {
    let dialect = TestDialect::default();
    let haiku_prefix = scope_anthropic_thought_signature_prefix(
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX,
        "claude-haiku-5-5",
    );
    let sig_valid = encode_anthropic_thinking_signature(
        &haiku_prefix,
        &[AnthropicThinkingBlock::Thinking {
            thinking: "step 1".to_string(),
            signature: "sig-step-1".to_string(),
        }],
    )
    .unwrap();
    let b64_png = STANDARD.encode(b"png-bytes");
    let b64_pdf = STANDARD.encode(b"%PDF-1.4");

    let req = serde_json::to_vec(&json!({
        "systemInstruction": { "parts": [{ "text": "Sys A" }, { "thought": true, "text": "hidden" }] },
        "contents": [
            { "role": "developer", "parts": [{ "text": "Sys B" }] },
            { "role": "user", "parts": [
                { "text": "Read this" },
                { "inlineData": { "mimeType": "IMAGE/PNG", "data": b64_png } },
                { "inlineData": { "mimeType": "application/pdf", "data": b64_pdf } }
            ]},
            { "role": "model", "parts": [
                { "text": "Visible before" },
                { "thought": true, "text": "ignored plain thought", "thoughtSignature": sig_valid },
                { "functionCall": { "id": "call:weird/id", "name": "lookup", "args": null } },
                { "functionCall": { "id": "call_2", "name": "missing_res", "args": { "q": "hi" } } },
                // Lifted functionResponse inside model turn + duplicate + orphan
                { "functionResponse": { "id": "call:weird/id", "name": "lookup", "response": { "ok": true } } },
                { "functionResponse": { "id": "call:weird/id", "name": "lookup", "response": { "dup": true } } },
                { "functionResponse": { "id": "orphan_id", "name": "other", "response": "drop" } }
            ]},
            { "role": "user", "parts": [{ "text": "Continue" }] },
            { "role": "model", "parts": [
                { "functionCall": { "id": "trailing_call", "name": "lookup" } }
            ]}
        ]
    }))
    .unwrap();

    let out = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &req,
        true,
    )
    .unwrap();

    assert_eq!(out["stream"], true);
    let messages = out["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);

    // User 0: text + image + document (tool_result would precede if present)
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"][0]["type"], "text");
    assert_eq!(messages[0]["content"][1]["type"], "image");
    assert_eq!(messages[0]["content"][2]["type"], "document");

    // Assistant 1: partitioned [thinking..., text..., tool_use...]
    assert_eq!(messages[1]["role"], "assistant");
    let a1 = messages[1]["content"].as_array().unwrap();
    assert_eq!(a1[0]["type"], "thinking");
    assert_eq!(a1[1]["type"], "text");
    assert_eq!(a1[2]["type"], "tool_use");
    let sanitized_id = a1[2]["id"].as_str().unwrap();
    assert!(sanitized_id.starts_with("toolu_h"));
    assert_eq!(a1[2]["input"], json!({}));
    assert_eq!(a1[3]["type"], "tool_use");
    assert_eq!(a1[3]["id"], "call_2");

    // User 2: tool_results BEFORE text, orphan dropped, duplicate deduped, missing call_2 synthesized!
    assert_eq!(messages[2]["role"], "user");
    let u2 = messages[2]["content"].as_array().unwrap();
    assert_eq!(u2[0]["type"], "tool_result");
    assert_eq!(u2[0]["tool_use_id"], sanitized_id);
    assert_eq!(u2[1]["type"], "tool_result");
    assert_eq!(u2[1]["tool_use_id"], "call_2");
    assert_eq!(u2[1]["is_error"], true);
    assert_eq!(u2[2]["type"], "text");
    assert_eq!(u2[2]["text"], "Continue");
    assert_eq!(u2.len(), 3);

    // Trailing assistant tool_use -> synthetic user turn appended!
    assert_eq!(messages[3]["role"], "assistant");
    assert_eq!(messages[4]["role"], "user");
    assert_eq!(messages[4]["content"][0]["type"], "tool_result");
    assert_eq!(messages[4]["content"][0]["tool_use_id"], "trailing_call");
    assert_eq!(messages[4]["content"][0]["is_error"], true);
}

#[test]
fn request_step1_rejects_invalid_inline_data_file_data_and_non_object_args() {
    let dialect = TestDialect::default();
    let b64_pdf = STANDARD.encode(b"%PDF-1.4");
    let b64_png = STANDARD.encode(b"png");

    // PDF rejected when supports_pdf == false.
    let pdf_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "inlineData": { "mimeType": "application/pdf", "data": b64_pdf } }] }]
    })).unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(qwen_budget_caps(), None),
            &pdf_req,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));

    // video/* rejected.
    let vid_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "inlineData": { "mimeType": "video/mp4", "data": b64_png } }] }]
    })).unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), None),
            &vid_req,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));

    // inlineData in model turn rejected.
    let model_img_req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "hi" }] },
            { "role": "model", "parts": [{ "inlineData": { "mimeType": "image/png", "data": b64_png } }] }
        ]
    })).unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), None),
            &model_img_req,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));

    // Invalid base64 rejected.
    let bad_b64_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "inlineData": { "mimeType": "image/png", "data": "not!base64@@@" } }] }]
    })).unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), None),
            &bad_b64_req,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));

    // fileData rejected.
    let file_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "fileData": { "fileUri": "gs://x/y" } }] }]
    }))
    .unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), None),
            &file_req,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));

    // Non-object functionCall args rejected.
    let bad_args_req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "hi" }] },
            { "role": "model", "parts": [{ "functionCall": { "name": "f", "args": ["not-obj"] } }] }
        ]
    }))
    .unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), None),
            &bad_args_req,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));

    // Model-first or empty contents rejected.
    let model_first = serde_json::to_vec(&json!({
        "contents": [{ "role": "model", "parts": [{ "text": "hi" }] }]
    }))
    .unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), None),
            &model_first,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));
}

#[test]
fn request_step2_thinking_intent_matrix_and_no_empty_output_config() {
    let dialect = TestDialect::default();
    let user_only = |gen_cfg: Value| {
        serde_json::to_vec(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
            "generationConfig": gen_cfg,
        }))
        .unwrap()
    };

    // Adaptive + summarized display (Claude Haiku 5.5)
    let out = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), Some(RoutingEffort::High)),
        &user_only(json!({ "temperature": 0.5 })),
        true,
    )
    .unwrap();
    assert_eq!(
        out["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(out["output_config"], json!({ "effort": "high" }));
    assert!(out.get("temperature").is_none());

    // Dynamic thinking on adaptive model -> no output_config at all
    let out_dyn = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &user_only(json!({ "thinkingConfig": { "thinkingBudget": -1 } })),
        true,
    )
    .unwrap();
    assert_eq!(
        out_dyn["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert!(out_dyn.get("output_config").is_none());

    // Pure includeThoughts: true (no thinkingLevel / thinkingBudget) -> ThinkingIntent::Dynamic
    let out_inc_adaptive = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &user_only(json!({ "thinkingConfig": { "includeThoughts": true } })),
        true,
    )
    .unwrap();
    assert_eq!(
        out_inc_adaptive["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert!(out_inc_adaptive.get("output_config").is_none());

    let out_inc_budget = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(qwen_budget_caps(), None),
        &user_only(json!({ "thinkingConfig": { "includeThoughts": true } })),
        true,
    )
    .unwrap();
    assert_eq!(
        out_inc_budget["thinking"],
        json!({ "type": "enabled", "budget_tokens": 8192 })
    );

    // Disabled thinking on adaptive model -> disabled, no output_config (never effort: "none")
    let out_off = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &user_only(json!({ "thinkingConfig": { "thinkingLevel": "NONE" } })),
        false,
    )
    .unwrap();
    assert_eq!(out_off["thinking"], json!({ "type": "disabled" }));
    assert!(out_off.get("output_config").is_none());

    // Budget-supported model (Qwen): Effort(Medium) clamps to `low` (nearest <= medium in [low, high, xhigh]) -> 2048
    let out_qwen = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(qwen_budget_caps(), Some(RoutingEffort::Medium)),
        &user_only(json!({})),
        true,
    )
    .unwrap();
    assert_eq!(
        out_qwen["thinking"],
        json!({ "type": "enabled", "budget_tokens": 2048 })
    );

    // Toggle-only model (MiniMax-M3): Disabled -> disabled; Effort -> omitted
    let out_mm_off = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(minimax_toggle_caps(), None),
        &user_only(json!({ "thinkingConfig": { "thinkingBudget": 0 } })),
        false,
    )
    .unwrap();
    assert_eq!(out_mm_off["thinking"], json!({ "type": "disabled" }));

    let out_mm_eff = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(minimax_toggle_caps(), None),
        &user_only(json!({ "thinkingConfig": { "thinkingLevel": "HIGH" } })),
        false,
    )
    .unwrap();
    assert!(out_mm_eff.get("thinking").is_none());
}

#[test]
fn request_step4_budget_and_max_tokens_clamp_without_panic() {
    let dialect = TestDialect::default();

    // Small maxOutputTokens (1500) with large budget (8192) -> upper = 476 < 1024 -> omits thinking without panic
    let small_out = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": {
            "maxOutputTokens": 1500,
            "thinkingConfig": { "thinkingBudget": 8192 }
        }
    }))
    .unwrap();
    let res_small = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(qwen_budget_caps(), None),
        &small_out,
        false,
    )
    .unwrap();
    assert_eq!(res_small["max_tokens"], 1500);
    assert!(res_small.get("thinking").is_none());

    // Unspecified maxOutputTokens with large budget (65536) -> max_tokens bumps to 69632
    let large_budget = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": {
            "thinkingConfig": { "thinkingBudget": 65536 }
        }
    }))
    .unwrap();
    let res_large = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(qwen_budget_caps(), None),
        &large_budget,
        false,
    )
    .unwrap();
    assert_eq!(res_large["max_tokens"], 69_632);
    assert_eq!(res_large["thinking"]["budget_tokens"], 65_536);

    // Tiny model max_output_tokens (< 1024) with budget -> omits thinking without panic
    let mut tiny_caps = qwen_budget_caps();
    tiny_caps.max_output_tokens = 512;
    tiny_caps.reasoning_budget_max = Some(512);
    let res_tiny = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(tiny_caps, None),
        &large_budget,
        false,
    )
    .unwrap();
    assert_eq!(res_tiny["max_tokens"], 512);
    assert!(res_tiny.get("thinking").is_none());
}

#[test]
fn request_step3_tool_choice_thinking_guards_and_trailing_tool_chain() {
    let dialect = TestDialect::default();
    let tools_block = json!([{
        "functionDeclarations": [{
            "name": "read_file",
            "parameters": { "type": "OBJECT", "nullable": true, "properties": { "path": { "type": "STRING" } } }
        }]
    }]);

    // 1. adaptive + any -> ALLOWED
    let adaptive_any = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "go" }] }],
        "tools": tools_block,
        "toolConfig": { "functionCallingConfig": { "mode": "ANY" } },
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();
    let out_any = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &adaptive_any,
        true,
    )
    .unwrap();
    assert_eq!(out_any["thinking"]["type"], "adaptive");
    assert_eq!(out_any["tool_choice"], json!({ "type": "any" }));
    assert_eq!(out_any["tools"][0]["input_schema"]["type"], "object");

    // 2. adaptive + tool -> disables thinking (when toggle supported)
    let adaptive_tool = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "go" }] }],
        "tools": tools_block,
        "toolConfig": { "functionCallingConfig": { "mode": "ANY", "allowedFunctionNames": ["read_file"] } },
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();
    let out_tool = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &adaptive_tool,
        true,
    )
    .unwrap();
    assert_eq!(out_tool["thinking"], json!({ "type": "disabled" }));
    assert!(out_tool.get("output_config").is_none());
    assert_eq!(
        out_tool["tool_choice"],
        json!({ "type": "tool", "name": "read_file" })
    );

    // 3. enabled + any without toggle -> downgrades tool_choice to auto
    let mut no_toggle_budget = qwen_budget_caps();
    no_toggle_budget.reasoning_toggle = false;
    no_toggle_budget.tool_choices = Some(vec!["auto", "any", "tool"]);
    let out_downgrade = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(no_toggle_budget, None),
        &adaptive_any,
        false,
    )
    .unwrap();
    assert_eq!(out_downgrade["thinking"]["type"], "enabled");
    assert_eq!(out_downgrade["tool_choice"], json!({ "type": "auto" }));

    // 4. Trailing tool-chain missing thinking block -> disables thinking
    let trailing_no_sig = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "go" }] },
            { "role": "model", "parts": [{ "functionCall": { "id": "call_1", "name": "read_file", "args": {} } }] },
            { "role": "user", "parts": [{ "functionResponse": { "id": "call_1", "name": "read_file", "response": { "ok": true } } }] }
        ],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();
    let out_chain = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &trailing_no_sig,
        true,
    )
    .unwrap();
    assert_eq!(out_chain["thinking"], json!({ "type": "disabled" }));
    assert!(out_chain.get("output_config").is_none());

    // 5. Trailing tool-chain WITH thinking signature on assistant -> keeps thinking active
    let haiku_prefix = scope_anthropic_thought_signature_prefix(
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX,
        "claude-haiku-5-5",
    );
    let valid_sig = encode_anthropic_thinking_signature(
        &haiku_prefix,
        &[AnthropicThinkingBlock::Thinking {
            thinking: "thought".to_string(),
            signature: "sig-ok".to_string(),
        }],
    )
    .unwrap();
    let trailing_with_sig = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "go" }] },
            { "role": "model", "parts": [
                { "thought": true, "text": "thought", "thoughtSignature": valid_sig },
                { "functionCall": { "id": "call_1", "name": "read_file", "args": {} } }
            ] },
            { "role": "user", "parts": [{ "functionResponse": { "id": "call_1", "name": "read_file", "response": { "ok": true } } }] }
        ],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();
    let out_chain_ok = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &trailing_with_sig,
        true,
    )
    .unwrap();
    assert_eq!(out_chain_ok["thinking"]["type"], "adaptive");

    // 6. Sampling params: mutually_exclusive_temp_and_top_p omits top_p when temp is set
    let mut exclusive_caps = claude_haiku_caps();
    exclusive_caps.supports_temperature = true;
    exclusive_caps.supports_top_p = true;
    exclusive_caps.supports_top_k = true;
    exclusive_caps.mutually_exclusive_temp_and_top_p = true;
    let sampling_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": {
            "temperature": 0.7,
            "topP": 0.9,
            "topK": 40,
            "stopSequences": ["STOP", "", "B".repeat(300)]
        }
    }))
    .unwrap();
    let out_sampling = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(exclusive_caps, None),
        &sampling_req,
        false,
    )
    .unwrap();
    assert_eq!(out_sampling["temperature"], 0.7);
    assert!(out_sampling.get("top_p").is_none());
    assert_eq!(out_sampling["top_k"], 40);
    assert_eq!(out_sampling["stop_sequences"], json!(["STOP"]));

    // 7. Invalid tool name rejected fail-closed
    let bad_tool_name = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "go" }] }],
        "tools": [{ "functionDeclarations": [{ "name": "bad tool name!", "parameters": {} }] }]
    }))
    .unwrap();
    assert!(matches!(
        translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), None),
            &bad_tool_name,
            false
        ),
        Err(ProviderError::InvalidRequest(_))
    ));
}

#[test]
fn request_step6_cache_control_placed_after_clamping_max_3_breakpoints() {
    let dialect = TestDialect::default();
    let req = serde_json::to_vec(&json!({
        "systemInstruction": { "parts": [{ "text": "You are helpful." }] },
        "contents": [{ "role": "user", "parts": [{ "text": "Hello" }] }],
        "tools": [{
            "functionDeclarations": [
                { "name": "t1", "parameters": { "type": "OBJECT" } },
                { "name": "t2", "parameters": { "type": "OBJECT" } }
            ]
        }],
        "toolConfig": { "functionCallingConfig": { "mode": "NONE" } }
    }))
    .unwrap();

    // MiniMax tool_choices=["auto"] + mode=NONE with no tool history drops tools completely,
    // and supports_explicit_cache=false -> 0 cache_control breakpoints.
    let out_mm = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(minimax_toggle_caps(), None),
        &req,
        false,
    )
    .unwrap();
    assert!(out_mm.get("tools").is_none());
    assert!(out_mm["system"].is_string());
    assert!(
        out_mm["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );

    // Claude with supports_explicit_cache=true and mode=AUTO -> exactly 3 breakpoints (last tool, system, last message block).
    let req_auto = serde_json::to_vec(&json!({
        "systemInstruction": { "parts": [{ "text": "You are helpful." }] },
        "contents": [{ "role": "user", "parts": [{ "text": "Hello" }] }],
        "tools": [{
            "functionDeclarations": [
                { "name": "t1", "parameters": { "type": "OBJECT" } },
                { "name": "t2", "parameters": { "type": "OBJECT" } }
            ]
        }]
    }))
    .unwrap();
    let out_claude = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &req_auto,
        true,
    )
    .unwrap();
    assert!(out_claude["tools"][0].get("cache_control").is_none());
    assert_eq!(
        out_claude["tools"][1]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        out_claude["system"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
    assert_eq!(
        out_claude["messages"][0]["content"][0]["cache_control"],
        json!({ "type": "ephemeral" })
    );
}

// --- SSE & Unary translation tests ---

#[test]
fn sse_interleaved_thinking_tool_use_initial_input_and_usage_arithmetic() {
    let config = AnthropicTranslatorConfig::standard("TestAnthropic");
    let slot = Arc::new(ExtraUsageSlot::new());
    let mut tr = AnthropicSseTranslator::with_config(config).with_extra_usage(Arc::clone(&slot));

    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_123\",\"usage\":{\"input_tokens\":20,\"cache_creation_input_tokens\":5983,\"cache_read_input_tokens\":0,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan 1\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_1\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        // Tool use with non-empty initial input AND empty partial_json: ""
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_weather\",\"input\":{\"city\":\"Kyiv\"}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        // Second interleaved thinking block with empty thinking text ("") + non-empty signature
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_2\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        // Visible text drains sig_2 carrier first
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"text_delta\",\"text\":\"Done\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":99,\"output_tokens_details\":{\"thinking_tokens\":20}}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    let mut chunks = tr.push_chunk(sse.as_bytes()).unwrap();
    chunks.extend(tr.finish().unwrap());

    // Chunk 0: visible thought delta
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["text"],
        "plan 1"
    );
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["thought"],
        true
    );

    // Chunk 1: tool_use_1 carries initial_input {"city":"Kyiv"} + drained sig_1
    let fc_part = &chunks[1]["candidates"][0]["content"]["parts"][0];
    assert_eq!(fc_part["functionCall"]["name"], "get_weather");
    assert_eq!(fc_part["functionCall"]["args"], json!({ "city": "Kyiv" }));
    let sig1 = fc_part["thoughtSignature"].as_str().unwrap();
    let dec1 =
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, sig1).unwrap();
    assert_eq!(
        dec1,
        vec![AnthropicThinkingBlock::Thinking {
            thinking: "plan 1".to_string(),
            signature: "sig_1".to_string()
        }]
    );

    // Chunk 2: sig_2 carrier emitted before visible text
    let carrier = &chunks[2]["candidates"][0]["content"]["parts"][0];
    assert_eq!(carrier["text"], "");
    assert_eq!(carrier["thought"], true);
    let sig2 = carrier["thoughtSignature"].as_str().unwrap();
    let dec2 =
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, sig2).unwrap();
    assert_eq!(
        dec2,
        vec![AnthropicThinkingBlock::Thinking {
            thinking: String::new(),
            signature: "sig_2".to_string()
        }]
    );

    // Chunk 3: visible text "Done"
    assert_eq!(
        chunks[3]["candidates"][0]["content"]["parts"][0]["text"],
        "Done"
    );

    // Chunk 4: message_stop usageMetadata (99 total output - 20 thinking = 79 candidates)
    let usage = &chunks[4]["usageMetadata"];
    assert_eq!(usage["promptTokenCount"], 6003);
    assert_eq!(usage["cachedContentTokenCount"], 0);
    assert_eq!(usage["thoughtsTokenCount"], 20);
    assert_eq!(usage["candidatesTokenCount"], 79);
    assert_eq!(usage["totalTokenCount"], 6102);
    assert_eq!(slot.cache_write_tokens(), 5983);
}

#[test]
fn sse_midstream_error_and_premature_eof_fail_closed() {
    let config = AnthropicTranslatorConfig::standard("TestAnthropic");
    let mut tr = AnthropicSseTranslator::with_config(config.clone());

    let err_sse = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"secret prompt leak\"}}\n\n";
    let err = tr.push_chunk(err_sse).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("503"), "{msg}");
    assert!(!msg.contains("secret prompt leak"), "{msg}");

    let mut tr_eof = AnthropicSseTranslator::with_config(config);
    tr_eof
        .push_chunk(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\n")
        .unwrap();
    assert!(matches!(tr_eof.finish(), Err(ProviderError::Upstream(_))));
}

#[test]
fn unary_response_handles_http200_error_thinking_and_usage_arithmetic() {
    let config = AnthropicTranslatorConfig::standard("TestAnthropic");
    let slot = ExtraUsageSlot::new();

    // Warm cache probe + output_tokens_details.thinking_tokens
    let body = serde_json::to_vec(&json!({
        "id": "msg_warm",
        "type": "message",
        "role": "assistant",
        "content": [
            { "type": "thinking", "thinking": "", "signature": "sig_empty" },
            { "type": "text", "text": "OK" }
        ],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": 20,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 5983,
            "output_tokens": 99,
            "output_tokens_details": { "thinking_tokens": 20 }
        }
    }))
    .unwrap();
    let (status, out) = translate_messages_unary_response(&config, &body, Some(&slot)).unwrap();
    assert_eq!(status, 200);
    assert_eq!(out["usageMetadata"]["promptTokenCount"], 6003);
    assert_eq!(out["usageMetadata"]["cachedContentTokenCount"], 5983);
    assert_eq!(out["usageMetadata"]["thoughtsTokenCount"], 20);
    assert_eq!(out["usageMetadata"]["candidatesTokenCount"], 79);
    assert_eq!(out["usageMetadata"]["totalTokenCount"], 6102);
    assert_eq!(slot.cache_write_tokens(), 0);

    // opencode.tokens.reasoning fallback when output_tokens_details is absent
    let fallback_body = serde_json::to_vec(&json!({
        "id": "msg_opencode_reasoning",
        "type": "message",
        "role": "assistant",
        "content": [{ "type": "text", "text": "OK" }],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": 20,
            "cache_creation_input_tokens": 100,
            "cache_read_input_tokens": 30,
            "output_tokens": 55,
            "opencode": { "tokens": { "reasoning": 15 } }
        }
    }))
    .unwrap();
    let (fb_status, fb_out) =
        translate_messages_unary_response(&config, &fallback_body, Some(&slot)).unwrap();
    assert_eq!(fb_status, 200);
    assert_eq!(fb_out["usageMetadata"]["promptTokenCount"], 150);
    assert_eq!(fb_out["usageMetadata"]["cachedContentTokenCount"], 30);
    assert_eq!(fb_out["usageMetadata"]["thoughtsTokenCount"], 15);
    assert_eq!(fb_out["usageMetadata"]["candidatesTokenCount"], 40);
    assert_eq!(fb_out["usageMetadata"]["totalTokenCount"], 205);
    assert_eq!(slot.cache_write_tokens(), 100);

    // HTTP 200 error body sanitized without leaking message
    let err_body =
        br#"{"type":"error","error":{"type":"permission_error","message":"org_xyz disabled"}}"#;
    let (err_status, err_json) =
        translate_messages_unary_response(&config, err_body, None).unwrap();
    assert_eq!(err_status, 403);
    assert_eq!(err_json["error"]["status"], "PERMISSION_DENIED");
    assert!(
        !err_json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("org_xyz")
    );
}

// --- Adapter & Mock HTTP Tests ---

#[derive(Clone, Default)]
struct CapturedUpstream {
    requests: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    responses: QueuedResponses,
}

async fn mock_messages_handler(
    State(state): State<CapturedUpstream>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    state.requests.lock().unwrap().push((headers, parsed));
    let mut queue = state.responses.lock().unwrap();
    let (status, hdrs, resp_body) = if queue.is_empty() {
        (StatusCode::OK, vec![], "{}".to_string())
    } else {
        queue.remove(0)
    };
    let mut builder = Response::builder().status(status);
    for (k, v) in hdrs {
        builder = builder.header(k, v);
    }
    builder.body(Body::from(resp_body)).unwrap()
}

async fn spawn_mock_server(state: CapturedUpstream) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/v1/messages", post(mock_messages_handler))
        .route("/anthropic/v1/messages", post(mock_messages_handler))
        .with_state(state);
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_streaming_and_unary_populate_extra_usage_and_repair_tool_args() {
    let state = CapturedUpstream::default();
    let sse_resp = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_s1\",\"usage\":{\"input_tokens\":10,\"cache_creation_input_tokens\":120,\"cache_read_input_tokens\":30}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"call_mcp\",\"input\":{}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"Arguments\\\":\\\"{\\\\\\\"k\\\\\\\":1}\\\"}\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":25}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    state.responses.lock().unwrap().push((
        StatusCode::OK,
        vec![("content-type", "text/event-stream")],
        sse_resp.to_string(),
    ));

    let (base_url, handle) = spawn_mock_server(state.clone()).await;
    let dialect = TestDialect {
        messages_path: "/anthropic/v1/messages",
        ..TestDialect::default()
    };
    let adapter = AnthropicMessagesAdapter::new(
        &format!("{base_url}/anthropic/v1/messages"),
        dialect,
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();
    assert_eq!(adapter.messages_url().path(), "/anthropic/v1/messages");

    let req_body = Bytes::from(
        serde_json::to_vec(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": "run mcp" }] }],
            "tools": [{
                "functionDeclarations": [{
                    "name": "call_mcp",
                    "parameters": {
                        "type": "OBJECT",
                        "properties": { "Arguments": {} }
                    }
                }]
            }]
        }))
        .unwrap(),
    );

    let resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/claude-haiku-5-5:streamGenerateContent?alt=sse"
                .to_string(),
            body: req_body,
            content_type: Some("application/json".to_string()),
            api_key_override: Some("AIzaShouldBeIgnored".to_string()),
            conversation_id: Some("conv-1".to_string()),
        })
        .await
        .unwrap();

    assert_eq!(resp.status, 200);
    let extra_usage = resp.extra_usage.clone().unwrap();
    let mut stream = resp.stream;
    let mut collected = Vec::new();
    while let Some(chunk) = stream.next().await {
        collected.extend_from_slice(&chunk.unwrap());
    }
    let text = String::from_utf8(collected).unwrap();
    assert!(text.contains("\"Arguments\":{\"k\":1}"), "{text}");
    assert_eq!(extra_usage.cache_write_tokens(), 120);

    // Verify headers: x-api-key + anthropic-version, api_key_override ignored
    {
        let captured = state.requests.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(
            captured[0].0.get("x-api-key").unwrap().to_str().unwrap(),
            "sk-ant-test-secret"
        );
        assert_eq!(
            captured[0]
                .0
                .get("anthropic-version")
                .unwrap()
                .to_str()
                .unwrap(),
            "2023-06-01"
        );
    }

    // Unary 529 overloaded_error -> 503 + Retry-After + RetryInfo
    state.responses.lock().unwrap().push((
        StatusCode::from_u16(529).unwrap(),
        vec![("retry-after", "7")],
        r#"{"type":"error","error":{"type":"overloaded_error","message":"sensitive internal cluster info"}}"#.to_string(),
    ));
    let err_resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/claude-haiku-5-5:generateContent".to_string(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(err_resp.status, 503);
    assert_eq!(err_resp.retry_after.as_deref(), Some("7"));
    assert!(err_resp.extra_usage.is_none());
    let mut err_bytes = Vec::new();
    let mut err_stream = err_resp.stream;
    while let Some(chunk) = err_stream.next().await {
        err_bytes.extend_from_slice(&chunk.unwrap());
    }
    let err_val: Value = serde_json::from_slice(&err_bytes).unwrap();
    assert_eq!(err_val["error"]["code"], 503);
    assert_eq!(err_val["error"]["details"][0]["retryDelay"], "7s");
    assert!(
        !err_val["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sensitive internal")
    );

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_401_retry_and_connect_retry_on_instant_fail_https() {
    let state = CapturedUpstream::default();
    state.responses.lock().unwrap().push((
        StatusCode::UNAUTHORIZED,
        vec![],
        r#"{"type":"error","error":{"type":"authentication_error","message":"expired"}}"#
            .to_string(),
    ));
    state.responses.lock().unwrap().push((
        StatusCode::OK,
        vec![("content-type", "application/json")],
        r#"{"id":"msg_ok","content":[{"type":"text","text":"refreshed"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":3}}"#.to_string(),
    ));

    let (base_url, handle) = spawn_mock_server(state.clone()).await;
    let dialect = TestDialect {
        supports_refresh: true,
        ..TestDialect::default()
    };
    let adapter = AnthropicMessagesAdapter::new(
        &base_url,
        dialect,
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();

    let resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/claude-haiku-5-5:generateContent".to_string(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(state.requests.lock().unwrap().len(), 2);
    assert_eq!(
        state.requests.lock().unwrap()[1]
            .0
            .get("x-api-key")
            .unwrap()
            .to_str()
            .unwrap(),
        "sk-ant-test-secret-refreshed"
    );
    handle.abort();

    // Instant-fail HTTPS server triggers pre-commit connect retry (2 TCP attempts).
    let (https_url, accepted, fail_handle) = spawn_instant_connect_fail_https_server().await;
    let fail_adapter = AnthropicMessagesAdapter::new(
        &https_url,
        TestDialect::default(),
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap()
    .with_connect_retry_delay(Duration::from_millis(5));
    let err = fail_adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/claude-haiku-5-5:generateContent".to_string(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: None,
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Upstream(_)));
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    fail_handle.abort();
}

#[test]
fn sse_concurrent_open_thinking_blocks_stream_and_emit_large_signature_and_reclaim_overwrites() {
    let mut sse = AnthropicSseTranslator::with_config(AnthropicTranslatorConfig::standard("Test"));
    let chunk_300k = "t".repeat(300 * 1024);

    // Block 0 opens with 300 KiB thinking.
    let start0 = format!(
        "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\"}}}}\n\n\
         event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"{chunk_300k}\"}}}}\n\n\
         event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"signature_delta\",\"signature\":\"sig0\"}}}}\n\n"
    );
    let frames0 = sse.push_chunk(start0.as_bytes()).unwrap();
    assert!(!frames0.is_empty(), "visible thinking still streams");

    // Block 1 opens concurrently with 300 KiB redacted_thinking -> aggregate 600 KiB > 512 KiB.
    let start1 = format!(
        "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"redacted_thinking\",\"data\":\"{chunk_300k}\"}}}}\n\n"
    );
    sse.push_chunk(start1.as_bytes()).unwrap();

    // Stop blocks + text + message_stop: visible text arrives AND large thoughtSignature is emitted.
    let tail = concat!(
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let mut frames = sse.push_chunk(tail.as_bytes()).unwrap();
    frames.extend(sse.finish().unwrap());
    let serialized = serde_json::to_string(&frames).unwrap();
    assert!(serialized.contains("\"text\":\"done\""), "{serialized}");
    let emitted_sig = frames
        .iter()
        .find_map(|frame| {
            frame
                .pointer("/candidates/0/content/parts/0/thoughtSignature")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .expect("large concurrent thinking blocks must still emit thoughtSignature");
    assert!(emitted_sig.len() > 512 * 1024);
    let decoded =
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &emitted_sig)
            .unwrap();
    assert_eq!(
        decoded,
        vec![
            AnthropicThinkingBlock::Thinking {
                thinking: chunk_300k.clone(),
                signature: "sig0".to_string(),
            },
            AnthropicThinkingBlock::RedactedThinking { data: chunk_300k },
        ]
    );

    // Overwriting an open tool_use index reclaims its tool_args_bytes budget.
    let mut sse_overwrite = AnthropicSseTranslator::with_config_and_limits(
        AnthropicTranslatorConfig::standard("Test"),
        DEFAULT_MAX_MESSAGES_SSE_EVENT_BYTES,
        1024,
    );
    let big_val = "x".repeat(900);
    let overwrite_stream = format!(
        "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"fn_a\",\"input\":{{\"k\":\"{big_val}\"}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"replaced\"}}}}\n\n\
         event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"t2\",\"name\":\"fn_b\",\"input\":{{\"k\":\"{big_val}\"}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":2,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"t3\",\"name\":\"fn_c\",\"input\":{{\"k\":\"{big_val}\"}}}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    sse_overwrite
        .push_chunk(overwrite_stream.as_bytes())
        .expect("reclaimed overwritten tool_use must leave room for two new 900B tool calls under 2048B total cap");
}

#[test]
fn sse_tool_use_non_object_input_fails_closed() {
    let mut sse = AnthropicSseTranslator::with_config(AnthropicTranslatorConfig::standard("Test"));
    let bad_event = concat!(
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"lookup\",\"input\":\"{\\\"a\\\":1}\"}}\n\n"
    );
    let err = sse.push_chunk(bad_event.as_bytes()).unwrap_err();
    assert!(
        matches!(err, ProviderError::Upstream(ref msg) if msg.contains("must be a JSON object")),
        "expected Upstream error for non-object SSE tool_use.input, got {err:?}"
    );
}

#[test]
fn inbound_function_call_invalid_name_fails_closed() {
    let dialect = TestDialect::default();
    let resolved = resolved_with(claude_haiku_caps(), None);
    for bad_name in ["bad.tool name", &"a".repeat(65)] {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "hi" }] },
                { "role": "model", "parts": [{ "functionCall": { "id": "c1", "name": bad_name, "args": {} } }] },
                { "role": "user", "parts": [{ "functionResponse": { "id": "c1", "name": bad_name, "response": {} } }] }
            ]
        });
        let err = translate_gemini_to_messages_request(
            &dialect,
            &resolved,
            &serde_json::to_vec(&body).unwrap(),
            false,
        )
        .unwrap_err();
        assert!(
            matches!(err, ProviderError::InvalidRequest(ref msg) if msg.contains("functionCall name")),
            "expected InvalidRequest for {bad_name:?}, got {err:?}"
        );
    }
}

#[test]
fn unfit_budget_thinking_drops_before_tool_choice_guard_preserving_forced_tool() {
    let dialect = TestDialect::default();
    let caps = AnthropicModelCapabilities {
        max_output_tokens: 131_072,
        reasoning_supported: true,
        reasoning_toggle: false,
        reasoning_budget_supported: true,
        reasoning_budget_max: Some(131_072),
        efforts: vec!["low", "high"],
        tool_choices: Some(vec!["auto", "none", "tool"]),
        strict_thinking_tool_chain: true,
        ..AnthropicModelCapabilities::default()
    };
    let resolved = resolved_with(caps, None);
    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "lookup x" }] }],
        "generationConfig": {
            "maxOutputTokens": 1500,
            "thinkingConfig": { "thinkingBudget": 4096 }
        },
        "tools": [{
            "functionDeclarations": [{
                "name": "lookup",
                "parameters": { "type": "OBJECT", "properties": { "q": { "type": "STRING" } } }
            }]
        }],
        "toolConfig": {
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["lookup"]
            }
        }
    });
    let translated = translate_gemini_to_messages_request(
        &dialect,
        &resolved,
        &serde_json::to_vec(&body).unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(translated["max_tokens"], 1500);
    assert!(translated.get("thinking").is_none());
    assert_eq!(
        translated["tool_choice"],
        json!({ "type": "tool", "name": "lookup" })
    );
}

#[test]
fn sse_and_unary_tool_use_enforce_identifier_and_size_limits() {
    let config = AnthropicTranslatorConfig::standard("TestAnthropic");

    // 1. Invalid tool_use.name in SSE and unary fails closed with ProviderError::Upstream.
    for bad_name in ["bad tool!", &"n".repeat(65), ""] {
        let mut sse = AnthropicSseTranslator::with_config(config.clone());
        let sse_event = serde_json::to_string(&json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "tool_use", "id": "toolu_1", "name": bad_name, "input": {} }
        }))
        .unwrap();
        let frame = format!("event: content_block_start\ndata: {sse_event}\n\n");
        let sse_err = sse.push_chunk(frame.as_bytes()).unwrap_err();
        assert!(
            matches!(sse_err, ProviderError::Upstream(_)),
            "expected Upstream for SSE bad name {bad_name:?}, got {sse_err:?}"
        );

        let unary_body = serde_json::to_vec(&json!({
            "id": "msg_bad_name",
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "tool_use", "id": "toolu_1", "name": bad_name, "input": {} }],
            "stop_reason": "tool_use"
        }))
        .unwrap();
        let unary_err = translate_messages_unary_response(&config, &unary_body, None).unwrap_err();
        assert!(
            matches!(unary_err, ProviderError::Upstream(_)),
            "expected Upstream for unary bad name {bad_name:?}, got {unary_err:?}"
        );
    }

    // 2. SSE and unary id > 256 B fail closed.
    let long_id = "i".repeat(257);
    let mut sse_long_id = AnthropicSseTranslator::with_config(config.clone());
    let sse_id_frame = format!(
        "event: content_block_start\ndata: {}\n\n",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "tool_use", "id": long_id, "name": "lookup", "input": {} }
        })
    );
    assert!(matches!(
        sse_long_id.push_chunk(sse_id_frame.as_bytes()).unwrap_err(),
        ProviderError::Upstream(ref msg) if msg.contains("tool call id")
    ));

    let bad_id_body = serde_json::to_vec(&json!({
        "id": "msg_long_id",
        "type": "message",
        "role": "assistant",
        "content": [{ "type": "tool_use", "id": long_id, "name": "lookup", "input": {} }],
        "stop_reason": "tool_use"
    }))
    .unwrap();
    let err_id = translate_messages_unary_response(&config, &bad_id_body, None).unwrap_err();
    assert!(
        matches!(err_id, ProviderError::Upstream(ref msg) if msg.contains("tool call id")),
        "expected tool call id limit error, got {err_id:?}"
    );

    // 3. SSE and unary name > 1024 B fail closed with size limit error.
    let long_name = "n".repeat(1025);
    let mut sse_long_name = AnthropicSseTranslator::with_config(config.clone());
    let sse_name_frame = format!(
        "event: content_block_start\ndata: {}\n\n",
        json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": { "type": "tool_use", "id": "t1", "name": long_name, "input": {} }
        })
    );
    assert!(matches!(
        sse_long_name.push_chunk(sse_name_frame.as_bytes()).unwrap_err(),
        ProviderError::Upstream(ref msg) if msg.contains("tool call name")
    ));

    let bad_name_body = serde_json::to_vec(&json!({
        "id": "msg_long_name",
        "type": "message",
        "role": "assistant",
        "content": [{ "type": "tool_use", "id": "t1", "name": long_name, "input": {} }],
        "stop_reason": "tool_use"
    }))
    .unwrap();
    let err_name = translate_messages_unary_response(&config, &bad_name_body, None).unwrap_err();
    assert!(
        matches!(err_name, ProviderError::Upstream(ref msg) if msg.contains("tool call name")),
        "expected tool call name limit error, got {err_name:?}"
    );

    // 4. Unary cumulative tool_use input > 4 MiB across multiple calls (each < 2 MiB) fails closed.
    let payload_1_5m = "a".repeat(1_500_000);
    let cumulative_body = serde_json::to_vec(&json!({
        "id": "msg_cum_args",
        "type": "message",
        "role": "assistant",
        "content": [
            { "type": "tool_use", "id": "t1", "name": "lookup", "input": { "d": payload_1_5m } },
            { "type": "tool_use", "id": "t2", "name": "lookup", "input": { "d": payload_1_5m } },
            { "type": "tool_use", "id": "t3", "name": "lookup", "input": { "d": payload_1_5m } }
        ],
        "stop_reason": "tool_use"
    }))
    .unwrap();
    let err_cum = translate_messages_unary_response(&config, &cumulative_body, None).unwrap_err();
    assert!(
        matches!(err_cum, ProviderError::Upstream(ref msg) if msg.contains("maximum size limit")),
        "expected cumulative tool_use input limit error, got {err_cum:?}"
    );
}

#[test]
fn trailing_tool_chain_disables_thinking_before_tool_choice_guard_preserving_forced_tool() {
    let dialect = TestDialect::default();
    let caps = AnthropicModelCapabilities {
        max_output_tokens: 131_072,
        reasoning_supported: true,
        reasoning_toggle: false,
        reasoning_budget_supported: true,
        reasoning_budget_max: Some(131_072),
        efforts: vec!["low", "high"],
        tool_choices: Some(vec!["auto", "none", "tool"]),
        strict_thinking_tool_chain: true,
        ..AnthropicModelCapabilities::default()
    };
    let resolved = resolved_with(caps, None);
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "lookup x" }] },
            { "role": "model", "parts": [{ "functionCall": { "id": "call_1", "name": "lookup", "args": { "q": "x" } } }] },
            { "role": "user", "parts": [{ "functionResponse": { "id": "call_1", "name": "lookup", "response": { "ok": true } } }] }
        ],
        "generationConfig": {
            "thinkingConfig": { "thinkingBudget": 4096 }
        },
        "tools": [{
            "functionDeclarations": [{
                "name": "lookup",
                "parameters": { "type": "OBJECT", "properties": { "q": { "type": "STRING" } } }
            }]
        }],
        "toolConfig": {
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["lookup"]
            }
        }
    });
    let translated = translate_gemini_to_messages_request(
        &dialect,
        &resolved,
        &serde_json::to_vec(&body).unwrap(),
        false,
    )
    .unwrap();
    assert!(
        translated.get("thinking").is_none(),
        "trailing tool chain without thinking block must omit thinking when toggle=false"
    );
    assert_eq!(
        translated["tool_choice"],
        json!({ "type": "tool", "name": "lookup" }),
        "forced tool_choice must be preserved when trailing tool chain already dropped thinking"
    );
}

#[test]
fn stale_pending_by_name_cleared_across_turns_and_inline_lifted_responses() {
    let dialect = TestDialect::default();
    let resolved = resolved_with(claude_haiku_caps(), None);

    // 1. Unanswered ID-less functionCall("search") in turn 1 is cleared when turn 3 starts
    // after user turn 2, so turn 4's ID-less functionResponse("search") binds to turn 3.
    let cross_turn_req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "find A" }] },
            { "role": "model", "parts": [{ "functionCall": { "name": "search", "args": { "q": "A" } } }] },
            { "role": "user", "parts": [{ "text": "actually find B" }] },
            { "role": "model", "parts": [{ "functionCall": { "name": "search", "args": { "q": "B" } } }] },
            { "role": "user", "parts": [{ "functionResponse": { "name": "search", "response": { "hit": "B" } } }] }
        ]
    }))
    .unwrap();
    let out =
        translate_gemini_to_messages_request(&dialect, &resolved, &cross_turn_req, false).unwrap();
    let msgs = out["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 5);
    let turn1_call_id = msgs[1]["content"][0]["id"].as_str().unwrap();
    let turn3_call_id = msgs[3]["content"][0]["id"].as_str().unwrap();
    assert_ne!(turn1_call_id, turn3_call_id);
    // Turn 2 user gets synthetic is_error for unanswered turn 1 call.
    assert_eq!(msgs[2]["content"][0]["tool_use_id"], turn1_call_id);
    assert_eq!(msgs[2]["content"][0]["is_error"], true);
    // Turn 4 user gets real result correlated to turn 3 call.
    assert_eq!(msgs[4]["content"].as_array().unwrap().len(), 1);
    assert_eq!(msgs[4]["content"][0]["tool_use_id"], turn3_call_id);
    assert!(msgs[4]["content"][0].get("is_error").is_none());

    // 2. Inline functionResponse in the same model turn resolves preceding calls, consecutive
    // model turns without an intervening user turn still resolve, and a lifted response clears
    // stale pending entries before a subsequent functionCall in the same model turn.
    let inline_and_consecutive_req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "go" }] },
            { "role": "model", "parts": [
                { "functionCall": { "name": "search", "args": { "q": "stale" } } },
                { "functionCall": { "name": "other", "args": { "q": "1" } } },
                { "functionResponse": { "name": "other", "response": { "ok": 1 } } },
                { "functionCall": { "name": "search", "args": { "q": "fresh" } } }
            ]},
            { "role": "model", "parts": [
                { "functionResponse": { "name": "search", "response": { "hit": "fresh" } } }
            ]}
        ]
    }))
    .unwrap();
    let out2 = translate_gemini_to_messages_request(
        &dialect,
        &resolved,
        &inline_and_consecutive_req,
        false,
    )
    .unwrap();
    let msgs2 = out2["messages"].as_array().unwrap();
    assert_eq!(msgs2.len(), 5);
    let stale_id = msgs2[1]["content"][0]["id"].as_str().unwrap();
    let other_id = msgs2[1]["content"][1]["id"].as_str().unwrap();
    let fresh_id = msgs2[3]["content"][0]["id"].as_str().unwrap();
    // Lifted User message after first model segment has real result for `other` + synthetic error for stale `search`.
    let u2 = msgs2[2]["content"].as_array().unwrap();
    assert_eq!(u2.len(), 2);
    assert_eq!(u2[0]["tool_use_id"], other_id);
    assert!(u2[0].get("is_error").is_none());
    assert_eq!(u2[1]["tool_use_id"], stale_id);
    assert_eq!(u2[1]["is_error"], true);
    // Turn 2 (consecutive model turn) resolves `fresh` rather than `stale`.
    let u4 = msgs2[4]["content"].as_array().unwrap();
    assert_eq!(u4.len(), 1);
    assert_eq!(u4[0]["tool_use_id"], fresh_id);
    assert!(u4[0].get("is_error").is_none());
}

#[test]
fn duplicate_tool_use_ids_in_one_assistant_turn_emit_single_synthetic_result() {
    let dialect = TestDialect::default();
    let resolved = resolved_with(claude_haiku_caps(), None);
    let body = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "run" }] },
            { "role": "model", "parts": [
                { "functionCall": { "id": "dup_call", "name": "lookup", "args": { "q": "1" } } },
                { "functionCall": { "id": "dup_call", "name": "lookup", "args": { "q": "2" } } }
            ]}
        ]
    }))
    .unwrap();
    let out = translate_gemini_to_messages_request(&dialect, &resolved, &body, false).unwrap();
    let msgs = out["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    let synthetic_results = msgs[2]["content"].as_array().unwrap();
    assert_eq!(synthetic_results.len(), 1);
    assert_eq!(synthetic_results[0]["tool_use_id"], "dup_call");
    assert_eq!(synthetic_results[0]["is_error"], true);
}

#[test]
fn inline_data_unpadded_base64_is_padded_before_emitting() {
    let dialect = TestDialect::default();
    let resolved = resolved_with(claude_haiku_caps(), None);
    let unpadded_png = STANDARD_NO_PAD.encode(b"png-byte"); // 8 bytes -> 11 chars (needs '=')
    let unpadded_pdf = STANDARD_NO_PAD.encode(b"pdf-data-1"); // 10 bytes -> 14 chars (needs '==')
    assert!(!unpadded_png.ends_with('='));
    assert!(!unpadded_pdf.ends_with('='));

    let body = serde_json::to_vec(&json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "inlineData": { "mimeType": "image/png", "data": unpadded_png } },
                { "inlineData": { "mimeType": "application/pdf", "data": unpadded_pdf } }
            ]
        }]
    }))
    .unwrap();
    let out = translate_gemini_to_messages_request(&dialect, &resolved, &body, false).unwrap();
    let content = out["messages"][0]["content"].as_array().unwrap();
    let emitted_png = content[0]["source"]["data"].as_str().unwrap();
    let emitted_pdf = content[1]["source"]["data"].as_str().unwrap();
    assert_eq!(emitted_png.len() % 4, 0);
    assert_eq!(emitted_pdf.len() % 4, 0);
    assert!(emitted_png.ends_with('='));
    assert!(emitted_pdf.ends_with("=="));
    assert_eq!(STANDARD.decode(emitted_png).unwrap(), b"png-byte");
    assert_eq!(STANDARD.decode(emitted_pdf).unwrap(), b"pdf-data-1");
}

#[test]
fn sse_overwriting_tool_use_reclaims_old_bytes_before_budget_check() {
    let mut sse = AnthropicSseTranslator::with_config_and_limits(
        AnthropicTranslatorConfig::standard("Test"),
        DEFAULT_MAX_MESSAGES_SSE_EVENT_BYTES,
        1024,
    );
    let big_val = "x".repeat(900);
    let stream = format!(
        "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"fn_a\",\"input\":{{\"k\":\"{big_val}\"}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"t2\",\"name\":\"fn_b\",\"input\":{{\"k\":\"{big_val}\"}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"t3\",\"name\":\"fn_c\",\"input\":{{\"k\":\"{big_val}\"}}}}}}\n\n\
         event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    let mut frames = sse
        .push_chunk(stream.as_bytes())
        .expect("reclaiming overwritten index 0 tool_use before check_args_budget must succeed");
    frames.extend(sse.finish().unwrap());
    let serialized = serde_json::to_string(&frames).unwrap();
    assert!(serialized.contains("\"name\":\"fn_c\""), "{serialized}");
    assert!(serialized.contains("\"name\":\"fn_b\""), "{serialized}");
    assert!(!serialized.contains("\"name\":\"fn_a\""), "{serialized}");
}

#[test]
fn routing_effort_off_on_and_canonical_paths() {
    let dialect = TestDialect::default();
    let with_high_cfg = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH", "includeThoughts": true } }
    }))
    .unwrap();
    let plain = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }]
    }))
    .unwrap();

    // `Some(RoutingEffort::Off)` forces Disabled, overriding `thinkingConfig`.
    let off_out = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), Some(RoutingEffort::Off)),
        &with_high_cfg,
        true,
    )
    .unwrap();
    assert_eq!(off_out["thinking"], json!({ "type": "disabled" }));
    assert!(off_out.get("output_config").is_none());

    // `Some(RoutingEffort::On)` falls through to `thinkingConfig` and is never treated as `Off`.
    let on_with_cfg = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), Some(RoutingEffort::On)),
        &with_high_cfg,
        true,
    )
    .unwrap();
    assert_eq!(
        on_with_cfg["thinking"],
        json!({ "type": "adaptive", "display": "summarized" })
    );
    assert_eq!(on_with_cfg["output_config"], json!({ "effort": "high" }));

    let on_plain = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), Some(RoutingEffort::On)),
        &plain,
        true,
    )
    .unwrap();
    assert!(on_plain.get("thinking").is_none());

    // `None` falls through to `thinkingConfig`.
    let none_with_cfg = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &with_high_cfg,
        true,
    )
    .unwrap();
    assert_eq!(none_with_cfg["output_config"], json!({ "effort": "high" }));

    // `Minimal..=Max` maps to explicit effort.
    for (eff, expected) in [
        (RoutingEffort::Minimal, "low"),
        (RoutingEffort::Low, "low"),
        (RoutingEffort::Medium, "medium"),
        (RoutingEffort::High, "high"),
        (RoutingEffort::XHigh, "xhigh"),
        (RoutingEffort::Max, "max"),
    ] {
        let out = translate_gemini_to_messages_request(
            &dialect,
            &resolved_with(claude_haiku_caps(), Some(eff)),
            &plain,
            true,
        )
        .unwrap();
        assert_eq!(out["output_config"], json!({ "effort": expected }));
    }

    // `parse_gemini_messages_path` accepts canonical `ocgo--<escaped>[~e<effort>]` verbatim.
    for slug in [
        "ocgo--claude-haiku-5-5~ehigh",
        "ocgo--claude-haiku-5-5~eoff",
        "ocgo--claude-haiku-5-5~eon",
        "ocgo--qwen4-max",
        "ocgo--vendor_1.0~smodel~cfree",
    ] {
        let (parsed, streaming) = parse_gemini_messages_path(&format!(
            "/v1beta/models/{slug}:streamGenerateContent?alt=sse"
        ))
        .unwrap();
        assert_eq!(parsed, slug);
        assert!(streaming);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_aborted_sse_before_message_stop_yields_upstream_error() {
    let state = CapturedUpstream::default();
    let truncated_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_trunc\",\"usage\":{\"input_tokens\":10,\"cache_creation_input_tokens\":50,\"cache_read_input_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
    );
    state.responses.lock().unwrap().push((
        StatusCode::OK,
        vec![("content-type", "text/event-stream")],
        truncated_sse.to_string(),
    ));

    let (base_url, handle) = spawn_mock_server(state).await;
    let adapter = AnthropicMessagesAdapter::new(
        &base_url,
        TestDialect::default(),
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();

    let resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/claude-haiku-5-5:streamGenerateContent?alt=sse".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();

    let mut saw_error = false;
    let mut emitted_usage = false;
    let mut stream = resp.stream;
    while let Some(item) = stream.next().await {
        match item {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if text.contains("usageMetadata") {
                    emitted_usage = true;
                }
            }
            Err(err) => {
                assert!(matches!(err, ProviderError::Upstream(_)), "{err:?}");
                saw_error = true;
            }
        }
    }
    assert!(
        saw_error,
        "truncated SSE stream must yield ProviderError::Upstream"
    );
    assert!(
        !emitted_usage,
        "truncated SSE stream must never emit usageMetadata"
    );
    handle.abort();
}

#[test]
fn sse_malformed_json_data_fails_closed() {
    let config = AnthropicTranslatorConfig::standard("TestAnthropic");
    let mut sse = AnthropicSseTranslator::with_config(config);
    let err = sse
        .push_chunk(b"event: content_block_delta\ndata: {not-valid-json secret-payload\n\n")
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Upstream(ref msg) if msg.contains("malformed JSON")),
        "expected Upstream malformed JSON error, got {err:?}"
    );
    assert!(!err.to_string().contains("secret-payload"));
}

#[test]
fn sse_line_event_byte_caps_and_oversized_comment_discard() {
    let config = AnthropicTranslatorConfig::standard("TestAnthropic");

    // 1. Oversized `:` comment (with leading UTF-8 BOM) > max_event_bytes is discarded cleanly.
    let mut sse_comment = AnthropicSseTranslator::with_config_and_limits(config.clone(), 256, 1024);
    let mut with_big_comment = Vec::from([0xEF, 0xBB, 0xBF]);
    with_big_comment.extend_from_slice(b":");
    with_big_comment.extend_from_slice(&vec![b'c'; 512]);
    with_big_comment.extend_from_slice(
        b"\nevent: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let mut chunks = sse_comment.push_chunk(&with_big_comment).unwrap();
    chunks.extend(sse_comment.finish().unwrap());
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0]["candidates"][0]["finishReason"], "STOP");

    // 2. Oversized non-comment SSE line > max_event_bytes fails closed.
    let mut sse_line = AnthropicSseTranslator::with_config_and_limits(config.clone(), 256, 1024);
    let big_line = format!("data: {{\"text\":\"{}\"}}\n\n", "a".repeat(300));
    let line_err = sse_line.push_chunk(big_line.as_bytes()).unwrap_err();
    assert!(
        matches!(line_err, ProviderError::Upstream(ref msg) if msg.contains("SSE line exceeded maximum size limit")),
        "expected SSE line size limit error, got {line_err:?}"
    );

    // 3. Multi-line `data:` event exceeding max_event_bytes fails closed.
    let mut sse_event = AnthropicSseTranslator::with_config_and_limits(config, 256, 1024);
    let part = "b".repeat(150);
    let multi_line_event = format!("data: {part}\ndata: {part}\n\n");
    let event_err = sse_event
        .push_chunk(multi_line_event.as_bytes())
        .unwrap_err();
    assert!(
        matches!(event_err, ProviderError::Upstream(ref msg) if msg.contains("SSE event exceeded maximum size limit")),
        "expected SSE event size limit error, got {event_err:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_inline_media_caps_and_adapter_unary_response_cap() {
    let dialect = TestDialect::default();
    let resolved = resolved_with(claude_haiku_caps(), None);

    // 1. Per-part inline image cap (> 10 MiB base64).
    let oversized_img = "A".repeat(10 * 1024 * 1024 + 4);
    let img_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "inlineData": { "mimeType": "image/png", "data": oversized_img } }] }]
    }))
    .unwrap();
    let img_err =
        translate_gemini_to_messages_request(&dialect, &resolved, &img_req, false).unwrap_err();
    assert!(
        matches!(img_err, ProviderError::InvalidRequest(ref msg) if msg.contains("exceeds maximum size limit")),
        "expected image cap error, got {img_err:?}"
    );

    // 2. Per-part inline PDF cap (> 45 MiB base64).
    let oversized_pdf = "A".repeat(45 * 1024 * 1024 + 4);
    let pdf_req = serde_json::to_vec(&json!({
        "contents": [{ "role": "user", "parts": [{ "inlineData": { "mimeType": "application/pdf", "data": oversized_pdf } }] }]
    }))
    .unwrap();
    let pdf_err =
        translate_gemini_to_messages_request(&dialect, &resolved, &pdf_req, false).unwrap_err();
    assert!(
        matches!(pdf_err, ProviderError::InvalidRequest(ref msg) if msg.contains("exceeds maximum size limit")),
        "expected PDF cap error, got {pdf_err:?}"
    );

    // 3. Aggregate inline payload cap (40 MiB PDF + 9 MiB image = 49 MiB > 48 MiB).
    let pdf_40m = "A".repeat(40 * 1024 * 1024);
    let img_9m = "A".repeat(9 * 1024 * 1024);
    let total_req = serde_json::to_vec(&json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "inlineData": { "mimeType": "application/pdf", "data": pdf_40m } },
                { "inlineData": { "mimeType": "image/png", "data": img_9m } }
            ]
        }]
    }))
    .unwrap();
    let total_err =
        translate_gemini_to_messages_request(&dialect, &resolved, &total_req, false).unwrap_err();
    assert!(
        matches!(total_err, ProviderError::InvalidRequest(ref msg) if msg.contains("total inlineData payload exceeds maximum size limit")),
        "expected aggregate inline cap error, got {total_err:?}"
    );

    // 4. Unary response byte cap (`DEFAULT_MAX_UNARY_RESPONSE_BYTES` in `adapter.rs`).
    let state = CapturedUpstream::default();
    let oversized_unary = format!(
        "{{\"id\":\"m1\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}",
        "x".repeat(DEFAULT_MAX_UNARY_RESPONSE_BYTES)
    );
    state.responses.lock().unwrap().push((
        StatusCode::OK,
        vec![("content-type", "application/json")],
        oversized_unary,
    ));

    let (base_url, handle) = spawn_mock_server(state).await;
    let adapter = AnthropicMessagesAdapter::new(
        &base_url,
        dialect,
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();

    let unary_err = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/claude-haiku-5-5:generateContent".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(unary_err, ProviderError::Upstream(ref msg) if msg.contains("exceeded size limit")),
        "expected unary size limit error, got {unary_err:?}"
    );
    handle.abort();
}

#[test]
fn clamp_anthropic_tool_choice_none_with_tool_history_preserves_tools_and_rewrites_to_auto() {
    let dialect = TestDialect::default();
    let req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "call t1" }] },
            { "role": "model", "parts": [{ "functionCall": { "id": "c1", "name": "t1", "args": {} } }] },
            { "role": "user", "parts": [{ "functionResponse": { "id": "c1", "name": "t1", "response": { "ok": true } } }] }
        ],
        "tools": [{
            "functionDeclarations": [
                { "name": "t1", "parameters": { "type": "OBJECT" } }
            ]
        }],
        "toolConfig": { "functionCallingConfig": { "mode": "NONE" } }
    }))
    .unwrap();

    // `minimax_toggle_caps()` supports only `["auto"]` (no `"none"`). With tool history present,
    // `tools` MUST be preserved (for Anthropic tool_use/tool_result validity) and `tool_choice`
    // rewritten to `{ "type": "auto" }`.
    let out = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(minimax_toggle_caps(), None),
        &req,
        false,
    )
    .unwrap();
    assert_eq!(out["tools"].as_array().map(Vec::len), Some(1));
    assert_eq!(out["tool_choice"], json!({ "type": "auto" }));

    // When neither `"none"` nor `"auto"` is supported with tool history present, `tools` stays
    // and `tool_choice` is removed cleanly.
    let mut body = json!({
        "messages": [
            { "role": "user", "content": [{ "type": "text", "text": "call t1" }] },
            { "role": "assistant", "content": [{ "type": "tool_use", "id": "c1", "name": "t1", "input": {} }] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "c1", "content": "{}" }] }
        ],
        "tools": [{ "name": "t1", "input_schema": { "type": "object" } }],
        "tool_choice": { "type": "none" }
    });
    clamp_anthropic_tool_choice(body.as_object_mut().unwrap(), Some(&["required"]));
    assert!(body.get("tools").is_some());
    assert!(body.get("tool_choice").is_none());
}

#[test]
fn strict_thinking_tool_chain_false_preserves_thinking_on_tool_result_turns() {
    let dialect = TestDialect::default();
    let req_with_tool_result = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "search" }] },
            { "role": "model", "parts": [{ "functionCall": { "id": "call_1", "name": "lookup", "args": { "q": "x" } } }] },
            { "role": "user", "parts": [{ "functionResponse": { "id": "call_1", "name": "lookup", "response": { "ok": true } } }] }
        ],
        "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
    }))
    .unwrap();

    // Non-Claude budget model (`strict_thinking_tool_chain: false`) keeps thinking enabled.
    let qwen_resolved = ResolvedMessagesModel {
        upstream_model: "qwen4-max".to_string(),
        canonical_model: "qwen4-max".to_string(),
        effort_override: None,
        caps: qwen_budget_caps(),
    };
    let out_qwen =
        translate_gemini_to_messages_request(&dialect, &qwen_resolved, &req_with_tool_result, true)
            .unwrap();
    assert_eq!(out_qwen["thinking"]["type"], "enabled");

    // Non-Claude adaptive model (`strict_thinking_tool_chain: false`) keeps adaptive thinking.
    let mut non_claude_adaptive = claude_haiku_caps();
    non_claude_adaptive.strict_thinking_tool_chain = false;
    let out_non_claude_adaptive = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(non_claude_adaptive, None),
        &req_with_tool_result,
        true,
    )
    .unwrap();
    assert_eq!(out_non_claude_adaptive["thinking"]["type"], "adaptive");

    // Claude model (`strict_thinking_tool_chain: true`) disables thinking on unsigned tool chain.
    let out_claude = translate_gemini_to_messages_request(
        &dialect,
        &resolved_with(claude_haiku_caps(), None),
        &req_with_tool_result,
        true,
    )
    .unwrap();
    assert_eq!(out_claude["thinking"], json!({ "type": "disabled" }));
}

#[test]
fn model_scoped_thought_signature_prefix_edge_cases_and_isolation() {
    // 1. Empty / whitespace-only inputs fail closed on both encode and decode.
    assert_eq!(
        scope_anthropic_thought_signature_prefix("", "claude-haiku-5-5"),
        ""
    );
    assert_eq!(
        scope_anthropic_thought_signature_prefix("   ", "claude-haiku-5-5"),
        ""
    );
    assert_eq!(
        scope_anthropic_thought_signature_prefix(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, ""),
        ""
    );
    assert_eq!(
        scope_anthropic_thought_signature_prefix(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, "   "),
        ""
    );
    let empty_cfg = AnthropicTranslatorConfig::standard("Test").with_upstream_model("  ");
    assert_eq!(empty_cfg.thought_signature_prefix, "");
    let blocks = vec![AnthropicThinkingBlock::Thinking {
        thinking: "plan".to_string(),
        signature: "sig-1".to_string(),
    }];
    assert_eq!(encode_anthropic_thinking_signature("", &blocks), None);
    let raw_unscoped =
        encode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &blocks).unwrap();
    assert_eq!(decode_anthropic_thinking_signature("", &raw_unscoped), None);

    // 2. Colon ambiguity check: `qwen4-max:free` vs `qwen4-max` and adversarial `:[]`.
    let qwen_prefix =
        scope_anthropic_thought_signature_prefix(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, "qwen4-max");
    let qwen_free_prefix = scope_anthropic_thought_signature_prefix(
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX,
        "qwen4-max:free",
    );
    let qwen_adv_prefix = scope_anthropic_thought_signature_prefix(
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX,
        "qwen4-max:[]",
    );
    assert_eq!(qwen_prefix, "agyc:anthropic:v1:qwen4-max:");
    assert_eq!(qwen_free_prefix, "agyc:anthropic:v1:qwen4-max:free:");
    let free_sig = encode_anthropic_thinking_signature(&qwen_free_prefix, &blocks).unwrap();
    let adv_sig = encode_anthropic_thinking_signature(&qwen_adv_prefix, &blocks).unwrap();
    assert_eq!(
        decode_anthropic_thinking_signature(&qwen_prefix, &free_sig),
        None
    );
    assert_eq!(
        decode_anthropic_thinking_signature(&qwen_prefix, &adv_sig),
        None
    );
    assert_eq!(
        decode_anthropic_thinking_signature(&qwen_free_prefix, &free_sig).unwrap(),
        blocks
    );

    // 3. Unscoped legacy `agyc:anthropic:v1:[...]` is rejected under any model-scoped prefix.
    assert_eq!(
        decode_anthropic_thinking_signature(&qwen_prefix, &raw_unscoped),
        None
    );

    // 4. Dialect/SSE/unary/request cross-model isolation.
    let dialect = TestDialect::default();
    let qwen_resolved = ResolvedMessagesModel {
        upstream_model: "qwen4-max".to_string(),
        canonical_model: "qwen4-max".to_string(),
        effort_override: None,
        caps: qwen_budget_caps(),
    };
    let haiku_resolved = resolved_with(claude_haiku_caps(), None);

    let mut qwen_sse = AnthropicSseTranslator::from_dialect(&dialect, &qwen_resolved);
    let sse_stream = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m_qwen\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"qwen thought\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"qwen_sig\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let mut sse_frames = qwen_sse.push_chunk(sse_stream.as_bytes()).unwrap();
    sse_frames.extend(qwen_sse.finish().unwrap());
    let sse_sig = sse_frames
        .iter()
        .find_map(|f| {
            f.pointer("/candidates/0/content/parts/0/thoughtSignature")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap();
    assert!(decode_anthropic_thinking_signature(&qwen_prefix, &sse_sig).is_some());

    let unary_cfg = dialect.translator_config_for_model("qwen4-max");
    let unary_body = serde_json::to_vec(&json!({
        "id": "m_qwen_u",
        "content": [
            { "type": "thinking", "thinking": "qwen unary", "signature": "qu_sig" },
            { "type": "text", "text": "done" }
        ],
        "stop_reason": "end_turn"
    }))
    .unwrap();
    let (_, unary_out) = translate_messages_unary_response(&unary_cfg, &unary_body, None).unwrap();
    let unary_sig = unary_out["candidates"][0]["content"]["parts"][1]["thoughtSignature"]
        .as_str()
        .unwrap();
    assert!(decode_anthropic_thinking_signature(&qwen_prefix, unary_sig).is_some());

    // Replaying qwen's signature to claude-haiku-5-5 drops the foreign thinking block.
    let replay_req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "hi" }] },
            { "role": "model", "parts": [
                { "thought": true, "text": "", "thoughtSignature": sse_sig },
                { "thought": true, "text": "", "thoughtSignature": unary_sig },
                { "text": "ok" }
            ]},
            { "role": "user", "parts": [{ "text": "next" }] }
        ]
    }))
    .unwrap();
    let out_haiku =
        translate_gemini_to_messages_request(&dialect, &haiku_resolved, &replay_req, true).unwrap();
    let haiku_assistant_blocks = out_haiku["messages"][1]["content"].as_array().unwrap();
    assert_eq!(haiku_assistant_blocks.len(), 1);
    assert_eq!(haiku_assistant_blocks[0]["type"], "text");

    // Replaying qwen's signature back to qwen4-max preserves both thinking blocks.
    let out_qwen =
        translate_gemini_to_messages_request(&dialect, &qwen_resolved, &replay_req, true).unwrap();
    let qwen_assistant_blocks = out_qwen["messages"][1]["content"].as_array().unwrap();
    assert_eq!(qwen_assistant_blocks[0]["type"], "thinking");
    assert_eq!(qwen_assistant_blocks[0]["signature"], "qwen_sig");
    assert_eq!(qwen_assistant_blocks[1]["type"], "thinking");
    assert_eq!(qwen_assistant_blocks[1]["signature"], "qu_sig");
    assert_eq!(qwen_assistant_blocks[2]["type"], "text");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adapter_streaming_and_unary_emit_model_scoped_thought_signatures() {
    let state = CapturedUpstream::default();
    let sse_resp = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":10}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"t\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"s1\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let unary_resp = serde_json::to_string(&json!({
        "id": "m2",
        "content": [
            { "type": "thinking", "thinking": "u", "signature": "s2" },
            { "type": "text", "text": "done" }
        ],
        "stop_reason": "end_turn",
        "usage": { "input_tokens": 5, "output_tokens": 3 }
    }))
    .unwrap();
    state.responses.lock().unwrap().push((
        StatusCode::OK,
        vec![("content-type", "text/event-stream")],
        sse_resp.to_string(),
    ));
    state.responses.lock().unwrap().push((
        StatusCode::OK,
        vec![("content-type", "application/json")],
        unary_resp,
    ));

    let (base_url, handle) = spawn_mock_server(state).await;
    let adapter = AnthropicMessagesAdapter::new(
        &base_url,
        TestDialect::default(),
        Duration::from_secs(5),
        Arc::new(WakeDetector::new()),
    )
    .unwrap();

    // Streaming for qwen4-max
    let stream_resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/qwen4-max:streamGenerateContent?alt=sse".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    let mut sse_bytes = Vec::new();
    let mut stream = stream_resp.stream;
    while let Some(chunk) = stream.next().await {
        sse_bytes.extend_from_slice(&chunk.unwrap());
    }
    let sse_text = String::from_utf8(sse_bytes).unwrap();
    let stream_sig = sse_text
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
        .find_map(|f| {
            f.pointer("/candidates/0/content/parts/0/thoughtSignature")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap();
    let qwen_prefix =
        scope_anthropic_thought_signature_prefix(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, "qwen4-max");
    assert!(decode_anthropic_thinking_signature(&qwen_prefix, &stream_sig).is_some());
    assert_eq!(
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, &stream_sig),
        None
    );

    // Unary for claude-haiku-5-5
    let unary_resp = adapter
        .forward_gemini(ForwardRequest {
            path_and_query: "/v1beta/models/claude-haiku-5-5:generateContent".into(),
            body: Bytes::from_static(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#),
            content_type: Some("application/json".into()),
            api_key_override: None,
            conversation_id: None,
        })
        .await
        .unwrap();
    let mut unary_bytes = Vec::new();
    let mut u_stream = unary_resp.stream;
    while let Some(chunk) = u_stream.next().await {
        unary_bytes.extend_from_slice(&chunk.unwrap());
    }
    let u_val: Value = serde_json::from_slice(&unary_bytes).unwrap();
    let u_sig = u_val["candidates"][0]["content"]["parts"][1]["thoughtSignature"]
        .as_str()
        .unwrap();
    let haiku_prefix = scope_anthropic_thought_signature_prefix(
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX,
        "claude-haiku-5-5",
    );
    assert!(decode_anthropic_thinking_signature(&haiku_prefix, u_sig).is_some());
    assert_eq!(
        decode_anthropic_thinking_signature(&qwen_prefix, u_sig),
        None
    );

    handle.abort();
}

#[test]
fn sse_message_stop_splits_large_thinking_only_carrier_from_compact_usage_frame() {
    let mut sse = AnthropicSseTranslator::with_config(AnthropicTranslatorConfig::standard("Test"));
    // Build a 1.7 MiB thinking block (> 2 MiB after base64 + JSON envelope) with max_tokens stop.
    let huge_thinking = "t".repeat(1_700_000);
    let sse_stream = format!(
        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m_max\",\"usage\":{{\"input_tokens\":100}}}}}}\n\n\
         event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\"}}}}\n\n\
         event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"{huge_thinking}\"}}}}\n\n\
         event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"signature_delta\",\"signature\":\"sig_max\"}}}}\n\n\
         event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"max_tokens\"}},\"usage\":{{\"output_tokens\":500,\"output_tokens_details\":{{\"thinking_tokens\":500}}}}}}\n\n\
         event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
    );
    let mut frames = sse.push_chunk(sse_stream.as_bytes()).unwrap();
    frames.extend(sse.finish().unwrap());
    assert_eq!(frames.len(), 3);

    // Frame 0: visible thought delta.
    assert_eq!(
        frames[0]["candidates"][0]["content"]["parts"][0]["thought"],
        true
    );
    // Frame 1: standalone > 2 MiB thoughtSignature carrier (no usageMetadata).
    assert!(frames[1].get("usageMetadata").is_none());
    let carrier_bytes = serde_json::to_vec(&frames[1]).unwrap();
    assert!(carrier_bytes.len() > DEFAULT_MAX_MESSAGES_SSE_EVENT_BYTES);
    let sig = frames[1]["candidates"][0]["content"]["parts"][0]["thoughtSignature"]
        .as_str()
        .unwrap();
    let decoded =
        decode_anthropic_thinking_signature(ANTHROPIC_THOUGHT_SIGNATURE_PREFIX, sig).unwrap();
    assert_eq!(decoded.len(), 1);

    // Frame 2: compact terminal frame carrying finishReason + usageMetadata (well under 2 MiB).
    let terminal_bytes = serde_json::to_vec(&frames[2]).unwrap();
    assert!(terminal_bytes.len() < 1024);
    assert_eq!(frames[2]["candidates"][0]["finishReason"], "MAX_TOKENS");
    assert!(frames[2]["candidates"][0].get("content").is_none());
    assert_eq!(frames[2]["usageMetadata"]["promptTokenCount"], 100);
    assert_eq!(frames[2]["usageMetadata"]["thoughtsTokenCount"], 500);
}

#[test]
fn request_partition_assistant_blocks_preserves_many_and_large_blocks_with_fnv1a_dedup() {
    let dialect = TestDialect::default();
    let haiku_resolved = resolved_with(claude_haiku_caps(), None);
    let haiku_prefix = scope_anthropic_thought_signature_prefix(
        ANTHROPIC_THOUGHT_SIGNATURE_PREFIX,
        "claude-haiku-5-5",
    );

    // 70 distinct thinking blocks totaling > 512 KiB, plus one duplicate signature.
    let chunk = "r".repeat(9 * 1024);
    let blocks: Vec<AnthropicThinkingBlock> = (0..70)
        .map(|i| AnthropicThinkingBlock::Thinking {
            thinking: format!("{i}:{chunk}"),
            signature: format!("sig-{i}"),
        })
        .collect();
    let big_sig = encode_anthropic_thinking_signature(&haiku_prefix, &blocks).unwrap();
    assert!(big_sig.len() > 512 * 1024);

    let req = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "go" }] },
            { "role": "model", "parts": [
                { "text": "visible" },
                { "thought": true, "text": "", "thoughtSignature": big_sig },
                { "thought": true, "text": "", "thoughtSignature": big_sig }
            ]},
            { "role": "user", "parts": [{ "text": "next" }] }
        ]
    }))
    .unwrap();
    let out = translate_gemini_to_messages_request(&dialect, &haiku_resolved, &req, false).unwrap();
    let assistant_content = out["messages"][1]["content"].as_array().unwrap();
    // 70 deduplicated thinking blocks + 1 text block = 71 (not capped at 64 or 512 KiB).
    assert_eq!(assistant_content.len(), 71);
    assert_eq!(assistant_content[0]["type"], "thinking");
    assert_eq!(assistant_content[69]["type"], "thinking");
    assert_eq!(assistant_content[70]["type"], "text");
}
