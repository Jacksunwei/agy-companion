use std::path::Path;

use crate::{
    ChatCompletionCapabilities, Config, ConfigPatch, CoreError, CustomEndpointConfig,
    CustomManualModelConfig, CustomMaxTokensField, CustomReasoningEchoField,
    CustomReasoningRequestFormat, MAX_CUSTOM_ENDPOINT_NAME_LEN, MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS,
    MAX_CUSTOM_ENDPOINTS, MAX_CUSTOM_MODELS_PER_ENDPOINT, ProvidersConfigPatch,
};

fn sample_endpoint(id: &str) -> CustomEndpointConfig {
    CustomEndpointConfig {
        id: id.to_string(),
        name: "DeepSeek".to_string(),
        base_url: "https://api.deepseek.com/v1".to_string(),
        enabled: true,
        preset: Some("deepseek".to_string()),
        enabled_models: vec!["deepseek-chat".to_string(), "deepseek-reasoner".to_string()],
        manual_models: vec![CustomManualModelConfig {
            id: "deepseek-reasoner".to_string(),
            display_name: Some("DeepSeek R1".to_string()),
        }],
        model_metadata: std::collections::BTreeMap::new(),
        timeout_secs: 600,
        session_id_header: crate::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
        capabilities: None,
    }
}

#[test]
fn custom_endpoints_default_omission_load_and_unknown_preset_resilience() {
    let def = Config::default();
    assert!(def.providers.custom_endpoints.is_empty());
    assert!(def.providers.is_default());
    def.validate().expect("default validates");

    // Empty custom_endpoints is omitted from serialized config.json
    let def_val = serde_json::to_value(&def).expect("serialize default");
    assert!(def_val["providers"].get("custom_endpoints").is_none());

    // Unknown preset string on disk MUST load cleanly and resolve to generic defaults
    let future_json = r#"{
        "schema_version": 1,
        "providers": {
            "custom_endpoints": [
                {
                    "id": "future-gw",
                    "name": "Future Gateway",
                    "base_url": "https://api.future.example/v1",
                    "preset": "some-future-preset",
                    "enabled_models": ["future-model-max"]
                }
            ]
        }
    }"#;
    let loaded =
        Config::from_json_str(future_json, Path::new("future.json")).expect("unknown preset loads");
    assert!(!loaded.providers.is_default());
    let ep = &loaded.providers.custom_endpoints[0];
    assert_eq!(ep.preset.as_deref(), Some("some-future-preset"));
    assert_eq!(ep.timeout_secs, 600);
    assert!(ep.enabled);
    assert_eq!(
        ep.effective_capabilities(),
        ChatCompletionCapabilities::generic_defaults()
    );

    // Known preset resolves preset capabilities unless overridden explicitly
    let mut ds = sample_endpoint("deepseek");
    assert_eq!(
        ds.effective_capabilities().reasoning_text_echo_field,
        Some(CustomReasoningEchoField::ReasoningContent)
    );
    let override_caps = ChatCompletionCapabilities {
        reasoning_text_echo_field: Some(CustomReasoningEchoField::Reasoning),
        reasoning_request_format: CustomReasoningRequestFormat::OpenRouterObject,
        max_tokens_field: CustomMaxTokensField::MaxCompletionTokens,
        send_stream_options_include_usage: false,
        repair_stringified_tool_args: false,
    };
    ds.capabilities = Some(override_caps);
    assert_eq!(ds.effective_capabilities(), override_caps);
}

