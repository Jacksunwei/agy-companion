use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;

use super::*;
use crate::ProviderError;

#[test]
fn translates_instructions_defaults_store_stream_and_omits_sampling_params() {
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "hello" }] }
        ],
        "generationConfig": {
            "temperature": 0.7,
            "topP": 0.9,
            "topK": 40,
            "maxOutputTokens": 4096,
            "stopSequences": ["END"]
        }
    });

    let out = translate_gemini_to_codex_request("gpt-6.2-sol", body.to_string().as_bytes())
        .expect("translate minimal");
    assert_eq!(out["model"], "gpt-6.2-sol");
    assert_eq!(out["instructions"], DEFAULT_CODEX_INSTRUCTIONS);
    assert_eq!(out["store"], false);
    assert_eq!(out["stream"], true);
    assert!(out.get("temperature").is_none());
    assert!(out.get("topP").is_none());
    assert!(out.get("top_p").is_none());
    assert!(out.get("maxOutputTokens").is_none());
    assert!(out.get("max_output_tokens").is_none());
    assert!(out.get("stopSequences").is_none());

    // Blank systemInstruction falls back to default instructions.
    let blank_sys = json!({
        "systemInstruction": { "parts": [{ "text": "   \n\t  " }] },
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
    });
    let out_blank =
        translate_gemini_to_codex_request("gpt-6.2-astra", blank_sys.to_string().as_bytes())
            .expect("blank sys fallback");
    assert_eq!(out_blank["instructions"], DEFAULT_CODEX_INSTRUCTIONS);

    // Multi-part systemInstruction joins with \n\n and is emitted as input[0] role="developer"
    // while keeping top-level `instructions` constant so Codex backend prefix caching hits.
    let multi_sys = json!({
        "systemInstruction": {
            "parts": [
                { "text": "Rule one." },
                { "text": "Rule two." }
            ]
        },
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
    });
    let out_multi =
        translate_gemini_to_codex_request("gpt-6.2-astra", multi_sys.to_string().as_bytes())
            .expect("multi sys");
    assert_eq!(out_multi["instructions"], DEFAULT_CODEX_INSTRUCTIONS);
    assert_eq!(
        out_multi["input"][0],
        json!({
            "type": "message",
            "role": "developer",
            "content": [{ "type": "input_text", "text": "Rule one.\n\nRule two." }]
        })
    );
    assert_eq!(out_multi["input"][1]["role"], "user");
    assert_eq!(out_blank["input"].as_array().unwrap().len(), 1);
    assert_eq!(out_blank["input"][0]["role"], "user");
}

#[test]
fn emits_prompt_cache_key_from_conversation_id_or_stable_prefix_hash() {
    let turn1 = json!({
        "systemInstruction": { "parts": [{ "text": "You follow strict workspace rules." }] },
        "contents": [{ "role": "user", "parts": [{ "text": "Fix the bug" }] }]
    });
    let turn2 = json!({
        "systemInstruction": { "parts": [{ "text": "You follow strict workspace rules." }] },
        "contents": [
            { "role": "user", "parts": [{ "text": "Fix the bug" }] },
            { "role": "model", "parts": [{ "text": "Looking at it." }] },
            { "role": "user", "parts": [{ "text": "Now add tests." }] }
        ]
    });
    let other_conv = json!({
        "systemInstruction": { "parts": [{ "text": "You follow strict workspace rules." }] },
        "contents": [{ "role": "user", "parts": [{ "text": "Different task" }] }]
    });

    // Explicit valid conversation ID is preserved verbatim.
    let out_explicit = translate_gemini_to_codex_request_with_cache_key(
        "gpt-6.2-sol",
        turn1.to_string().as_bytes(),
        Some("ecfc4539-0691-4383-9bed-d13c75277276"),
    )
    .expect("explicit key");
    assert_eq!(
        out_explicit["prompt_cache_key"],
        "ecfc4539-0691-4383-9bed-d13c75277276"
    );

    // Missing conversation ID derives a deterministic fallback key identical across Turn 1 & Turn 2,
    // and distinct for a different conversation.
    let out_t1 = translate_gemini_to_codex_request_with_cache_key(
        "gpt-6.2-sol",
        turn1.to_string().as_bytes(),
        None,
    )
    .expect("turn1 fallback");
    let out_t2 = translate_gemini_to_codex_request_with_cache_key(
        "gpt-6.2-sol",
        turn2.to_string().as_bytes(),
        None,
    )
    .expect("turn2 fallback");
    let out_other = translate_gemini_to_codex_request_with_cache_key(
        "gpt-6.2-sol",
        other_conv.to_string().as_bytes(),
        None,
    )
    .expect("other conv fallback");

    let k1 = out_t1["prompt_cache_key"].as_str().expect("fallback str");
    let k2 = out_t2["prompt_cache_key"].as_str().expect("fallback str");
    let k_other = out_other["prompt_cache_key"].as_str().expect("other str");
    assert!(k1.starts_with("agyc-"), "expected agyc- prefix, got {k1}");
    assert_eq!(k1.len(), 37);
    assert_eq!(k1, k2, "Turn 1 and Turn 2 must share fallback cache key");
    assert_ne!(
        k1, k_other,
        "Different conversations must get distinct fallback keys"
    );

    // Unsafe explicit conversation ID falls back cleanly to derived key instead of injecting raw chars.
    let out_unsafe = translate_gemini_to_codex_request_with_cache_key(
        "gpt-6.2-sol",
        turn1.to_string().as_bytes(),
        Some("bad\r\nheader-injection"),
    )
    .expect("unsafe id fallback");
    assert_eq!(out_unsafe["prompt_cache_key"], k1);
}

