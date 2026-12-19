use companion_core::{RoutingEffort, sanitize_response_id};
use serde_json::{Value, json};

use super::translate::*;
use crate::ProviderError;

#[test]
fn translates_system_instruction_options_and_stream_flag() {
    let body = json!({
        "systemInstruction": {
            "parts": [
                { "text": "Be concise." },
                { "text": "internal thought", "thought": true },
                { "text": "Follow rules." }
            ]
        },
        "contents": [
            { "role": "user", "parts": [{ "text": "hello" }] }
        ],
        "generationConfig": {
            "temperature": 0.5,
            "topP": 0.9,
            "topK": 40,
            "maxOutputTokens": 2048,
            "stopSequences": ["STOP"]
        }
    });
    let out =
        translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), false)
            .expect("translate");
    assert_eq!(out["model"], "kimi-k3.1-pro");
    assert_eq!(out["stream"], false);
    assert_eq!(out["messages"][0]["role"], "system");
    assert_eq!(
        out["messages"][0]["content"],
        "Be concise.\n\nFollow rules."
    );
    assert_eq!(out["messages"][1]["role"], "user");
    assert_eq!(out["messages"][1]["content"], "hello");
    assert_eq!(out["options"]["temperature"], 0.5);
    assert_eq!(out["options"]["top_p"], 0.9);
    assert_eq!(out["options"]["top_k"], 40);
    assert_eq!(out["options"]["num_predict"], 2048);
    assert_eq!(out["options"]["stop"], json!(["STOP"]));

    let minimal = json!({
        "systemInstruction": "Plain sys",
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }]
    });
    let out2 =
        translate_gemini_to_ollama_request("kimi-k3.1-pro", minimal.to_string().as_bytes(), true)
            .expect("translate minimal");
    assert_eq!(out2["stream"], true);
    assert_eq!(out2["messages"][0]["content"], "Plain sys");
    assert!(out2.get("options").is_none());
}

#[test]
fn rejects_cloud_structured_outputs_with_invalid_request() {
    for gen_cfg in [
        json!({ "responseSchema": { "type": "OBJECT" } }),
        json!({ "response_schema": { "type": "STRING" } }),
        json!({ "responseJsonSchema": { "type": "object" } }),
        json!({ "responseMimeType": "application/json" }),
        json!({ "response_mime_type": "Application/JSON; charset=utf-8" }),
        json!({ "responseMimeType": "text/x.enum" }),
    ] {
        let body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": gen_cfg
        });
        let err =
            translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), true)
                .expect_err("must reject structured output");
        assert!(matches!(err, ProviderError::InvalidRequest(_)));
    }

    let allowed = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "generationConfig": {
            "responseSchema": null,
            "responseMimeType": "text/plain"
        }
    });
    translate_gemini_to_ollama_request("kimi-k3.1-pro", allowed.to_string().as_bytes(), true)
        .expect("text/plain and null schema allowed");
}

#[test]
fn strips_foreign_thought_signatures_and_replays_assistant_thinking() {
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "solve" }] },
            {
                "role": "model",
                "parts": [
                    { "text": "plan step 1", "thought": true, "thoughtSignature": "sig1" },
                    { "text": "", "thought": true, "thoughtSignature": "codex-carrier" },
                    { "text": "final answer", "thoughtSignature": "sig2" },
                    {
                        "functionCall": { "name": "read_file", "args": { "path": "a.rs" } },
                        "thoughtSignature": "sig3"
                    }
                ]
            }
        ]
    });
    let out =
        translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), true)
            .expect("translate");
    let serialized = out.to_string();
    assert!(!serialized.contains("thoughtSignature"));
    assert!(!serialized.contains("thought_signature"));
    assert_eq!(out["messages"][1]["role"], "assistant");
    assert_eq!(out["messages"][1]["thinking"], "plan step 1");
    assert_eq!(out["messages"][1]["content"], "final answer");
    assert_eq!(
        out["messages"][1]["tool_calls"][0]["function"]["name"],
        "read_file"
    );

    let carrier_only = json!({
        "contents": [
            {
                "role": "model",
                "parts": [
                    { "text": "", "thought": true, "thoughtSignature": "carrier" },
                    { "text": "hi" }
                ]
            }
        ]
    });
    let out2 = translate_gemini_to_ollama_request(
        "kimi-k3.1-pro",
        carrier_only.to_string().as_bytes(),
        true,
    )
    .expect("carrier only");
    assert!(out2["messages"][0].get("thinking").is_none());
}