#[test]
fn custom_endpoints_validation_enforces_limits_ssrf_and_uniqueness() {
    // 1. 16 endpoints accepted, 17 rejected (MAX_CUSTOM_ENDPOINTS = 16)
    let mut exact_max_endpoints = Config::default();
    exact_max_endpoints.providers.custom_endpoints = (0..MAX_CUSTOM_ENDPOINTS)
        .map(|i| {
            let mut ep = sample_endpoint(&format!("ep-{i}"));
            ep.name = format!("Endpoint {i}");
            ep
        })
        .collect();
    exact_max_endpoints
        .validate()
        .expect("MAX_CUSTOM_ENDPOINTS (16) must validate");

    let mut too_many = Config::default();
    too_many.providers.custom_endpoints = (0..=MAX_CUSTOM_ENDPOINTS)
        .map(|i| {
            let mut ep = sample_endpoint(&format!("ep-{i}"));
            ep.name = format!("Endpoint {i}");
            ep
        })
        .collect();
    assert!(matches!(
        too_many.validate(),
        Err(CoreError::InvalidField { .. })
    ));

    // 2. Duplicate endpoint ID rejected, case-insensitive duplicate name rejected
    let mut dup_id = Config::default();
    let mut second_id = sample_endpoint("deepseek");
    second_id.name = "DeepSeek Backup".to_string();
    dup_id.providers.custom_endpoints = vec![sample_endpoint("deepseek"), second_id];
    assert!(matches!(
        dup_id.validate(),
        Err(CoreError::InvalidField { .. })
    ));

    let mut dup_name = Config::default();
    let mut second_name = sample_endpoint("deepseek-backup");
    second_name.name = "deepseek".to_string();
    dup_name.providers.custom_endpoints = vec![sample_endpoint("deepseek"), second_name];
    assert!(matches!(
        dup_name.validate(),
        Err(CoreError::InvalidField { .. })
    ));

    // 2b. Reserved built-in provider names rejected (case-insensitive & collapsed whitespace)
    for reserved in [
        "AI Studio",
        "codex",
        "Ollama",
        "ollama  local",
        "OpenRouter",
        "opencode go",
    ] {
        let mut cfg = Config::default();
        let mut ep = sample_endpoint("custom-ep");
        ep.name = reserved.to_string();
        cfg.providers.custom_endpoints = vec![ep];
        assert!(
            matches!(cfg.validate(), Err(CoreError::InvalidField { .. })),
            "expected reserved name rejection for '{reserved}'"
        );
    }

    // 3. Name bounds and control chars rejected
    for bad_name in [
        "",
        "   ",
        "bad\nname",
        &"n".repeat(MAX_CUSTOM_ENDPOINT_NAME_LEN + 1),
    ] {
        let mut cfg = Config::default();
        let mut ep = sample_endpoint("ep");
        ep.name = bad_name.to_string();
        cfg.providers.custom_endpoints = vec![ep];
        assert!(
            matches!(cfg.validate(), Err(CoreError::InvalidField { .. })),
            "expected InvalidField for name '{bad_name}'"
        );
    }

    // 4. Remote HTTP and IPv6 [::1] rejected, IPv4/localhost loopback HTTP allowed (S3)
    for forbidden_http in [
        "http://api.deepseek.com/v1",
        "http://[::1]:8000/v1",
        "http://[::1]:8000",
    ] {
        let mut bad_http = Config::default();
        let mut ep = sample_endpoint("remote");
        ep.base_url = forbidden_http.to_string();
        bad_http.providers.custom_endpoints = vec![ep];
        assert!(
            matches!(bad_http.validate(), Err(CoreError::InvalidBaseUrl { .. })),
            "expected InvalidBaseUrl for '{forbidden_http}'"
        );
    }

    for loopback in ["http://127.0.0.1:4000/v1", "http://localhost:8000"] {
        let mut ok_local = Config::default();
        let mut ep = sample_endpoint("local");
        ep.base_url = loopback.to_string();
        ok_local.providers.custom_endpoints = vec![ep];
        ok_local.validate().expect("loopback HTTP allowed");
    }

    // 5. Timeout bounds 1..=3600
    let mut zero_to = Config::default();
    let mut ep = sample_endpoint("ep");
    ep.timeout_secs = 0;
    zero_to.providers.custom_endpoints = vec![ep];
    assert!(matches!(zero_to.validate(), Err(CoreError::InvalidTimeout)));

    let mut over_to = Config::default();
    let mut ep = sample_endpoint("ep");
    ep.timeout_secs = MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS + 1;
    over_to.providers.custom_endpoints = vec![ep];
    assert!(matches!(
        over_to.validate(),
        Err(CoreError::InvalidField { .. })
    ));

    // 6. Duplicate enabled_models, 128 ok / 129 rejected for enabled_models & manual_models, and slug > 256 rejected
    let mut dup_enabled = Config::default();
    let mut ep = sample_endpoint("ep");
    ep.enabled_models = vec!["m1".to_string(), "m1".to_string()];
    dup_enabled.providers.custom_endpoints = vec![ep];
    assert!(matches!(
        dup_enabled.validate(),
        Err(CoreError::InvalidModel { .. })
    ));

    let mut max_models_ok = Config::default();
    let mut ep = sample_endpoint("ep");
    ep.enabled_models = (0..MAX_CUSTOM_MODELS_PER_ENDPOINT)
        .map(|i| format!("model-{i}"))
        .collect();
    ep.manual_models = (0..MAX_CUSTOM_MODELS_PER_ENDPOINT)
        .map(|i| CustomManualModelConfig {
            id: format!("manual-{i}"),
            display_name: Some(format!("Manual {i}")),
        })
        .collect();
    max_models_ok.providers.custom_endpoints = vec![ep];
    max_models_ok
        .validate()
        .expect("MAX_CUSTOM_MODELS_PER_ENDPOINT (128) must validate");

    let mut too_many_models = Config::default();
    let mut ep = sample_endpoint("ep");
    ep.enabled_models = (0..=MAX_CUSTOM_MODELS_PER_ENDPOINT)
        .map(|i| format!("model-{i}"))
        .collect();
    too_many_models.providers.custom_endpoints = vec![ep];
    assert!(matches!(
        too_many_models.validate(),
        Err(CoreError::InvalidModel { .. })
    ));

    let mut too_many_manual = Config::default();
    let mut ep = sample_endpoint("ep");
    ep.manual_models = (0..=MAX_CUSTOM_MODELS_PER_ENDPOINT)
        .map(|i| CustomManualModelConfig {
            id: format!("manual-{i}"),
            display_name: None,
        })
        .collect();
    too_many_manual.providers.custom_endpoints = vec![ep];
    assert!(matches!(
        too_many_manual.validate(),
        Err(CoreError::InvalidModel { .. })
    ));

    let mut dup_manual = Config::default();
    let mut ep = sample_endpoint("ep");
    ep.manual_models = vec![
        CustomManualModelConfig {
            id: "m1".to_string(),
            display_name: None,
        },
        CustomManualModelConfig {
            id: "m1".to_string(),
            display_name: Some("M1".to_string()),
        },
    ];
    dup_manual.providers.custom_endpoints = vec![ep];
    assert!(matches!(
        dup_manual.validate(),
        Err(CoreError::InvalidModel { .. })
    ));

    // Endpoint ID length 32 + ~-heavy model <= 128 can exceed 256 encoded slug
    let mut slug_overflow = Config::default();
    let mut ep = sample_endpoint(&"a".repeat(32));
    ep.enabled_models = vec!["~".repeat(110)];
    slug_overflow.providers.custom_endpoints = vec![ep];
    assert!(matches!(
        slug_overflow.validate(),
        Err(CoreError::InvalidModel { .. })
    ));
}