#[test]
fn translates_images_and_rejects_unsupported_binary_and_file_data_fail_closed() {
    for mime in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
        let body = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    { "text": "Describe this" },
                    { "inlineData": { "mimeType": mime, "data": "QUJDRA==" } }
                ]
            }]
        });
        let out = translate_gemini_to_codex_request("gpt-6.2-sol", body.to_string().as_bytes())
            .expect("supported image");
        assert_eq!(
            out["input"][0]["content"][1],
            json!({
                "type": "input_image",
                "image_url": format!("data:{mime};base64,QUJDRA==")
            })
        );
    }

    for bad_mime in ["application/pdf", "video/mp4", "audio/mpeg", "image/heic"] {
        let body = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    { "inlineData": { "mimeType": bad_mime, "data": "QUJD" } }
                ]
            }]
        });
        let err = translate_gemini_to_codex_request("gpt-6.2-sol", body.to_string().as_bytes())
            .expect_err("unsupported MIME must fail");
        assert!(
            matches!(err, ProviderError::InvalidRequest(ref msg) if msg.contains(bad_mime)),
            "unexpected error for {bad_mime}: {err:?}"
        );
    }

    let file_data_body = json!({
        "contents": [{
            "role": "user",
            "parts": [{ "fileData": { "mimeType": "image/png", "fileUri": "gs://bucket/a.png" } }]
        }]
    });
    let err =
        translate_gemini_to_codex_request("gpt-6.2-sol", file_data_body.to_string().as_bytes())
            .expect_err("fileData must fail");
    assert!(matches!(err, ProviderError::InvalidRequest(_)));
}

#[test]
fn skips_thoughts_strips_thought_signatures_and_correlates_fifo_and_long_call_ids() {
    let huge_id = format!("explicit_{}", "x".repeat(90));
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "Check files" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "secret chain of thought", "thought": true, "thoughtSignature": "sig-thought" },
                    { "text": "Let me read both files.", "thoughtSignature": "sig-text" },
                    { "functionCall": { "name": "read_file", "args": { "path": "a.rs" } }, "thoughtSignature": "sig-fc1" },
                    { "functionCall": { "name": "read_file", "args": { "path": "b.rs" } } },
                    { "functionCall": { "id": huge_id, "name": "search", "args": { "q": "foo" } } }
                ]
            },
            {
                "role": "user",
                "parts": [
                    { "functionResponse": { "name": "read_file", "response": { "content": "A" } } },
                    { "functionResponse": { "name": "read_file", "response": { "content": "B" } } },
                    { "functionResponse": { "id": huge_id, "name": "search", "response": { "hits": 2 } } },
                    { "functionResponse": { "name": "orphan_tool", "response": { "ok": true } } }
                ]
            }
        ]
    });

    let out = translate_gemini_to_codex_request("gpt-6.2-astra", body.to_string().as_bytes())
        .expect("translate multi-turn tools");
    let serialized = out.to_string();
    assert!(!serialized.contains("secret chain of thought"));
    assert!(!serialized.contains("thoughtSignature"));

    let items = out["input"].as_array().expect("input array");
    assert_eq!(items.len(), 9);
    assert_eq!(items[0]["role"], "user");
    assert_eq!(items[1]["role"], "assistant");
    assert_eq!(items[1]["content"][0]["type"], "output_text");
    assert_eq!(items[1]["content"][0]["text"], "Let me read both files.");

    // FIFO correlation for id-less read_file calls:
    let call1_id = items[2]["call_id"].as_str().expect("call1_id");
    let call2_id = items[3]["call_id"].as_str().expect("call2_id");
    let call3_id = items[4]["call_id"].as_str().expect("call3_id");
    assert_eq!(call1_id, "call_1_2");
    assert_eq!(call2_id, "call_1_3");
    assert!(call3_id.len() <= MAX_CODEX_CALL_ID_LEN);
    assert_ne!(call1_id, call2_id);

    assert_eq!(items[5]["type"], "function_call_output");
    assert_eq!(items[5]["call_id"], call1_id);
    assert_eq!(items[5]["output"], "{\"content\":\"A\"}");

    assert_eq!(items[6]["type"], "function_call_output");
    assert_eq!(items[6]["call_id"], call2_id);
    assert_eq!(items[6]["output"], "{\"content\":\"B\"}");

    // Long explicit ID deterministically normalized <= 64 chars and matched identically.
    assert_eq!(items[7]["type"], "function_call_output");
    assert_eq!(items[7]["call_id"], call3_id);

    // Unmatched functionResponse handled cleanly with bounded call_id.
    let orphan_id = items[8]["call_id"].as_str().expect("orphan_id");
    assert!(orphan_id.len() <= MAX_CODEX_CALL_ID_LEN);
    assert_eq!(items[8]["type"], "function_call_output");
}