#[test]
fn enforces_tool_flush_ordering_and_correlates_parallel_call_ids() {
    let huge_id = "x".repeat(80);
    let body = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "check files" }] },
            {
                "role": "model",
                "parts": [
                    { "functionCall": { "name": "read_file", "args": { "path": "a" } } },
                    { "functionCall": { "name": "read_file", "args": { "path": "b" } } },
                    { "functionCall": { "id": huge_id, "name": "list_dir", "args": {} } }
                ]
            },
            {
                "role": "user",
                "parts": [
                    { "text": "preface " },
                    { "functionResponse": { "name": "read_file", "response": { "ok": 1 } } },
                    { "functionResponse": { "name": "read_file", "response": "raw text" } },
                    { "functionResponse": { "id": huge_id, "response": { "files": [] } } },
                    { "inlineData": { "mimeType": "image/png", "data": "AQID" } },
                    { "text": "summarize" }
                ]
            }
        ]
    });

    let out =
        translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), true)
            .expect("translate");
    let msgs = out["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 6);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
    let tcs = msgs[1]["tool_calls"].as_array().unwrap();
    assert_eq!(tcs[0]["id"], "call_1_0");
    assert_eq!(tcs[1]["id"], "call_1_1");
    let id2 = tcs[2]["id"].as_str().unwrap();
    assert!(id2.starts_with("call_h") && id2.len() <= MAX_OLLAMA_CALL_ID_LEN);

    assert_eq!(msgs[2]["role"], "tool");
    assert_eq!(msgs[2]["tool_name"], "read_file");
    assert_eq!(msgs[2]["tool_call_id"], "call_1_0");
    assert_eq!(msgs[3]["role"], "tool");
    assert_eq!(msgs[3]["tool_name"], "read_file");
    assert_eq!(msgs[3]["tool_call_id"], "call_1_1");
    assert_eq!(msgs[4]["role"], "tool");
    assert_eq!(msgs[4]["tool_name"], "list_dir");
    assert_eq!(msgs[4]["tool_call_id"], id2);
    assert_eq!(msgs[5]["role"], "user");
    assert_eq!(msgs[5]["content"], "preface summarize");
    assert_eq!(msgs[5]["images"], json!(["AQID"]));

    // Pure functionResponse turn must not emit trailing empty user message
    let pure_fr = json!({
        "contents": [
            { "role": "model", "parts": [{ "functionCall": { "name": "ping", "args": {} } }] },
            { "role": "user", "parts": [{ "functionResponse": { "name": "ping", "response": {} } }, { "text": "" }] }
        ]
    });
    let pure_out =
        translate_gemini_to_ollama_request("kimi-k3.1-pro", pure_fr.to_string().as_bytes(), true)
            .expect("pure fr");
    assert_eq!(pure_out["messages"].as_array().unwrap().len(), 2);
    assert_eq!(pure_out["messages"][1]["role"], "tool");
}