#[test]
fn custom_endpoints_transactional_patch_normalizes_and_rolls_back() {
    let mut cfg = Config::default();
    let mut ep = sample_endpoint("deepseek");
    ep.name = "  DeepSeek API  ".to_string();
    ep.base_url = "  https://api.deepseek.com/v1  ".to_string();
    ep.manual_models = vec![CustomManualModelConfig {
        id: "  deepseek-reasoner  ".to_string(),
        display_name: Some("  DeepSeek\x07 R1  ".to_string()),
    }];

    cfg.apply_patch(ConfigPatch {
        providers: Some(ProvidersConfigPatch {
            custom_endpoints: Some(vec![ep]),
            ..Default::default()
        }),
        ..Default::default()
    })
    .expect("valid custom_endpoints patch succeeds");

    let saved = &cfg.providers.custom_endpoints[0];
    assert_eq!(saved.name, "DeepSeek API");
    assert_eq!(saved.base_url, "https://api.deepseek.com/v1");
    assert_eq!(saved.manual_models[0].id, "deepseek-reasoner");
    assert_eq!(
        saved.manual_models[0].display_name.as_deref(),
        Some("DeepSeek R1")
    );

    let before = cfg.clone();
    let mut bad_ep = sample_endpoint("bad");
    bad_ep.base_url = "http://evil.example.com/v1".to_string();
    let err = cfg
        .apply_patch(ConfigPatch {
            providers: Some(ProvidersConfigPatch {
                custom_endpoints: Some(vec![bad_ep]),
                ..Default::default()
            }),
            ..Default::default()
        })
        .expect_err("non-loopback http must roll back");
    assert!(matches!(err, CoreError::InvalidBaseUrl { .. }));
    assert_eq!(cfg, before);
}