#[test]
fn normalizes_gemini_schema_recursively_and_maps_tool_config_and_thinking() {
    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "go" }] }],
        "tools": [{
            "functionDeclarations": [
                {
                    "name": "edit_file",
                    "description": "Edit a file",
                    "parameters": {
                        "type": "OBJECT",
                        "propertyOrdering": ["path", "lines", "meta"],
                        "properties": {
                            "path": { "type": "STRING", "format": "uri" },
                            "mode": { "type": "STRING", "format": "enum", "enum": ["a", "b"], "nullable": true },
                            "count": { "type": "INTEGER", "format": "int64", "nullable": true },
                            "lines": {
                                "type": "ARRAY",
                                "items": { "type": "STRING", "nullable": true }
                            },
                            "meta": {
                                "type": "OBJECT",
                                "additionalProperties": { "type": "NUMBER", "format": "double" },
                                "anyOf": [
                                    { "type": "BOOLEAN" },
                                    { "type": ["STRING", "NULL"], "nullable": true }
                                ]
                            }
                        },
                        "required": ["path"]
                    }
                },
                {
                    "name": "unused_tool",
                    "parameters": { "type": "OBJECT" }
                }
            ]
        }],
        "toolConfig": {
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["edit_file"]
            }
        },
        "generationConfig": {
            "thinkingConfig": {
                "thinkingLevel": 7
            }
        }
    });

    let out = translate_gemini_to_codex_request("gpt-6.2-astra", body.to_string().as_bytes())
        .expect("translate schema + toolConfig + thinking");
    assert_eq!(out["tool_choice"], "required");
    assert_eq!(
        out["reasoning"],
        json!({ "effort": "xhigh", "summary": "auto" })
    );

    let tools = out["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "edit_file");
    let params = &tools[0]["parameters"];
    assert_eq!(params["type"], "object");
    assert!(params.get("propertyOrdering").is_none());
    assert_eq!(params["properties"]["path"]["type"], "string");
    assert_eq!(params["properties"]["path"]["format"], "uri");
    assert_eq!(
        params["properties"]["mode"]["type"],
        json!(["string", "null"])
    );
    assert!(params["properties"]["mode"].get("format").is_none());
    assert!(params["properties"]["mode"].get("nullable").is_none());
    assert_eq!(
        params["properties"]["count"]["type"],
        json!(["integer", "null"])
    );
    assert!(params["properties"]["count"].get("format").is_none());
    assert_eq!(params["properties"]["lines"]["type"], "array");
    assert_eq!(
        params["properties"]["lines"]["items"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        params["properties"]["meta"]["additionalProperties"]["type"],
        "number"
    );
    assert!(
        params["properties"]["meta"]["additionalProperties"]
            .get("format")
            .is_none()
    );
    assert_eq!(params["properties"]["meta"]["anyOf"][0]["type"], "boolean");
    // No duplicate "null" when array type already included NULL.
    assert_eq!(
        params["properties"]["meta"]["anyOf"][1]["type"],
        json!(["string", "null"])
    );
}

#[test]
fn maps_all_thinking_levels_and_budget_buckets() {
    let cases = [
        (json!({ "thinkingLevel": "LOW" }), Some("low")),
        (json!({ "thinkingLevel": "MEDIUM" }), Some("medium")),
        (json!({ "thinkingLevel": "HIGH" }), Some("high")),
        (json!({ "thinkingLevel": "XHIGH" }), Some("xhigh")),
        (json!({ "thinkingLevel": 1 }), Some("low")),
        (json!({ "thinkingLevel": 2 }), Some("medium")),
        (json!({ "thinkingLevel": 3 }), Some("high")),
        (json!({ "thinkingLevel": 7 }), Some("xhigh")),
        (json!({ "thinkingBudget": 0 }), None),
        (json!({ "thinkingBudget": 1024 }), Some("low")),
        (json!({ "thinkingBudget": 2048 }), Some("low")),
        (json!({ "thinkingBudget": 2049 }), Some("medium")),
        (json!({ "thinkingBudget": 8192 }), Some("medium")),
        (json!({ "thinkingBudget": 8193 }), Some("high")),
    ];
    for (thinking_cfg, expected) in cases {
        let body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": { "thinkingConfig": thinking_cfg }
        });
        let out = translate_gemini_to_codex_request("gpt-6.2-sol", body.to_string().as_bytes())
            .expect("thinking mapping");
        match expected {
            Some(effort) => {
                assert_eq!(out["reasoning"]["effort"], effort);
                assert_eq!(out["reasoning"]["summary"], "auto");
            }
            None => assert!(out.get("reasoning").is_none()),
        }
    }
}

#[test]
fn translates_codex_sse_split_utf8_reasoning_text_tools_and_usage() {
    let stream = concat!(
        "\u{feff}: keepalive comment\r\n",
        "event: response.reasoning_summary_text.delta\r\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Thinking 🌍 \"}\r\n\r\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello 世界\"}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_abc\",\"name\":\"read_file\",\"arguments\":\"\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":1,\"delta\":\"{\\\"path\\\":\"}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":1,\"delta\":\"\\\"main.rs\\\"}\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_abc\",\"name\":\"read_file\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1000,\"input_tokens_details\":{\"cached_tokens\":600},\"output_tokens\":250,\"output_tokens_details\":{\"reasoning_tokens\":80},\"total_tokens\":1250}}}\n\n",
        "data: [DONE]\n\n"
    )
    .as_bytes();

    let mut translator = CodexSseTranslator::new();
    let mut chunks = Vec::new();
    // Feed 1 byte at a time to stress CRLF splitting and multi-byte UTF-8 boundaries.
    for byte in stream {
        chunks.extend(
            translator
                .push_chunk(std::slice::from_ref(byte))
                .expect("byte chunk"),
        );
    }
    chunks.extend(translator.finish().expect("finish"));

    assert_eq!(chunks.len(), 4);
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0],
        json!({ "text": "Thinking 🌍 ", "thought": true })
    );
    assert_eq!(
        chunks[1]["candidates"][0]["content"]["parts"][0],
        json!({ "text": "Hello 世界" })
    );
    assert_eq!(
        chunks[2]["candidates"][0]["content"]["parts"][0],
        json!({
            "functionCall": {
                "id": "call_abc",
                "name": "read_file",
                "args": { "path": "main.rs" }
            }
        })
    );
    assert_eq!(chunks[3]["candidates"][0]["finishReason"], "STOP");
    assert_eq!(
        chunks[3]["usageMetadata"],
        json!({
            "promptTokenCount": 1000,
            "cachedContentTokenCount": 600,
            // OpenAI `output_tokens` (250) already includes `reasoning_tokens` (80); previous
            // assertion of `250` double-counted reasoning tokens against `thoughtsTokenCount`.
            "candidatesTokenCount": 170,
            "thoughtsTokenCount": 80,
            "totalTokenCount": 1250
        })
    );

    // Verify unary aggregator merges these exact chunks cleanly.
    let mut agg = UnaryGeminiAggregator::new();
    for c in chunks {
        agg.push_chunk(c).expect("agg push");
    }
    let (status, unary) = agg.finish().expect("agg finish");
    assert_eq!(status, 200);
    let parts = unary["candidates"][0]["content"]["parts"]
        .as_array()
        .expect("parts");
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0], json!({ "text": "Thinking 🌍 ", "thought": true }));
    assert_eq!(parts[1], json!({ "text": "Hello 世界" }));
    assert_eq!(parts[2]["functionCall"]["name"], "read_file");
    assert_eq!(unary["candidates"][0]["finishReason"], "STOP");
    assert_eq!(unary["usageMetadata"]["cachedContentTokenCount"], 600);
}