#[test]
fn maps_thinking_config_against_curated_ollama_thinking_support() {
    let req = |cfg: serde_json::Value| {
        json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": { "thinkingConfig": cfg }
        })
    };

    // None / unknown models omit think always
    for model in [
        "mistral-large-4",
        "minimax-m3.1-flash",
        "qwen3:32b",
        "gpt-oss:20b",
    ] {
        let out = translate_gemini_to_ollama_request(
            model,
            req(json!({ "thinkingLevel": "HIGH", "thinkingBudget": 4096 }))
                .to_string()
                .as_bytes(),
            true,
        )
        .unwrap();
        assert!(out.get("think").is_none(), "expected no think for {model}");
    }

    // Bool { default: false } -> gemma4:31b
    assert_eq!(
        translate_gemini_to_ollama_request(
            "gemma4:31b",
            req(json!({ "includeThoughts": true }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        true
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "gemma4:31b",
            req(json!({ "thinkingLevel": "NONE" }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        false
    );

    // Levels { allow_disable: false } -> glm-5.3, gpt-oss:120b
    let disabled_glm = translate_gemini_to_ollama_request(
        "glm-5.3",
        req(json!({ "thinkingLevel": "NONE" }))
            .to_string()
            .as_bytes(),
        true,
    )
    .unwrap();
    assert!(disabled_glm.get("think").is_none());

    assert_eq!(
        translate_gemini_to_ollama_request(
            "glm-5.3",
            req(json!({ "thinkingLevel": "XHIGH" }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        "max"
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "gpt-oss:120b",
            req(json!({ "thinkingLevel": 7 })).to_string().as_bytes(),
            true
        )
        .unwrap()["think"],
        "high"
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "glm-5.3",
            req(json!({ "thinkingLevel": "MEDIUM" }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        "low"
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "gpt-oss:120b",
            req(json!({ "thinkingLevel": "MEDIUM" }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        "medium"
    );

    // Levels { allow_disable: true } -> kimi-k3.1-pro, muse-spark-open
    assert_eq!(
        translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            req(json!({ "thinkingBudget": 0 })).to_string().as_bytes(),
            true
        )
        .unwrap()["think"],
        false
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "muse-spark-open",
            req(json!({ "thinkingLevel": "XHIGH" }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        "xhigh"
    );
}

#[test]
fn translates_tools_with_normalized_schema_and_tool_config_none_and_images() {
    let body = json!({
        "contents": [{
            "role": "user",
            "parts": [
                { "inlineData": { "mimeType": "image/jpeg", "data": "/9j/4AAQ" } },
                { "text": "describe" }
            ]
        }],
        "tools": [{
            "functionDeclarations": [
                {
                    "name": "keep_me",
                    "description": "desc",
                    "parameters": {
                        "type": "OBJECT",
                        "propertyOrdering": ["x"],
                        "properties": { "x": { "type": "STRING", "nullable": true } }
                    }
                },
                { "name": "drop_me", "parameters": { "type": "OBJECT" } }
            ]
        }],
        "toolConfig": {
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["keep_me"]
            }
        }
    });
    let out =
        translate_gemini_to_ollama_request("kimi-k3.1-pro", body.to_string().as_bytes(), true)
            .unwrap();
    assert_eq!(out["messages"][0]["images"], json!(["/9j/4AAQ"]));
    let tools = out["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["function"]["name"], "keep_me");
    assert_eq!(tools[0]["function"]["parameters"]["type"], "object");
    assert!(
        tools[0]["function"]["parameters"]
            .get("propertyOrdering")
            .is_none()
    );
    assert_eq!(
        tools[0]["function"]["parameters"]["properties"]["x"]["type"],
        json!(["string", "null"])
    );

    let none_mode = json!({
        "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
        "tools": [{ "functionDeclarations": [{ "name": "f", "parameters": { "type": "OBJECT" } }] }],
        "toolConfig": { "functionCallingConfig": { "mode": "NONE" } }
    });
    let out_none =
        translate_gemini_to_ollama_request("kimi-k3.1-pro", none_mode.to_string().as_bytes(), true)
            .unwrap();
    assert!(out_none.get("tools").is_none());

    let bad_mime = json!({
        "contents": [{
            "role": "user",
            "parts": [{ "inlineData": { "mimeType": "application/pdf", "data": "AA==" } }]
        }]
    });
    assert!(matches!(
        translate_gemini_to_ollama_request("kimi-k3.1-pro", bad_mime.to_string().as_bytes(), true),
        Err(ProviderError::InvalidRequest(_))
    ));
}

#[test]
fn translates_ndjson_deltas_tool_calls_final_done_chunk_and_usage_metadata() {
    let resp_id = synthesize_ollama_response_id();
    assert!(resp_id.starts_with("agyc-ollama-"));
    assert!(sanitize_response_id(&resp_id).is_some());

    let mut tr = OllamaNdjsonTranslator::with_response_id("kimi-k3.1-pro", resp_id.clone());

    let s1 = tr
        .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","thinking":"think..."},"done":false}"#)
        .unwrap();
    assert_eq!(
        s1.chunks[0]["candidates"][0]["content"]["parts"][0],
        json!({ "text": "think...", "thought": true })
    );

    let s2 = tr
        .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","content":"hi "},"done":false}"#)
        .unwrap();
    assert_eq!(
        s2.chunks[0]["candidates"][0]["content"]["parts"][0],
        json!({ "text": "hi " })
    );

    let s3 = tr
        .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","tool_calls":[{"function":{"name":"read_file","arguments":{"path":"a.rs"}}},{"id":"call_xyz","function":{"name":"list_dir","arguments":{}}}]},"done":false}"#)
        .unwrap();
    assert!(tr.emitted_tool_calls());
    let p3 = &s3.chunks[0]["candidates"][0]["content"]["parts"];
    assert_eq!(p3[0]["functionCall"]["id"], "call_ollama_1");
    assert_eq!(p3[1]["functionCall"]["id"], "call_xyz");

    let s4 = tr
        .push_line(br#"{"model":"kimi-k3.1-pro","message":{"role":"assistant","content":"done!"},"done":true,"done_reason":"stop","prompt_eval_count":100,"prompt_eval_cached_count":40,"eval_count":25}"#)
        .unwrap();
    let final_chunk = &s4.chunks[0];
    assert_eq!(final_chunk["candidates"][0]["finishReason"], "STOP");
    assert_eq!(
        final_chunk["candidates"][0]["content"]["parts"][0]["text"],
        "done!"
    );
    assert_eq!(final_chunk["responseId"], resp_id);
    assert_eq!(final_chunk["modelVersion"], "kimi-k3.1-pro");
    assert_eq!(
        final_chunk["usageMetadata"],
        json!({
            "promptTokenCount": 100,
            "cachedContentTokenCount": 40,
            "candidatesTokenCount": 25,
            "totalTokenCount": 125
        })
    );
    assert!(tr.finish().unwrap().is_empty());
}

#[test]
fn translates_unary_generate_content_response_with_thinking_content_tools_and_usage() {
    let body = json!({
        "model": "kimi-k3.1-pro",
        "message": {
            "role": "assistant",
            "thinking": "let me check",
            "content": "checking",
            "tool_calls": [{ "function": { "name": "ls", "arguments": { "dir": "." } } }]
        },
        "done": true,
        "done_reason": "length",
        "prompt_eval_count": 50,
        "prompt_eval_cached_count": 0,
        "eval_count": 10
    });
    let (status, out) =
        translate_ollama_unary_response("kimi-k3.1-pro", body.to_string().as_bytes())
            .expect("unary");
    assert_eq!(status, 200);
    assert_eq!(out["candidates"][0]["finishReason"], "MAX_TOKENS");
    let parts = out["candidates"][0]["content"]["parts"].as_array().unwrap();
    assert_eq!(parts[0], json!({ "text": "let me check", "thought": true }));
    assert_eq!(parts[1], json!({ "text": "checking" }));
    assert_eq!(parts[2]["functionCall"]["name"], "ls");
    assert!(sanitize_response_id(out["responseId"].as_str().unwrap()).is_some());
    assert_eq!(out["modelVersion"], "kimi-k3.1-pro");
    assert!(
        out["usageMetadata"]
            .get("cachedContentTokenCount")
            .is_none()
    );
    assert_eq!(out["usageMetadata"]["totalTokenCount"], 60);
}

#[test]
fn translates_mid_stream_ndjson_error_to_sanitized_sse_error_and_terminal_err_and_rejects_eof_without_done()
 {
    let mut tr = OllamaNdjsonTranslator::new("kimi-k3.1-pro");
    let step = tr
        .push_line(br#"{"error":"upstream failed with key AIzaSySecret123"}"#)
        .expect("returns translation with terminal_error");
    assert!(step.terminal_error.is_some());
    assert_eq!(step.chunks[0]["error"]["code"], 502);
    assert!(!step.chunks[0].to_string().contains("AIzaSySecret123"));

    let mut tr2 = OllamaNdjsonTranslator::new("kimi-k3.1-pro");
    tr2.push_line(br#"{"message":{"content":"partial"},"done":false}"#)
        .unwrap();
    assert!(matches!(tr2.finish(), Err(ProviderError::Upstream(_))));
}

#[test]
fn maps_all_curated_ollama_thinking_efforts_to_exact_api_chat_think_values() {
    let req = |cfg: serde_json::Value| {
        json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": { "thinkingConfig": cfg }
        })
    };

    // 1. Every Levels model maps Antigravity's string & numeric thinkingLevel cleanly.
    struct EffortCase {
        level_str: &'static str,
        level_num: i64,
        expected_think: &'static str,
    }
    struct ModelEffortSpec {
        model: &'static str,
        levels: &'static [EffortCase],
    }
    const LEVEL_CASES: &[ModelEffortSpec] = &[
        ModelEffortSpec {
            model: "kimi-k3.1-pro",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "MEDIUM",
                    level_num: 2,
                    expected_think: "medium",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
                EffortCase {
                    level_str: "MAX",
                    level_num: 6,
                    expected_think: "max",
                },
            ],
        },
        ModelEffortSpec {
            model: "glm-5.3",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
                EffortCase {
                    level_str: "MAX",
                    level_num: 6,
                    expected_think: "max",
                },
            ],
        },
        ModelEffortSpec {
            model: "deepseek-v4-pro:0813",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
                EffortCase {
                    level_str: "MAX",
                    level_num: 6,
                    expected_think: "max",
                },
            ],
        },
        ModelEffortSpec {
            model: "muse-spark-open",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "MEDIUM",
                    level_num: 2,
                    expected_think: "medium",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
                EffortCase {
                    level_str: "XHIGH",
                    level_num: 7,
                    expected_think: "xhigh",
                },
            ],
        },
        ModelEffortSpec {
            model: "deepseek-v4.1-flash",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
                EffortCase {
                    level_str: "MAX",
                    level_num: 6,
                    expected_think: "max",
                },
            ],
        },
        ModelEffortSpec {
            model: "deepseek-v4.1-flash:1214",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
                EffortCase {
                    level_str: "MAX",
                    level_num: 6,
                    expected_think: "max",
                },
            ],
        },
        ModelEffortSpec {
            model: "glm-5.3-flash",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
                EffortCase {
                    level_str: "MAX",
                    level_num: 6,
                    expected_think: "max",
                },
            ],
        },
        ModelEffortSpec {
            model: "gpt-oss:120b",
            levels: &[
                EffortCase {
                    level_str: "LOW",
                    level_num: 1,
                    expected_think: "low",
                },
                EffortCase {
                    level_str: "MEDIUM",
                    level_num: 2,
                    expected_think: "medium",
                },
                EffortCase {
                    level_str: "HIGH",
                    level_num: 3,
                    expected_think: "high",
                },
            ],
        },
    ];

    for spec in LEVEL_CASES {
        for case in spec.levels {
            let out_str = translate_gemini_to_ollama_request(
                spec.model,
                req(json!({ "includeThoughts": true, "thinkingLevel": case.level_str }))
                    .to_string()
                    .as_bytes(),
                true,
            )
            .unwrap();
            assert_eq!(
                out_str["think"], case.expected_think,
                "{} string {}",
                spec.model, case.level_str
            );

            let out_num = translate_gemini_to_ollama_request(
                spec.model,
                req(json!({ "includeThoughts": true, "thinkingLevel": case.level_num }))
                    .to_string()
                    .as_bytes(),
                true,
            )
            .unwrap();
            assert_eq!(
                out_num["think"], case.expected_think,
                "{} numeric {}",
                spec.model, case.level_num
            );
        }
    }

    // Verify numeric 4 (MINIMAL), 5/100 (EXTRA_HIGH), 200 (MAX) match genaisdk.toGenaiThinkingLevel.
    assert_eq!(
        translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            req(json!({ "thinkingLevel": 4 })).to_string().as_bytes(),
            true
        )
        .unwrap()["think"],
        "low"
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "muse-spark-open",
            req(json!({ "thinkingLevel": 5 })).to_string().as_bytes(),
            true
        )
        .unwrap()["think"],
        "xhigh"
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "muse-spark-open",
            req(json!({ "thinkingLevel": 100 })).to_string().as_bytes(),
            true
        )
        .unwrap()["think"],
        "xhigh"
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            req(json!({ "thinkingLevel": 200 })).to_string().as_bytes(),
            true
        )
        .unwrap()["think"],
        "max"
    );

    // Distinct Max vs XHigh preference: Max prefers "max" over "xhigh", XHigh prefers "xhigh" over "max".
    assert_eq!(
        translate_gemini_to_ollama_request(
            "kimi-k3.1-pro",
            req(json!({ "thinkingLevel": "MAX" }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        "max"
    );
    assert_eq!(
        translate_gemini_to_ollama_request(
            "muse-spark-open",
            req(json!({ "thinkingLevel": "XHIGH" }))
                .to_string()
                .as_bytes(),
            true
        )
        .unwrap()["think"],
        "xhigh"
    );

    // 2. Bool models: language_server 1-slot sentinel {includeThoughts: true, thinkingBudget: 0}
    // must enable thinking (think: true), while thinkingBudget: 0 alone or includeThoughts: false disables it.
    for model in ["hy4", "mimo-v2.6-pro", "gemma4:31b"] {
        let ls_sentinel = translate_gemini_to_ollama_request(
            model,
            req(json!({ "includeThoughts": true, "thinkingBudget": 0 }))
                .to_string()
                .as_bytes(),
            true,
        )
        .unwrap();
        assert_eq!(
            ls_sentinel["think"], true,
            "{model} with includeThoughts:true + thinkingBudget:0 must emit think:true"
        );

        let budget_zero_only = translate_gemini_to_ollama_request(
            model,
            req(json!({ "thinkingBudget": 0 })).to_string().as_bytes(),
            true,
        )
        .unwrap();
        assert_eq!(
            budget_zero_only["think"], false,
            "{model} with thinkingBudget:0 alone must emit think:false"
        );

        let explicit_off = translate_gemini_to_ollama_request(
            model,
            req(json!({ "includeThoughts": false, "thinkingBudget": 0 }))
                .to_string()
                .as_bytes(),
            true,
        )
        .unwrap();
        assert_eq!(
            explicit_off["think"], false,
            "{model} with includeThoughts:false + thinkingBudget:0 must emit think:false"
        );

        let level_off = translate_gemini_to_ollama_request(
            model,
            req(json!({ "thinkingLevel": "OFF" }))
                .to_string()
                .as_bytes(),
            true,
        )
        .unwrap();
        assert_eq!(
            level_off["think"], false,
            "{model} with thinkingLevel:OFF must emit think:false"
        );
    }

    // 3. None models omit think even when thinkingLevel/includeThoughts are sent.
    for model in ["mistral-large-4", "minimax-m3.1-flash"] {
        let out = translate_gemini_to_ollama_request(
            model,
            req(json!({ "includeThoughts": true, "thinkingLevel": "HIGH" }))
                .to_string()
                .as_bytes(),
            true,
        )
        .unwrap();
        assert!(out.get("think").is_none(), "{model} must omit think");
    }
}

#[test]
fn multi_turn_serialized_request_preserves_byte_for_byte_prefix_stability() {
    let huge_id =
        "call_very_long_identifier_exceeding_sixty_four_characters_for_fnv1a_hashing_check";
    assert!(huge_id.len() > MAX_OLLAMA_CALL_ID_LEN);

    let tools_canonical = json!([{
        "functionDeclarations": [
            {
                "name": "read_file",
                "description": "Read a file",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "path": { "type": "STRING" },
                        "encoding": { "type": "STRING", "nullable": true }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": "list_dir",
                "description": "List directory",
                "parameters": {
                    "type": "OBJECT",
                    "properties": {
                        "recursive": { "type": "BOOLEAN" },
                        "dir": { "type": "STRING" }
                    }
                }
            }
        ]
    }]);

    let tools_shuffled = serde_json::from_str::<Value>(
        r#"[{
            "functionDeclarations": [
                {
                    "parameters": {
                        "required": ["path"],
                        "properties": {
                            "encoding": { "nullable": true, "type": "STRING" },
                            "path": { "type": "STRING" }
                        },
                        "type": "OBJECT"
                    },
                    "description": "Read a file",
                    "name": "read_file"
                },
                {
                    "parameters": {
                        "properties": {
                            "dir": { "type": "STRING" },
                            "recursive": { "type": "BOOLEAN" }
                        },
                        "type": "OBJECT"
                    },
                    "name": "list_dir",
                    "description": "List directory"
                }
            ]
        }]"#,
    )
    .unwrap();

    let sys = json!({ "parts": [{ "text": "System prompt" }] });
    let gen_cfg = json!({
        "temperature": 0.2,
        "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "MAX" }
    });

    let turn1_contents = json!([
        { "role": "user", "parts": [{ "text": "Inspect repo" }] }
    ]);
    let req_t1 = translate_gemini_to_ollama_request(
        "kimi-k3.1-pro",
        json!({
            "systemInstruction": sys,
            "contents": turn1_contents,
            "tools": tools_canonical,
            "generationConfig": gen_cfg
        })
        .to_string()
        .as_bytes(),
        true,
    )
    .unwrap();

    let turn2_contents = json!([
        { "role": "user", "parts": [{ "text": "Inspect repo" }] },
        {
            "role": "model",
            "parts": [
                { "text": "thinking turn 1", "thought": true, "thoughtSignature": "sig-a" },
                { "functionCall": { "name": "read_file", "args": { "path": "a.rs", "encoding": "utf-8" } } },
                { "functionCall": { "name": "read_file", "args": { "path": "b.rs", "encoding": "utf-8" } } },
                { "functionCall": { "id": huge_id, "name": "list_dir", "args": { "dir": "src", "recursive": true } } }
            ]
        },
        {
            "role": "user",
            "parts": [
                { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 12 } } },
                { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 34 } } },
                { "functionResponse": { "id": huge_id, "name": "list_dir", "response": { "entries": ["lib.rs"] } } }
            ]
        }
    ]);
    let req_t2 = translate_gemini_to_ollama_request(
        "kimi-k3.1-pro",
        json!({
            "systemInstruction": sys,
            "contents": turn2_contents,
            "tools": tools_canonical,
            "generationConfig": gen_cfg
        })
        .to_string()
        .as_bytes(),
        true,
    )
    .unwrap();

    let turn3_contents = json!([
        { "role": "user", "parts": [{ "text": "Inspect repo" }] },
        {
            "role": "model",
            "parts": [
                { "text": "thinking turn 1", "thought": true, "thoughtSignature": "sig-a" },
                { "functionCall": { "name": "read_file", "args": { "path": "a.rs", "encoding": "utf-8" } } },
                { "functionCall": { "name": "read_file", "args": { "path": "b.rs", "encoding": "utf-8" } } },
                { "functionCall": { "id": huge_id, "name": "list_dir", "args": { "dir": "src", "recursive": true } } }
            ]
        },
        {
            "role": "user",
            "parts": [
                { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 12 } } },
                { "functionResponse": { "name": "read_file", "response": { "ok": true, "bytes": 34 } } },
                { "functionResponse": { "id": huge_id, "name": "list_dir", "response": { "entries": ["lib.rs"] } } }
            ]
        },
        {
            "role": "model",
            "parts": [
                { "text": "thinking turn 2", "thought": true },
                { "text": "Found lib.rs" }
            ]
        },
        { "role": "user", "parts": [{ "text": "Now inspect Cargo.toml" }] }
    ]);
    let req_t3 = translate_gemini_to_ollama_request(
        "kimi-k3.1-pro",
        json!({
            "systemInstruction": sys,
            "contents": turn3_contents,
            "tools": tools_canonical,
            "generationConfig": gen_cfg
        })
        .to_string()
        .as_bytes(),
        true,
    )
    .unwrap();

    // Shuffled JSON object key order in parameters & args must produce identical bytes.
    let turn2_shuffled_contents = serde_json::from_str::<Value>(
        &turn2_contents
            .to_string()
            .replace(
                r#""args":{"path":"a.rs","encoding":"utf-8"}"#,
                r#""args":{"encoding":"utf-8","path":"a.rs"}"#,
            )
            .replace(
                r#""args":{"dir":"src","recursive":true}"#,
                r#""args":{"recursive":true,"dir":"src"}"#,
            ),
    )
    .unwrap();
    let req_t2_shuffled = translate_gemini_to_ollama_request(
        "kimi-k3.1-pro",
        json!({
            "generationConfig": gen_cfg,
            "tools": tools_shuffled,
            "contents": turn2_shuffled_contents,
            "systemInstruction": sys
        })
        .to_string()
        .as_bytes(),
        true,
    )
    .unwrap();

    assert_eq!(
        serde_json::to_vec(&req_t2).unwrap(),
        serde_json::to_vec(&req_t2_shuffled).unwrap(),
        "Shuffled JSON object keys must serialize to identical /api/chat bytes"
    );

    // Constant scalar & tools fields across Turn 1 -> Turn 2 -> Turn 3.
    for field in ["model", "stream", "think", "options", "tools"] {
        assert_eq!(
            serde_json::to_vec(&req_t1[field]).unwrap(),
            serde_json::to_vec(&req_t2[field]).unwrap(),
            "{field} changed between Turn 1 and Turn 2"
        );
        assert_eq!(
            serde_json::to_vec(&req_t2[field]).unwrap(),
            serde_json::to_vec(&req_t3[field]).unwrap(),
            "{field} changed between Turn 2 and Turn 3"
        );
    }

    // Byte-for-byte prefix equality on serialized messages[..N].
    let msgs_t1 = req_t1["messages"].as_array().unwrap();
    let msgs_t2 = req_t2["messages"].as_array().unwrap();
    let msgs_t3 = req_t3["messages"].as_array().unwrap();
    assert_eq!(msgs_t1.len(), 2);
    assert_eq!(msgs_t2.len(), 6);
    assert_eq!(msgs_t3.len(), 8);

    assert_eq!(
        serde_json::to_vec(msgs_t1).unwrap(),
        serde_json::to_vec(&msgs_t2[..msgs_t1.len()]).unwrap(),
        "Turn 2 message prefix must match Turn 1 byte-for-byte"
    );
    assert_eq!(
        serde_json::to_vec(msgs_t2).unwrap(),
        serde_json::to_vec(&msgs_t3[..msgs_t2.len()]).unwrap(),
        "Turn 3 message prefix must match Turn 2 byte-for-byte"
    );

    // Stable tool_calls[].id and tool_call_id across Turn 2 and Turn 3.
    assert_eq!(msgs_t2[2]["tool_calls"], msgs_t3[2]["tool_calls"]);
    for idx in 3..=5 {
        assert_eq!(msgs_t2[idx]["tool_call_id"], msgs_t3[idx]["tool_call_id"]);
    }
}