#[test]
fn custom_endpoints_model_metadata_omission_precedence_and_validation() {
    use crate::config::CustomModelMetadata;
    use crate::models::RoutingEffort;

    let ep = sample_endpoint("deepseek");
    let json = serde_json::to_value(&ep).expect("serialize");
    assert!(json.get("model_metadata").is_none());

    // Precedence: manual_models > model_metadata.display_name > model_id
    let mut ep2 = sample_endpoint("deepseek");
    ep2.model_metadata.insert(
        "deepseek-flash".to_string(),
        CustomModelMetadata {
            display_name: Some("DeepSeek-V4.1-Flash".to_string()),
            context_window: Some(1_048_576),
            max_output_tokens: Some(393_216),
            supports_images: Some(true),
            effort_levels: vec![RoutingEffort::Low, RoutingEffort::High, RoutingEffort::Max],
            default_effort: Some(RoutingEffort::High),
        },
    );
    ep2.model_metadata.insert(
        "deepseek-reasoner".to_string(),
        CustomModelMetadata {
            display_name: Some("Should Lose".to_string()),
            ..CustomModelMetadata::default()
        },
    );
    assert_eq!(
        ep2.resolve_model_display_name("deepseek-flash"),
        "DeepSeek-V4.1-Flash"
    );
    assert_eq!(
        ep2.resolve_model_display_name("deepseek-reasoner"),
        "DeepSeek R1"
    );
    assert_eq!(
        ep2.resolve_model_display_name("deepseek-chat"),
        "deepseek-chat"
    );
    assert!(ep2.validate().is_ok());

    // Round-trip preserves effort_levels and default_effort in lowercase wire form
    let serialized = serde_json::to_value(&ep2).expect("serialize");
    let flash_meta = &serialized["model_metadata"]["deepseek-flash"];
    assert_eq!(
        flash_meta["effort_levels"],
        serde_json::json!(["low", "high", "max"])
    );
    assert_eq!(flash_meta["default_effort"], serde_json::json!("high"));
    let roundtrip: CustomEndpointConfig = serde_json::from_value(serialized).expect("deserialize");
    assert_eq!(roundtrip, ep2);

    // Validation rejects oversized/control-char/blank display names
    let mut bad = sample_endpoint("deepseek");
    bad.model_metadata.insert(
        "deepseek-flash".to_string(),
        CustomModelMetadata {
            display_name: Some("bad\nname".to_string()),
            ..CustomModelMetadata::default()
        },
    );
    assert!(bad.validate().is_err());

    let mut blank = sample_endpoint("deepseek");
    blank.model_metadata.insert(
        "deepseek-flash".to_string(),
        CustomModelMetadata {
            display_name: Some("   ".to_string()),
            ..CustomModelMetadata::default()
        },
    );
    assert!(blank.validate().is_err());

    // Validation rejects zero context_window / max_output_tokens
    let mut zero_ctx = sample_endpoint("deepseek");
    zero_ctx.model_metadata.insert(
        "deepseek-flash".to_string(),
        CustomModelMetadata {
            context_window: Some(0),
            ..CustomModelMetadata::default()
        },
    );
    assert!(zero_ctx.validate().is_err());

    let mut zero_out = sample_endpoint("deepseek");
    zero_out.model_metadata.insert(
        "deepseek-flash".to_string(),
        CustomModelMetadata {
            max_output_tokens: Some(0),
            ..CustomModelMetadata::default()
        },
    );
    assert!(zero_out.validate().is_err());

    // Validation rejects duplicate effort_levels and invalid default_effort
    let mut dup_effort = sample_endpoint("deepseek");
    dup_effort.model_metadata.insert(
        "deepseek-flash".to_string(),
        CustomModelMetadata {
            effort_levels: vec![RoutingEffort::Low, RoutingEffort::Low],
            ..CustomModelMetadata::default()
        },
    );
    assert!(dup_effort.validate().is_err());

    let mut bad_default = sample_endpoint("deepseek");
    bad_default.model_metadata.insert(
        "deepseek-flash".to_string(),
        CustomModelMetadata {
            effort_levels: vec![RoutingEffort::Low, RoutingEffort::High],
            default_effort: Some(RoutingEffort::Medium),
            ..CustomModelMetadata::default()
        },
    );
    assert!(bad_default.validate().is_err());
}

#[test]
fn custom_endpoints_session_id_header_defaults_omission_disable_and_validation() {
    let ep = sample_endpoint("deepseek");
    let json = serde_json::to_value(&ep).expect("serialize");
    assert!(
        json.get("session_id_header").is_none(),
        "default x-session-id must be omitted from config.json"
    );
    assert_eq!(ep.effective_session_id_header(), Some("x-session-id"));

    let mut disabled = sample_endpoint("deepseek");
    disabled.session_id_header = String::new();
    let disabled_json = serde_json::to_value(&disabled).expect("serialize");
    assert_eq!(disabled_json["session_id_header"], serde_json::json!(""));
    assert_eq!(disabled.effective_session_id_header(), None);
    assert!(disabled.validate().is_ok());

    let mut custom = sample_endpoint("ocgogo");
    custom.session_id_header = "x-opencode-session".to_string();
    assert_eq!(
        custom.effective_session_id_header(),
        Some("x-opencode-session")
    );
    assert!(custom.validate().is_ok());

    let mut unnormalized = sample_endpoint("ocgogo");
    unnormalized.session_id_header = "X-Opencode-Session".to_string();
    assert!(unnormalized.validate().is_err());

    for forbidden in [
        "Authorization",
        "Host",
        "Cookie",
        "x-api-key",
        "bad\nheader",
        "bad header",
        "bad_header",
    ] {
        let mut bad = sample_endpoint("bad");
        bad.session_id_header = forbidden.to_string();
        assert!(bad.validate().is_err(), "expected error for {forbidden:?}");
    }
}