#[test]
fn handles_empty_tool_args_fallback_item_args_max_tokens_and_corrupt_json() {
    let stream = concat!(
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"fc_empty\",\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"ping\",\"arguments\":\"\"}}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"fc_full\",\"type\":\"function_call\",\"call_id\":\"c2\",\"name\":\"echo\",\"arguments\":\"{\\\"msg\\\":\\\"hi\\\"}\"}}\n\n",
        "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":50,\"output_tokens\":100}}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let mut chunks = tr.push_chunk(stream.as_bytes()).expect("push");
    chunks.extend(tr.finish().expect("finish"));
    assert_eq!(chunks.len(), 3);
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["functionCall"]["args"],
        json!({})
    );
    assert_eq!(
        chunks[1]["candidates"][0]["content"]["parts"][0]["functionCall"]["args"],
        json!({ "msg": "hi" })
    );
    assert_eq!(chunks[2]["candidates"][0]["finishReason"], "MAX_TOKENS");

    // Corrupt JSON arguments fail cleanly.
    let mut bad_tr = CodexSseTranslator::new();
    let err = bad_tr
        .push_chunk(
            b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"call_id\":\"c3\",\"name\":\"broken\",\"arguments\":\"{not-json\"}}\n\n",
        )
        .expect_err("corrupt JSON args must fail");
    assert!(matches!(err, ProviderError::Upstream(_)));
}

#[test]
fn enforces_bounded_sse_event_and_tool_args_memory_caps() {
    // 1. Oversized SSE line fails cleanly without OOM.
    let mut tr = CodexSseTranslator::with_limits(64, 64);
    let err = tr
        .push_chunk(format!("data: {}\n\n", "a".repeat(128)).as_bytes())
        .expect_err("oversized SSE line must fail");
    assert!(matches!(err, ProviderError::Upstream(_)));

    // 2. Oversized comment line is ignored and does not fail valid following event.
    let mut tr_comment = CodexSseTranslator::with_limits(128, 64);
    let chunks = tr_comment
        .push_chunk(
            format!(
                ":{}\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}}\n\n",
                "x".repeat(512)
            )
            .as_bytes(),
        )
        .expect("oversized comment ignored");
    assert_eq!(chunks.len(), 1);
    assert_eq!(
        chunks[0]["candidates"][0]["content"]["parts"][0]["text"],
        "ok"
    );

    // 3. Oversized function_call_arguments.delta fails cleanly without OOM.
    let mut tr_args = CodexSseTranslator::with_limits(4096, 32);
    tr_args
        .push_chunk(
            b"data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_big\",\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"big\"}}\n\n",
        )
        .expect("added");
    let err = tr_args
        .push_chunk(
            format!(
                "data: {{\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_big\",\"delta\":\"{}\"}}\n\n",
                "z".repeat(40)
            )
            .as_bytes(),
        )
        .expect_err("oversized tool args must fail");
    assert!(matches!(err, ProviderError::Upstream(_)));
}

#[test]
fn sanitizes_codex_errors_with_zero_token_or_raw_body_leakage() {
    let secret_body = br#"{"error":{"code":"rate_limit_exceeded","message":"Bearer eyJhbGciOiJSUzI1NiJ9.SUPER_SECRET_TOKEN"}}"#;
    let (status, err_json) = sanitize_codex_error_json(429, secret_body);
    assert_eq!(status, 429);
    assert_eq!(err_json["error"]["code"], 429);
    assert_eq!(
        err_json["error"]["message"],
        "ChatGPT Codex quota limit reached"
    );
    assert!(!err_json.to_string().contains("SUPER_SECRET_TOKEN"));
    assert!(!err_json.to_string().contains("Bearer"));

    let mut tr = CodexSseTranslator::new();
    let frames = tr
        .push_chunk(
            b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"insufficient_quota\",\"message\":\"secret-refresh-tok-xyz\"}}}\n\n",
        )
        .expect("failed event translates to sanitized error frame");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["error"]["code"], 429);
    assert!(!frames[0].to_string().contains("secret-refresh-tok-xyz"));
}