#[test]
fn translate_gemini_to_ollama_request_with_effort_overrides_think_without_thinking_config() {
    let plain_body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
    let high_cfg_body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH"}}}"#;

    // Bool-thinking model (`gemma4:31b`): On -> true, Off -> false even when thinkingConfig omitted or set to HIGH.
    let gemma_on = translate_gemini_to_ollama_request_with_effort(
        "gemma4:31b",
        plain_body,
        true,
        Some(RoutingEffort::On),
    )
    .unwrap();
    assert_eq!(gemma_on["think"], json!(true));

    let gemma_off = translate_gemini_to_ollama_request_with_effort(
        "gemma4:31b",
        high_cfg_body,
        false,
        Some(RoutingEffort::Off),
    )
    .unwrap();
    assert_eq!(gemma_off["think"], json!(false));

    // Levels-thinking model (`kimi-k3.1-pro`): On -> default ("max"), XHigh -> "max", Off -> false.
    let kimi_on = translate_gemini_to_ollama_request_with_effort(
        "kimi-k3.1-pro",
        plain_body,
        true,
        Some(RoutingEffort::On),
    )
    .unwrap();
    assert_eq!(kimi_on["think"], json!("max"));

    let kimi_med = translate_gemini_to_ollama_request_with_effort(
        "kimi-k3.1-pro",
        plain_body,
        true,
        Some(RoutingEffort::Medium),
    )
    .unwrap();
    assert_eq!(kimi_med["think"], json!("medium"));

    let kimi_xhigh = translate_gemini_to_ollama_request_with_effort(
        "kimi-k3.1-pro",
        plain_body,
        true,
        Some(RoutingEffort::XHigh),
    )
    .unwrap();
    assert_eq!(kimi_xhigh["think"], json!("max"));

    let kimi_off = translate_gemini_to_ollama_request_with_effort(
        "kimi-k3.1-pro",
        high_cfg_body,
        true,
        Some(RoutingEffort::Off),
    )
    .unwrap();
    assert_eq!(kimi_off["think"], json!(false));

    // `glm-5.3` (`allow_disable: false`) omits `think` on `Off` rather than sending `false`.
    let glm_off = translate_gemini_to_ollama_request_with_effort(
        "glm-5.3",
        plain_body,
        true,
        Some(RoutingEffort::Off),
    )
    .unwrap();
    assert!(glm_off.get("think").is_none());

    // `minimax-m3.1-flash` (`OllamaThinkingSupport::None`) omits `think` on any effort.
    let none_high = translate_gemini_to_ollama_request_with_effort(
        "minimax-m3.1-flash",
        plain_body,
        true,
        Some(RoutingEffort::High),
    )
    .unwrap();
    assert!(none_high.get("think").is_none());
}
