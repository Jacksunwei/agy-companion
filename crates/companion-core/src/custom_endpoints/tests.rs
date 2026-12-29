use super::*;

#[test]
fn builtin_deepseek_preset_matches_contract() {
    let deepseek = find_custom_endpoint_preset("deepseek").expect("deepseek preset exists");
    assert_eq!(deepseek.id, "deepseek");
    assert_eq!(deepseek.name, "DeepSeek");
    assert_eq!(deepseek.default_base_url, "https://api.deepseek.com/v1");
    assert_eq!(
        deepseek.key_portal_url,
        Some("https://platform.deepseek.com/api_keys")
    );
    assert_eq!(
        deepseek.key_portal_display,
        Some("platform.deepseek.com/api_keys")
    );
    assert_eq!(
        deepseek.default_capabilities.reasoning_text_echo_field,
        Some(CustomReasoningEchoField::ReasoningContent)
    );
    assert_eq!(
        deepseek
            .default_capabilities
            .reasoning_text_echo_field
            .map(CustomReasoningEchoField::as_str),
        Some("reasoning_content")
    );
    assert_eq!(
        deepseek.default_capabilities.reasoning_request_format,
        CustomReasoningRequestFormat::OpenAiEffort
    );
    assert_eq!(
        deepseek.default_capabilities.max_tokens_field,
        CustomMaxTokensField::MaxTokens
    );
    assert!(
        deepseek
            .default_capabilities
            .send_stream_options_include_usage
    );
    assert!(deepseek.default_capabilities.repair_stringified_tool_args);
    assert_eq!(find_custom_endpoint_preset("nonexistent"), None);
}

#[test]
fn chat_completion_capabilities_serde_defaults_and_roundtrip() {
    let parsed: ChatCompletionCapabilities = serde_json::from_str("{}").expect("empty object");
    assert_eq!(parsed, ChatCompletionCapabilities::default());
    assert!(parsed.send_stream_options_include_usage);
    assert!(!parsed.repair_stringified_tool_args);
    assert_eq!(parsed.reasoning_text_echo_field, None);
    assert_eq!(
        parsed.reasoning_request_format,
        CustomReasoningRequestFormat::None
    );
    assert_eq!(parsed.max_tokens_field, CustomMaxTokensField::MaxTokens);

    let full = ChatCompletionCapabilities {
        reasoning_text_echo_field: Some(CustomReasoningEchoField::Reasoning),
        reasoning_request_format: CustomReasoningRequestFormat::OpenRouterObject,
        max_tokens_field: CustomMaxTokensField::MaxCompletionTokens,
        send_stream_options_include_usage: false,
        repair_stringified_tool_args: true,
    };
    let json = serde_json::to_string(&full).expect("serialize");
    let roundtrip: ChatCompletionCapabilities = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(roundtrip, full);
    assert_eq!(CustomReasoningEchoField::Reasoning.as_str(), "reasoning");

    let generic = ChatCompletionCapabilities::generic_defaults();
    assert_eq!(generic.reasoning_text_echo_field, None);
    assert_eq!(
        generic.reasoning_request_format,
        CustomReasoningRequestFormat::OpenAiEffort
    );
    assert_eq!(generic.max_tokens_field, CustomMaxTokensField::MaxTokens);
    assert!(generic.send_stream_options_include_usage);
    assert!(generic.repair_stringified_tool_args);
}

#[test]
fn validate_custom_endpoint_id_enforces_bijective_bounds() {
    let max_32 = "a".repeat(MAX_CUSTOM_ENDPOINT_ID_LEN);
    for valid in ["deepseek", "a", "0", "my-vllm-1", "a-b-c", max_32.as_str()] {
        assert_eq!(
            validate_custom_endpoint_id(valid).unwrap(),
            valid,
            "expected valid id '{valid}'"
        );
    }

    let over_32 = "a".repeat(MAX_CUSTOM_ENDPOINT_ID_LEN + 1);
    for bad in [
        "",
        " ",
        " deepseek",
        "deepseek ",
        "DeepSeek",
        "my_vllm",
        "my--vllm",
        "-leading",
        "trailing-",
        "a~b",
        "a..b",
        "a/b",
        "a\\b",
        "a.b",
        over_32.as_str(),
    ] {
        assert!(
            validate_custom_endpoint_id(bad).is_err(),
            "expected rejection for '{bad}'"
        );
    }
}

#[test]
fn validate_custom_model_id_enforces_bounds_and_slug_limit() {
    assert_eq!(
        validate_custom_model_id("  deepseek-reasoner  ").unwrap(),
        "deepseek-reasoner"
    );
    for valid in [
        "deepseek-chat",
        "meta-llama/Llama-3.3-70B:free",
        "my--model--v2",
        "ep-20250101-abcdef",
        "org/model~tag",
    ] {
        assert_eq!(validate_custom_model_id(valid).unwrap(), valid);
    }

    let over_128 = "m".repeat(MAX_CUSTOM_MODEL_ID_LEN + 1);
    let escaped_over_256 = "~".repeat(125);
    for bad in [
        "",
        "   ",
        "\tdeepseek-chat",
        "deepseek-chat\n",
        "has space",
        ".",
        "..",
        "foo..bar",
        "foo\\bar",
        "foo?bar",
        "foo#bar",
        "foo%20bar",
        "foo;bar",
        "non-ascii-\u{00e9}",
        over_128.as_str(),
        escaped_over_256.as_str(),
    ] {
        assert!(
            validate_custom_model_id(bad).is_err(),
            "expected rejection for '{bad:?}'"
        );
    }
}

#[test]
fn derive_custom_endpoint_id_slugifies_and_rejects_non_ascii() {
    assert_eq!(derive_custom_endpoint_id("DeepSeek").unwrap(), "deepseek");
    assert_eq!(
        derive_custom_endpoint_id("  My   Local--Gateway! ").unwrap(),
        "my-local-gateway"
    );
    assert_eq!(
        derive_custom_endpoint_id("xLLM.app / Prod").unwrap(),
        "xllm-app-prod"
    );
    let long_name = format!("{}---end", "a".repeat(40));
    let truncated = derive_custom_endpoint_id(&long_name).unwrap();
    assert_eq!(truncated.len(), MAX_CUSTOM_ENDPOINT_ID_LEN);
    assert!(truncated.chars().all(|c| c == 'a'));

    let trail_dash = format!("{}-tail", "a".repeat(MAX_CUSTOM_ENDPOINT_ID_LEN - 1));
    assert_eq!(
        derive_custom_endpoint_id(&trail_dash).unwrap(),
        "a".repeat(MAX_CUSTOM_ENDPOINT_ID_LEN - 1)
    );

    for empty_or_non_ascii in ["", "   ", "---", "本地网关", "日本語!"] {
        assert!(
            derive_custom_endpoint_id(empty_or_non_ascii).is_err(),
            "expected rejection for '{empty_or_non_ascii}'"
        );
    }
}

#[test]
fn reserved_custom_endpoint_names_match_case_and_whitespace() {
    for reserved in [
        "AI Studio",
        "ai   studio",
        "CODEX",
        "ollama",
        "Ollama  Local",
        "openrouter",
        "OpenCode Go",
        "  opencode   go  ",
    ] {
        assert!(
            is_reserved_custom_endpoint_name(reserved),
            "expected reserved name '{reserved}'"
        );
    }
    for allowed in ["DeepSeek", "My Ollama Proxy", "OpenRouter Relay", "Local"] {
        assert!(
            !is_reserved_custom_endpoint_name(allowed),
            "expected allowed name '{allowed}'"
        );
    }
}