#[test]
fn translates_function_response_in_model_turn_explicit_id_and_fifo_fallback() {
    // 1. Captured Antigravity pattern: standalone functionResponse inside role: "model"
    //    with explicit call ID matching an earlier role: "model" functionCall.
    let explicit_id = "call_12658be792e746a4a55dc9fd30d2e2f7";
    let body_explicit = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "Read Cargo.toml" }] },
            {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": explicit_id,
                        "name": "read_file",
                        "args": { "path": "Cargo.toml" }
                    }
                }]
            },
            {
                "role": "model",
                "parts": [{
                    "functionResponse": {
                        "id": explicit_id,
                        "name": "read_file",
                        "response": { "content": "[workspace]\n" }
                    }
                }]
            }
        ]
    });

    let out_explicit =
        translate_gemini_to_codex_request("gpt-6.2-sol", body_explicit.to_string().as_bytes())
            .expect("model functionResponse explicit id");
    let items_explicit = out_explicit["input"].as_array().expect("input array");
    assert_eq!(
        items_explicit.len(),
        3,
        "expected user + function_call + function_call_output, got {items_explicit:?}"
    );
    assert_eq!(items_explicit[0]["role"], "user");
    assert_eq!(
        items_explicit[1],
        json!({
            "type": "function_call",
            "call_id": explicit_id,
            "name": "read_file",
            "arguments": "{\"path\":\"Cargo.toml\"}"
        })
    );
    assert_eq!(
        items_explicit[2],
        json!({
            "type": "function_call_output",
            "call_id": explicit_id,
            "output": "{\"content\":\"[workspace]\\n\"}"
        })
    );

    // 2. Snake-case function_response inside role: "model" without explicit id correlates via FIFO.
    let body_fifo = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "Check version" }] },
            {
                "role": "model",
                "parts": [{
                    "function_call": {
                        "name": "read_file",
                        "args": { "path": "Cargo.toml" }
                    }
                }]
            },
            {
                "role": "model",
                "parts": [{
                    "function_response": {
                        "name": "read_file",
                        "response": "0.1.1-dev.5"
                    }
                }]
            }
        ]
    });

    let out_fifo =
        translate_gemini_to_codex_request("gpt-6.2-sol", body_fifo.to_string().as_bytes())
            .expect("model function_response fifo");
    let items_fifo = out_fifo["input"].as_array().expect("input array");
    assert_eq!(items_fifo.len(), 3);
    let call_id = items_fifo[1]["call_id"]
        .as_str()
        .expect("synthetic call_id");
    assert_eq!(items_fifo[1]["type"], "function_call");
    assert_eq!(
        items_fifo[2],
        json!({
            "type": "function_call_output",
            "call_id": call_id,
            "output": "0.1.1-dev.5"
        })
    );
}

#[test]
fn translates_mixed_model_and_assistant_turns_preserving_order_and_stripping_thoughts() {
    for role in ["model", "assistant"] {
        let body = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "Inspect file" }] },
                {
                    "role": role,
                    "parts": [
                        { "text": "internal thought", "thought": true, "thoughtSignature": "sig-thought" },
                        { "text": "Checking now.", "thoughtSignature": "sig-before" },
                        {
                            "functionCall": {
                                "name": "read_file",
                                "args": { "path": "lib.rs" }
                            },
                            "thoughtSignature": "sig-call"
                        },
                        {
                            "functionResponse": {
                                "name": "read_file",
                                "response": { "ok": true }
                            },
                            "thoughtSignature": "sig-resp"
                        },
                        { "text": "All clear." }
                    ]
                }
            ]
        });

        let out = translate_gemini_to_codex_request("gpt-6.2-sol", body.to_string().as_bytes())
            .expect("mixed model/assistant turn");
        let serialized = out.to_string();
        assert!(!serialized.contains("internal thought"));
        assert!(!serialized.contains("thoughtSignature"));

        let items = out["input"].as_array().expect("input array");
        assert_eq!(items.len(), 5, "role={role} items={items:?}");
        assert_eq!(items[0]["role"], "user");
        assert_eq!(
            items[1],
            json!({
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Checking now." }]
            })
        );
        let call_id = items[2]["call_id"].as_str().expect("call_id");
        assert_eq!(items[2]["type"], "function_call");
        assert_eq!(items[2]["name"], "read_file");
        assert_eq!(
            items[3],
            json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": "{\"ok\":true}"
            })
        );
        assert_eq!(
            items[4],
            json!({
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "All clear." }]
            })
        );
    }
}

#[test]
fn extracts_safe_codex_error_fields_and_rejects_secrets_and_malformed_slugs() {
    // 1. Valid top-level and nested response.error slugs are extracted; message is ignored.
    let top_level = br#"{"error":{"code":"invalid_request_error","type":"invalid_request","message":"Bearer eyJSECRET_TOKEN_HERE"}}"#;
    assert_eq!(
        extract_safe_codex_error_fields(top_level),
        (
            Some("invalid_request_error".to_string()),
            Some("invalid_request".to_string())
        )
    );

    let nested = br#"{"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded","type":"tokens-64_ok","message":"sk-secret"}}}"#;
    assert_eq!(
        extract_safe_codex_error_fields(nested),
        (
            Some("rate_limit_exceeded".to_string()),
            Some("tokens-64_ok".to_string())
        )
    );

    // 2. Boundary: 64 ASCII slug chars accepted, 65 rejected.
    let exact_64 = "a".repeat(64);
    let over_64 = "a".repeat(65);
    assert_eq!(
        sanitize_codex_error_slug(Some(&exact_64)),
        Some(exact_64.clone())
    );
    assert_eq!(sanitize_codex_error_slug(Some(&over_64)), None);

    // 3. Rejects secret prefixes, whitespace/newlines, punctuation, and empty strings.
    for unsafe_val in [
        "",
        "   ",
        "AIzaSyFakeSecretPrefix1234567890",
        "sk-proj-secret123",
        "eyJhbGciOiJSUzI1NiJ9",
        "ghp_secret1234567890",
        "bad\ncode",
        "Bearer token",
        "err.with.dot",
        "err/slash",
    ] {
        assert_eq!(
            sanitize_codex_error_slug(Some(unsafe_val)),
            None,
            "expected slug rejection for {unsafe_val:?}"
        );
    }

    // 4. Malformed JSON or missing error object returns (None, None).
    assert_eq!(extract_safe_codex_error_fields(b"not-json"), (None, None));
    assert_eq!(
        extract_safe_codex_error_fields(br#"{"message":"plain"}"#),
        (None, None)
    );
}

#[test]
fn propagates_response_id_into_sse_completed_and_unary_responses() {
    let stream = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_codex_12345\",\"status\":\"completed\",\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":40},\"output_tokens\":20}}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let mut chunks = tr.push_chunk(stream.as_bytes()).expect("push");
    chunks.extend(tr.finish().expect("finish"));
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[1]["responseId"], "resp_codex_12345");

    let mut agg = UnaryGeminiAggregator::new();
    for chunk in chunks {
        agg.push_chunk(chunk).expect("agg push");
    }
    let (status, unary) = agg.finish().expect("agg finish");
    assert_eq!(status, 200);
    assert_eq!(unary["responseId"], "resp_codex_12345");
}

#[test]
fn maps_prefixed_thinking_levels_defaults_summary_auto_and_include_encrypted_reasoning() {
    let effort_cases = [
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_MINIMAL" }),
            Some("low"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_LOW" }),
            Some("low"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_MEDIUM" }),
            Some("medium"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_HIGH" }),
            Some("high"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_XHIGH" }),
            Some("xhigh"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_EXTRA_HIGH" }),
            Some("xhigh"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_VERY_HIGH" }),
            Some("xhigh"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_EXTRA" }),
            Some("xhigh"),
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_MAX" }),
            Some("xhigh"),
        ),
        (json!({ "thinkingLevel": "EXTRA_HIGH" }), Some("xhigh")),
        (json!({ "thinkingLevel": "VERY_HIGH" }), Some("xhigh")),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_MODEL_DEFAULT" }),
            None,
        ),
        (
            json!({ "thinkingLevel": "THINKING_LEVEL_UNSPECIFIED" }),
            None,
        ),
        (json!({ "thinkingLevel": 0 }), None),
        (json!({ "includeThoughts": true }), None),
    ];

    for (thinking_cfg, expected_effort) in effort_cases {
        let body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": { "thinkingConfig": thinking_cfg }
        });
        let out = translate_gemini_to_codex_request("gpt-6.2-astra", body.to_string().as_bytes())
            .expect("thinking config translation");
        assert_eq!(
            out["reasoning"]["summary"], "auto",
            "expected summary=auto for {thinking_cfg}"
        );
        match expected_effort {
            Some(effort) => assert_eq!(
                out["reasoning"]["effort"], effort,
                "expected effort={effort} for {thinking_cfg}"
            ),
            None => assert!(
                out["reasoning"].get("effort").is_none(),
                "expected omitted effort for {thinking_cfg}, got {:?}",
                out["reasoning"]
            ),
        }
        assert_eq!(
            out["include"],
            json!(["reasoning.encrypted_content"]),
            "expected include encrypted_content for {thinking_cfg}"
        );
    }

    // Absent thinkingConfig still requests summary=auto + include encrypted_content by default.
    let bare = json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }] });
    let out_bare = translate_gemini_to_codex_request("gpt-6.2-sol", bare.to_string().as_bytes())
        .expect("bare request");
    assert_eq!(out_bare["reasoning"], json!({ "summary": "auto" }));
    assert_eq!(out_bare["include"], json!(["reasoning.encrypted_content"]));

    // Explicitly disabled thinking omits both reasoning and include.
    for disabled_cfg in [
        json!({ "thinkingLevel": "NONE" }),
        json!({ "thinkingLevel": "OFF" }),
        json!({ "thinkingLevel": "THINKING_LEVEL_NONE" }),
        json!({ "thinkingLevel": "THINKING_LEVEL_OFF" }),
        json!({ "thinkingBudget": 0 }),
        json!({ "thinkingBudget": -1 }),
    ] {
        let body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": { "thinkingConfig": disabled_cfg }
        });
        let out = translate_gemini_to_codex_request("gpt-6.2-sol", body.to_string().as_bytes())
            .expect("disabled thinking");
        assert!(
            out.get("reasoning").is_none(),
            "expected no reasoning for {disabled_cfg}, got {:?}",
            out.get("reasoning")
        );
        assert!(
            out.get("include").is_none(),
            "expected no include for {disabled_cfg}, got {:?}",
            out.get("include")
        );
    }

    // includeThoughts: false keeps explicit effort + encrypted reasoning but omits summary.
    let no_summary = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": {
            "thinkingConfig": { "thinkingLevel": "THINKING_LEVEL_HIGH", "includeThoughts": false }
        }
    });
    let out_no_summary =
        translate_gemini_to_codex_request("gpt-6.2-astra", no_summary.to_string().as_bytes())
            .expect("no summary");
    assert_eq!(out_no_summary["reasoning"], json!({ "effort": "high" }));
    assert_eq!(
        out_no_summary["include"],
        json!(["reasoning.encrypted_content"])
    );
}

#[test]
fn separates_multiple_reasoning_summary_parts_with_paragraph_breaks() {
    let stream = concat!(
        "data: {\"type\":\"response.reasoning_summary_part.added\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":0,\"part\":{\"type\":\"summary_text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":0,\"delta\":\"**Step 1** Checking files.\"}\n\n",
        "data: {\"type\":\"response.reasoning_summary_part.done\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":0,\"part\":{\"type\":\"summary_text\",\"text\":\"**Step 1** Checking files.\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_part.added\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":1,\"part\":{\"type\":\"summary_text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":1,\"delta\":\"**Step 2** Applying fix.\\n\"}\n\n",
        "data: {\"type\":\"response.reasoning_summary_part.done\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":1,\"part\":{\"type\":\"summary_text\",\"text\":\"**Step 2** Applying fix.\\n\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_part.added\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":2,\"part\":{\"type\":\"summary_text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":2,\"delta\":\"**Step 3** Running tests.\"}\n\n",
        "data: {\"type\":\"response.reasoning_summary_part.done\",\"item_id\":\"rs_1\",\"output_index\":0,\"summary_index\":2,\"part\":{\"type\":\"summary_text\",\"text\":\"**Step 3** Running tests.\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let mut chunks = tr.push_chunk(stream.as_bytes()).expect("push");
    chunks.extend(tr.finish().expect("finish"));

    let mut agg = UnaryGeminiAggregator::new();
    for c in chunks {
        agg.push_chunk(c).expect("agg push");
    }
    let (_, unary) = agg.finish().expect("agg finish");
    let parts = unary["candidates"][0]["content"]["parts"]
        .as_array()
        .expect("parts");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["thought"], true);
    assert_eq!(
        parts[0]["text"],
        "**Step 1** Checking files.\n\n**Step 2** Applying fix.\n\n**Step 3** Running tests."
    );
}

#[test]
fn emits_final_reasoning_summary_without_deltas_or_encrypted_content() {
    let sse = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_final\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_final\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Planning edit.\"}]}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let chunks = tr.push_chunk(sse.as_bytes()).expect("push");

    assert_eq!(
        chunks,
        vec![json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "Planning edit.", "thought": true }]
                },
                "index": 0
            }]
        })],
        "final reasoning summary should emit a Gemini thought without a signature"
    );
}

#[test]
fn final_reasoning_summary_deduplicates_by_item_and_precedes_its_signature() {
    let sse = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_streamed\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_streamed\",\"output_index\":0,\"delta\":\"Streamed.\"}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"rs_final\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"rs_final\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"First.\\n\"},{\"type\":\"summary_text\",\"text\":\" \"},{\"type\":\"other\",\"text\":\"Ignore.\"},{\"type\":\"summary_text\",\"text\":\"Second.\"}],\"encrypted_content\":\"encrypted_fixture\"}}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_streamed\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Streamed.\"}]}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let chunks = tr.push_chunk(sse.as_bytes()).expect("push");
    let parts: Vec<_> = chunks
        .iter()
        .map(|chunk| &chunk["candidates"][0]["content"]["parts"][0])
        .collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(*parts[0], json!({ "text": "Streamed.", "thought": true }));
    assert_eq!(
        *parts[1],
        json!({ "text": "First.\n\nSecond.", "thought": true })
    );
    assert_eq!(parts[2]["text"], "");
    assert_eq!(parts[2]["thought"], true);
    assert!(parts[2]["thoughtSignature"].is_string());
}

#[test]
fn deduplicates_multiple_concurrently_streamed_reasoning_items() {
    let sse = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_0\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_0\",\"output_index\":0,\"delta\":\"First reasoning.\"}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[]}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"output_index\":1,\"delta\":\"Second reasoning.\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Second reasoning.\"}]}}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_0\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"First reasoning.\"}]}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let chunks = tr.push_chunk(sse.as_bytes()).expect("push");
    let parts: Vec<_> = chunks
        .iter()
        .map(|chunk| &chunk["candidates"][0]["content"]["parts"][0])
        .collect();
    assert_eq!(parts.len(), 2, "neither streamed item should be duplicated");
    assert_eq!(
        *parts[0],
        json!({ "text": "First reasoning.", "thought": true })
    );
    assert_eq!(
        *parts[1],
        json!({ "text": "Second reasoning.", "thought": true })
    );
}

#[test]
fn empty_reasoning_item_id_falls_back_to_output_index_for_dedup() {
    let sse = concat!(
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"\",\"output_index\":0,\"delta\":\"Streamed without id.\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Streamed without id.\"}]}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let chunks = tr.push_chunk(sse.as_bytes()).expect("push");
    let parts: Vec<_> = chunks
        .iter()
        .map(|chunk| &chunk["candidates"][0]["content"]["parts"][0])
        .collect();
    assert_eq!(parts.len(), 1, "empty item_id should match by output_index");
    assert_eq!(
        *parts[0],
        json!({ "text": "Streamed without id.", "thought": true })
    );
}

#[test]
fn unary_aggregator_merges_fallback_reasoning_summary_and_signature_and_handles_empty_summary() {
    // Case 1: Fallback summary + encrypted_content merges into one thought part in unary mode.
    let sse_with_summary = concat!(
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_fallback\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Final only.\"}],\"encrypted_content\":\"gAAAAAB_fallback_sig\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Answer.\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let mut chunks = tr.push_chunk(sse_with_summary.as_bytes()).expect("push");
    chunks.extend(tr.finish().expect("finish"));

    let mut agg = UnaryGeminiAggregator::new();
    for c in chunks {
        agg.push_chunk(c).expect("agg push");
    }
    let (status, unary) = agg.finish().expect("agg finish");
    assert_eq!(status, 200);
    let parts = unary["candidates"][0]["content"]["parts"]
        .as_array()
        .expect("parts");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["text"], "Final only.");
    assert_eq!(parts[0]["thought"], true);
    assert!(parts[0]["thoughtSignature"].is_string());
    assert_eq!(parts[1], json!({ "text": "Answer." }));

    // Case 2: includeThoughts: false -> summary: [] + encrypted_content emits signature-only thought part.
    let sse_no_summary = concat!(
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_hidden\",\"type\":\"reasoning\",\"summary\":[],\"encrypted_content\":\"gAAAAAB_hidden_sig\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Visible.\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\n"
    );
    let mut tr2 = CodexSseTranslator::new();
    let mut chunks2 = tr2.push_chunk(sse_no_summary.as_bytes()).expect("push");
    chunks2.extend(tr2.finish().expect("finish"));
    // Chunk 0: signature-only thought, Chunk 1: text delta, Chunk 2: completed.
    assert_eq!(chunks2.len(), 3);
    let sig_part = &chunks2[0]["candidates"][0]["content"]["parts"][0];
    assert_eq!(sig_part["text"], "");
    assert_eq!(sig_part["thought"], true);
    assert!(sig_part["thoughtSignature"].is_string());
}

#[test]
fn round_trips_encrypted_reasoning_signature_in_sse_unary_and_multi_turn_input() {
    let sse = concat!(
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"Planning edit.\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_turn1_abc\",\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"Planning edit.\"}],\"encrypted_content\":\"gAAAAAB_encrypted_blob_turn1\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Done!\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":100,\"output_tokens\":20}}}\n\n"
    );

    let mut tr = CodexSseTranslator::new();
    let mut chunks = tr.push_chunk(sse.as_bytes()).expect("push");
    chunks.extend(tr.finish().expect("finish"));

    // Chunk 0: thought summary delta; Chunk 1: thoughtSignature part; Chunk 2: text delta; Chunk 3: completed.
    assert_eq!(chunks.len(), 4);
    let sig_part = &chunks[1]["candidates"][0]["content"]["parts"][0];
    assert_eq!(sig_part["text"], "");
    assert_eq!(sig_part["thought"], true);
    let sig = sig_part["thoughtSignature"]
        .as_str()
        .expect("codex thoughtSignature")
        .to_string();
    // Emitted signature must be valid standard base64 (proto3 `bytes` compatible)
    // whose decoded envelope carries the `agyc:codex:v1:` namespace prefix.
    let decoded_sig = STANDARD
        .decode(&sig)
        .expect("thoughtSignature must be valid standard base64");
    assert!(
        decoded_sig.starts_with(CODEX_THOUGHT_SIGNATURE_PREFIX.as_bytes()),
        "expected decoded {CODEX_THOUGHT_SIGNATURE_PREFIX} prefix"
    );

    // Unary aggregator merges thought text + thoughtSignature cleanly onto the thought part.
    let mut agg = UnaryGeminiAggregator::new();
    for c in chunks {
        agg.push_chunk(c).expect("agg push");
    }
    let (status, unary) = agg.finish().expect("agg finish");
    assert_eq!(status, 200);
    let unary_parts = unary["candidates"][0]["content"]["parts"]
        .as_array()
        .expect("unary parts");
    assert_eq!(unary_parts.len(), 2);
    assert_eq!(unary_parts[0]["text"], "Planning edit.");
    assert_eq!(unary_parts[0]["thought"], true);
    assert_eq!(unary_parts[0]["thoughtSignature"], sig);
    assert_eq!(unary_parts[1], json!({ "text": "Done!" }));

    // Turn 2: pass Turn 1's assistant response (plus duplicate sig on sibling part & foreign Gemini sig) back.
    let turn2 = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "Do task 1" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "Planning edit.", "thought": true, "thoughtSignature": sig },
                    { "text": "Done!", "thoughtSignature": sig },
                    { "text": "Foreign sig part", "thoughtSignature": "foreign_gemini_sig_xyz" }
                ]
            },
            { "role": "user", "parts": [{ "text": "Now task 2" }] }
        ]
    });
    let out_t2 = translate_gemini_to_codex_request("gpt-6.2-astra", turn2.to_string().as_bytes())
        .expect("turn 2 translation");
    let input = out_t2["input"].as_array().expect("input array");
    // Expect: user, reasoning (deduplicated!), assistant message, user.
    assert_eq!(input.len(), 4, "got input: {input:?}");
    assert_eq!(input[0]["role"], "user");
    assert_eq!(
        input[1],
        json!({
            "type": "reasoning",
            "id": "rs_turn1_abc",
            "summary": [{ "type": "summary_text", "text": "Planning edit." }],
            "encrypted_content": "gAAAAAB_encrypted_blob_turn1"
        })
    );
    assert_eq!(input[2]["role"], "assistant");
    assert_eq!(input[2]["content"][0]["text"], "Done!");
    assert_eq!(input[2]["content"][1]["text"], "Foreign sig part");
    assert_eq!(input[3]["role"], "user");
}

#[test]
fn round_trips_large_codex_thought_signatures_and_ignores_malformed() {
    // Large (> 512 KiB) encrypted_content in SSE output_item.done encodes/emits and replays cleanly.
    let large_blob = "A".repeat(600 * 1024);
    let sse = format!(
        "data: {{\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{{\"id\":\"rs_large\",\"type\":\"reasoning\",\"summary\":[],\"encrypted_content\":\"{large_blob}\"}}}}\n\n"
    );
    let mut tr = CodexSseTranslator::new();
    let chunks = tr
        .push_chunk(sse.as_bytes())
        .expect("large sig emits cleanly");
    assert_eq!(chunks.len(), 1);
    let sig = chunks[0]["candidates"][0]["content"]["parts"][0]["thoughtSignature"]
        .as_str()
        .expect("thoughtSignature emitted");
    assert!(sig.len() > 512 * 1024);

    let replay_body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "hi" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "", "thought": true, "thoughtSignature": sig },
                    { "text": "Hello" }
                ]
            },
            { "role": "user", "parts": [{ "text": "next" }] }
        ]
    });
    let replay_out =
        translate_gemini_to_codex_request("gpt-6.2-sol", replay_body.to_string().as_bytes())
            .expect("large sig replays cleanly");
    let replay_input = replay_out["input"].as_array().expect("input");
    assert_eq!(replay_input[1]["type"], "reasoning");
    assert_eq!(replay_input[1]["id"], "rs_large");
    assert_eq!(replay_input[1]["encrypted_content"], large_blob);

    // Malformed inbound agyc:codex:v1: signatures are ignored cleanly.
    let bad_sig = format!("{CODEX_THOUGHT_SIGNATURE_PREFIX}!!!not-valid-base64!!!");
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "hi" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "", "thought": true, "thoughtSignature": bad_sig },
                    { "text": "Hello" }
                ]
            }
        ]
    });
    let out = translate_gemini_to_codex_request("gpt-6.2-sol", body.to_string().as_bytes())
        .expect("malformed sig ignored");
    let input = out["input"].as_array().expect("input");
    assert_eq!(input.len(), 2);
    assert_eq!(input[1]["role"], "assistant");
}
