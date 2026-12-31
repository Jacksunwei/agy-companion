use super::*;

#[test]
fn curated_catalog_order_labels_and_presets_roundtrip() {
    assert_eq!(CURATED_GEMINI_MODELS.len(), 6);
    let ids: Vec<&str> = CURATED_GEMINI_MODELS.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        vec![
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-helium",
            "gemini-4-hydrogen",
            "gemini-4-argon",
            "gemini-3.8-flash",
        ]
    );
    let labels: Vec<&str> = CURATED_GEMINI_MODELS
        .iter()
        .map(|m| m.short_label)
        .collect();
    assert_eq!(
        labels,
        vec![
            "4 Carbon",
            "4 Neon",
            "Helium",
            "4 Hydrogen",
            "4 Argon",
            "3.8 Flash"
        ]
    );
    let helium = CURATED_GEMINI_MODELS
        .iter()
        .find(|m| m.id == "gemini-helium")
        .expect("helium entry");
    assert_eq!(helium.display_name, "Gemini Helium");
    let hydrogen = CURATED_GEMINI_MODELS
        .iter()
        .find(|m| m.id == "gemini-4-hydrogen")
        .expect("hydrogen entry");
    assert_eq!(hydrogen.display_name, "Gemini 4 Hydrogen");
    assert_eq!(DEFAULT_GEMINI_MODEL, "gemini-helium");
    assert!(ids.contains(&DEFAULT_GEMINI_MODEL));
    assert!(validate_gemini_model(DEFAULT_GEMINI_MODEL).is_ok());

    for model in CURATED_GEMINI_MODELS {
        assert_eq!(model.context_window, DEFAULT_GEMINI_CONTEXT_WINDOW);
        assert_eq!(model.max_output_tokens, DEFAULT_GEMINI_MAX_OUTPUT_TOKENS);
        assert_eq!(model.compaction_window, 835_584);
        assert!(model.compaction_window < model.context_window - model.max_output_tokens);
    }

    let presets = curated_model_presets();
    assert_eq!(presets.len(), 6);
    let json = serde_json::to_string(&presets).expect("serialize presets");
    let parsed: Vec<ModelPreset> = serde_json::from_str(&json).expect("deserialize presets");
    assert_eq!(parsed, presets);
}

#[test]
fn is_supported_gemini_model_accepts_3_8_plus_and_4_plus_and_rejects_legacy_or_malformed() {
    for ok in [
        "gemini-4-carbon",
        "gemini-4-neon",
        "gemini-helium",
        "gemini-helium-preview",
        "gemini-4-hydrogen",
        "gemini-4-argon",
        "gemini-4.1-pro",
        "gemini-5-pro",
        "gemini-5.0-flash",
        "gemini-6-ultra",
        "gemini-3.8-flash",
        "gemini-3.8-flash-preview",
        "gemini-3.8",
        "gemini-3.9-pro",
        "gemini-3.10-flash",
    ] {
        assert!(is_supported_gemini_model(ok), "expected supported: '{ok}'");
    }

    for bad in [
        "gemini-3.7-flash",
        "gemini-3.0-pro",
        "gemini-3-pro",
        "gemini-2.5-pro",
        "gemini-2.0-flash",
        "gemini-1.5-pro",
        "gemini-3",
        "gemini-4",
        "gemini-5",
        "gemini-4-",
        "gemini-4.",
        "gemini-5-",
        "gemini-5.",
        "gemini-helium-",
        "gemini-helium.",
        "gemini-heliumx",
        "gemini-pro",
        "gemini-4hydrogen",
        "gemini-5pro",
        "gemini-3.8-",
        "gemini-3.8flash",
        "gemini-",
        "gemini-abc",
        "models/gemini-4-hydrogen",
        "gemma3:4b",
        "gpt-4o",
        "",
    ] {
        assert!(
            !is_supported_gemini_model(bad),
            "expected rejected: '{bad}'"
        );
    }
}

#[test]
fn validate_gemini_model_rejects_syntax_and_unsupported_accepts_5_and_3_9() {
    for ok in [
        "gemini-helium",
        "gemini-helium-preview",
        "gemini-4-hydrogen",
        "gemini-5-pro",
        "gemini-5.0-flash",
        "gemini-3.9-pro",
    ] {
        assert!(validate_gemini_model(ok).is_ok(), "expected ok for '{ok}'");
    }

    for bad in [
        "../evil",
        "gemini-4-hydrogen?key=x",
        "gemini-4-hydrogen#f",
        "gemini-4-hydrogen/foo",
        "gemini-4-hydrogen%2f",
        "gemini-4-hydrogen;x",
        "gemini-4-hydrogen\n",
        "  gemini-4-hydrogen",
        "gemini-3.7-flash",
        "gemini-5",
        "gemini-5-",
        "gemini-5.",
        "gemini-5pro",
        "gemini-helium-",
        "gemini-helium.",
        "gemini-heliumx",
    ] {
        assert!(
            matches!(
                validate_gemini_model(bad),
                Err(CoreError::InvalidModel { .. })
            ),
            "expected InvalidModel for '{bad}'"
        );
    }
}

#[test]
fn parse_gemini_version_pair_handles_major_minor_and_models_prefix() {
    assert_eq!(parse_gemini_version_pair("gemini-4-hydrogen"), (4, 0));
    assert_eq!(parse_gemini_version_pair("gemini-4.1-pro"), (4, 1));
    assert_eq!(parse_gemini_version_pair("gemini-5-pro"), (5, 0));
    assert_eq!(parse_gemini_version_pair("models/gemini-5.2-flash"), (5, 2));
    assert_eq!(parse_gemini_version_pair("gemini-3.8-flash"), (3, 8));
    assert_eq!(parse_gemini_version_pair("gemini-3.10-flash"), (3, 10));
    assert_eq!(parse_gemini_version_pair("gpt-4o"), (0, 0));
    assert_eq!(parse_gemini_version_pair("gemini-pro"), (0, 0));
}

#[test]
fn model_capability_sort_key_orders_by_capability_and_prefix_invariance() {
    let mut models = vec![
        "gpt-4o",
        "gemini-3.8-pro",
        "gemini-3.8-flash",
        "gemini-3.9-pro",
        "gemini-3.10-pro",
        "gemini-4-alpha",
        "gemini-4.1-pro",
        "gemini-5-pro",
        "gemini-4-argon",
        "gemini-helium",
        "gemini-4-hydrogen",
        "gemini-4-neon",
        "gemini-4-carbon",
        "gemini-helium-preview",
    ];
    models.sort_by_key(|m| model_capability_sort_key(m));
    assert_eq!(
        models,
        vec![
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-helium",
            "gemini-4-hydrogen",
            "gemini-4-argon",
            "gemini-5-pro",
            "gemini-4.1-pro",
            "gemini-4-alpha",
            "gemini-helium-preview",
            "gemini-3.10-pro",
            "gemini-3.9-pro",
            "gemini-3.8-flash",
            "gemini-3.8-pro",
            "gpt-4o",
        ]
    );

    assert_eq!(
        model_capability_sort_key("models/gemini-helium"),
        model_capability_sort_key("gemini-helium")
    );
    assert_eq!(model_capability_sort_key("gemini-helium").0, 2);
    assert_eq!(model_capability_sort_key("gemini-4-hydrogen").0, 3);
    assert_eq!(model_capability_sort_key("gemini-helium-preview").0, 5);
    assert!(
        model_capability_sort_key("gemini-helium-preview")
            > model_capability_sort_key("gemini-4-argon")
    );
    assert!(
        model_capability_sort_key("gemini-helium-preview")
            < model_capability_sort_key("gemini-3.9-pro")
    );
    assert!(
        model_capability_sort_key("gemini-helium-preview")
            < model_capability_sort_key("gemini-3.8-flash")
    );
}

#[test]
fn is_discoverable_chat_model_filters_non_chat_and_legacy() {
    for ok in [
        "gemini-helium",
        "gemini-4-hydrogen",
        "gemini-5-pro",
        "gemini-3.9-pro",
        "gemini-3.8-flash",
    ] {
        assert!(
            is_discoverable_chat_model(ok),
            "expected chat model: '{ok}'"
        );
    }
    for bad in [
        "gemini-4-flash-tts",
        "gemini-4-flash-TTS",
        "gemini-4-transcribe",
        "gemini-4-image",
        "gemini-4-live",
        "gemini-4-translate",
        "gemini-4-embedding",
        "gemini-2.5-pro",
        "gemini-5-pro/../x",
        "gemini-5-pro?k=v",
        "gemini-5-pro#frag",
        "gemini-5-pro%2f",
        "gemini-5-pro;param",
    ] {
        assert!(
            !is_discoverable_chat_model(bad),
            "expected filtered out: '{bad}'"
        );
    }
}

#[test]
fn rejects_unicode_control_whitespace_and_smuggling_in_default_model() {
    use crate::config::Config;

    let bad_models = [
        // Unicode C1 control & Unicode whitespace
        "gemini-4-hydrogen\u{0085}",
        "gemini-4-hydrogen\u{0090}",
        "gemini-4-hydrogen\u{009b}",
        "gemini-4-hydrogen\u{00a0}",
        "gemini-4-hydrogen\u{2003}",
        "gemini-4-hydrogen\u{3000}",
        // Invisible, zero-width & bidi format chars
        "gemini-4-hydrogen\u{200b}",
        "gemini-4-hydrogen\u{200c}",
        "gemini-4-hydrogen\u{200d}",
        "gemini-4-hydrogen\u{feff}",
        "gemini-4-hydrogen\u{2060}",
        "gemini-4-hydrogen\u{00ad}",
        "gemini-4-hydrogen\u{202e}",
        // ASCII control & whitespace
        "gemini-4-hydrogen\0",
        "gemini-4-hydrogen\r",
        "gemini-4-hydrogen\x7f",
        "gemini-4-hydrogen\t",
        " gemini-4-hydrogen",
        "gemini-4-hydrogen ",
        // Bare dot & percent-encoded / matrix smuggling in model segment
        ".",
        "gemini-4-hydrogen%2f..%2fevil",
        "gemini-4-hydrogen%3fkey=secret",
        "gemini-4-hydrogen%23frag",
        "gemini-4-hydrogen;param",
    ];

    for bad_model in bad_models {
        assert!(
            matches!(
                validate_gemini_model(bad_model),
                Err(CoreError::InvalidModel { .. })
            ),
            "expected InvalidModel from validate_gemini_model for '{bad_model:?}'"
        );
        let mut cfg = Config::default();
        cfg.providers.gemini.default_model = bad_model.to_string();
        assert!(
            matches!(cfg.validate(), Err(CoreError::InvalidModel { .. })),
            "expected InvalidModel from Config::validate for '{bad_model:?}'"
        );
    }
}

#[test]
fn accepts_valid_default_models_and_rejects_pre_38_models_without_false_positives() {
    use crate::config::Config;

    let valid_models = [
        "gemini-helium",
        "gemini-helium-preview",
        "gemini-4-hydrogen",
        "gemini-4-argon",
        "gemini-4-neon",
        "gemini-4-carbon",
        "gemini-4.1-pro",
        "gemini-5-pro",
        "gemini-5.0-flash",
        "gemini-30-pro",
        "gemini-40-flash",
        "gemini-3.8-flash",
        "gemini-3.8-flash-preview",
        "gemini-3.9-pro",
        "gemini-3.10-flash",
    ];

    for good_model in valid_models {
        assert!(
            validate_gemini_model(good_model).is_ok(),
            "false positive rejection for valid model '{good_model}'"
        );
        let mut cfg = Config::default();
        cfg.providers.gemini.default_model = good_model.to_string();
        assert!(
            cfg.validate().is_ok(),
            "false positive rejection for valid default_model '{good_model}'"
        );
    }

    let pre_38_models = [
        "gemini-3.7-flash",
        "gemini-3.6-flash",
        "gemini-3.5-flash-lite",
        "gemini-3.1-pro-preview",
        "gemini-3.1-flash-lite-preview",
        "gemini-3.0-pro",
        "gemini-3-flash-preview",
        "gemini-2.5-pro",
        "gemini-3.8-",
        "gemini-3.8flash",
        "gemini-helium-",
        "gemini-helium.",
        "gemini-heliumx",
    ];

    for old_model in pre_38_models {
        assert!(
            matches!(
                validate_gemini_model(old_model),
                Err(CoreError::InvalidModel { .. })
            ),
            "expected pre-3.8 or malformed model '{old_model}' to be rejected"
        );
        let mut cfg = Config::default();
        cfg.providers.gemini.default_model = old_model.to_string();
        assert!(
            matches!(cfg.validate(), Err(CoreError::InvalidModel { .. })),
            "expected Config::validate to reject '{old_model}'"
        );
    }
}

#[test]
fn default_enabled_gemini_models_and_normalization_preserve_order_and_reject_invalid() {
    assert_eq!(
        DEFAULT_ENABLED_GEMINI_MODELS,
        &["gemini-4-neon", "gemini-helium"]
    );
    let defaults = default_enabled_gemini_models();
    assert_eq!(defaults.len(), 2);
    for model in &defaults {
        assert!(validate_gemini_model(model).is_ok());
    }

    // Empty list is valid (non-destructive pause).
    assert_eq!(
        normalize_enabled_gemini_models(Vec::new()).unwrap(),
        Vec::<String>::new()
    );

    // Duplicates are deduplicated preserving first-seen order.
    let deduped = normalize_enabled_gemini_models(vec![
        "gemini-4-neon".to_string(),
        "gemini-4-carbon".to_string(),
        "gemini-4-neon".to_string(),
        "gemini-3.8-flash".to_string(),
        "gemini-4-carbon".to_string(),
    ])
    .unwrap();
    assert_eq!(
        deduped,
        vec![
            "gemini-4-neon".to_string(),
            "gemini-4-carbon".to_string(),
            "gemini-3.8-flash".to_string(),
        ]
    );

    // Invalid model IDs fail closed with InvalidModel.
    for bad in [
        "gemini-2.5-pro",
        "../evil",
        "",
        "gemini-5",
        " gemini-4-carbon",
    ] {
        assert!(
            matches!(
                normalize_enabled_gemini_models(vec![
                    "gemini-4-carbon".to_string(),
                    bad.to_string(),
                ]),
                Err(CoreError::InvalidModel { .. })
            ),
            "expected InvalidModel for '{bad}'"
        );
    }
}

#[test]
fn gemini_model_id_enforces_128_char_length_cap() {
    let prefix = "gemini-4-";
    let at_limit = format!("{prefix}{}", "a".repeat(128 - prefix.len()));
    assert_eq!(at_limit.len(), 128);
    assert!(is_supported_gemini_model(&at_limit));
    assert!(validate_gemini_model(&at_limit).is_ok());

    let over_limit = format!("{prefix}{}", "a".repeat(129 - prefix.len()));
    assert_eq!(over_limit.len(), 129);
    assert!(!is_supported_gemini_model(&over_limit));
    assert!(matches!(
        validate_gemini_model(&over_limit),
        Err(CoreError::InvalidModel { .. })
    ));

    let huge = format!("{prefix}{}", "a".repeat(1200));
    assert!(!is_supported_gemini_model(&huge));
    assert!(matches!(
        validate_gemini_model(&huge),
        Err(CoreError::InvalidModel { .. })
    ));
}

#[test]
fn curated_codex_catalog_order_labels_metadata_and_presets_roundtrip() {
    assert_eq!(CURATED_CODEX_MODELS.len(), 4);
    let ids: Vec<&str> = CURATED_CODEX_MODELS.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        vec![
            "gpt-6.3-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6-luna",
        ]
    );
    let labels: Vec<&str> = CURATED_CODEX_MODELS.iter().map(|m| m.short_label).collect();
    assert_eq!(labels, vec!["6.3 Astra", "6.2 Sol", "6.1 Terra", "6 Luna"]);
    assert_eq!(DEFAULT_CODEX_MODEL, "gpt-6.2-sol");
    assert_eq!(
        DEFAULT_ENABLED_CODEX_MODELS,
        &["gpt-6.3-astra", "gpt-6.2-sol"]
    );
    assert_eq!(
        default_enabled_codex_models(),
        vec!["gpt-6.3-astra".to_string(), "gpt-6.2-sol".to_string()]
    );

    let astra = find_curated_codex_model("gpt-6.3-astra").expect("astra");
    assert_eq!(astra.context_window, 1_050_000);
    assert_eq!(astra.max_output_tokens, 128_000);
    assert_eq!(astra.compaction_window, 783_700);
    assert_eq!(astra.reasoning_efforts, &["low", "medium", "high", "xhigh"]);
    assert!(astra.default_enabled);

    let sol = find_curated_codex_model("gpt-6.2-sol").expect("sol");
    assert_eq!(sol.context_window, 1_050_000);
    assert_eq!(sol.compaction_window, 783_700);
    assert!(sol.default_enabled);

    let terra = find_curated_codex_model("gpt-6.1-terra").expect("terra");
    assert_eq!(terra.context_window, 1_050_000);
    assert_eq!(terra.compaction_window, 783_700);
    assert_eq!(terra.reasoning_efforts, &["low", "medium", "high"]);
    assert!(!terra.default_enabled);

    let luna = find_curated_codex_model("gpt-6-luna").expect("luna");
    assert_eq!(luna.context_window, 1_050_000);
    assert_eq!(luna.compaction_window, 783_700);
    assert!(!luna.default_enabled);
    assert!(find_curated_codex_model("gpt-5.4").is_none());

    for model in CURATED_CODEX_MODELS {
        assert_eq!(
            model.compaction_window,
            compute_compaction_window(model.context_window, model.max_output_tokens)
        );
        assert!(model.compaction_window < model.context_window - model.max_output_tokens);
    }

    let presets = curated_codex_model_presets();
    assert_eq!(presets.len(), 4);
    let json = serde_json::to_string(&presets).expect("serialize presets");
    let parsed: Vec<ModelPreset> = serde_json::from_str(&json).expect("deserialize presets");
    assert_eq!(parsed, presets);
}

#[test]
fn compute_compaction_window_handles_curated_fallback_underflow_zero_and_u64_max() {
    assert_eq!(COMPACTION_WINDOW_PERCENT, 85);
    // Curated Codex: (1_050_000 - 128_000) * 85 / 100 = 922_000 * 85 / 100 = 783_700
    assert_eq!(compute_compaction_window(1_050_000, 128_000), 783_700);
    // Fallback Codex: (272_000 - 128_000) * 85 / 100 = 144_000 * 85 / 100 = 122_400
    assert_eq!(
        compute_compaction_window(
            FALLBACK_CODEX_CONTEXT_WINDOW,
            FALLBACK_CODEX_MAX_OUTPUT_TOKENS
        ),
        122_400
    );
    // Curated Gemini: (1_048_576 - 65_536) * 85 / 100 = 983_040 * 85 / 100 = 835_584
    assert_eq!(
        compute_compaction_window(
            DEFAULT_GEMINI_CONTEXT_WINDOW,
            DEFAULT_GEMINI_MAX_OUTPUT_TOKENS
        ),
        835_584
    );
    // Underflow / equal bounds saturate at 0
    assert_eq!(compute_compaction_window(128_000, 128_000), 0);
    assert_eq!(compute_compaction_window(64_000, 128_000), 0);
    // Zero inputs
    assert_eq!(compute_compaction_window(0, 0), 0);
    assert_eq!(compute_compaction_window(0, 65_536), 0);
    // Overflow safety on u64::MAX (uses u128 intermediate)
    let expected_max = ((u64::MAX as u128) * 85 / 100) as u64;
    assert_eq!(compute_compaction_window(u64::MAX, 0), expected_max);
}

#[test]
fn codex_compaction_window_constants_and_validation_boundaries() {
    assert_eq!(DEFAULT_CODEX_COMPACTION_WINDOW, 258_000);
    assert_eq!(CODEX_COMPACTION_WINDOW_MEDIUM, 500_000);
    assert_eq!(CODEX_COMPACTION_WINDOW_MAX, 783_700);
    assert_eq!(MIN_CODEX_COMPACTION_WINDOW, 64_000);
    assert_eq!(MAX_CODEX_COMPACTION_WINDOW, 783_700);

    for valid in [64_000, 258_000, 500_000, 783_700] {
        assert!(
            validate_codex_compaction_window(valid).is_ok(),
            "expected valid compaction window: {valid}"
        );
    }

    for invalid in [0, 63_999, 783_701, u64::MAX] {
        assert!(
            matches!(
                validate_codex_compaction_window(invalid),
                Err(CoreError::InvalidField { ref field, .. }) if field == "codex.compaction_window"
            ),
            "expected InvalidField for compaction window {invalid}"
        );
    }
}

#[test]
fn validate_and_classify_codex_models_enforce_slug_bounds_and_reject_gemini_collision() {
    for ok in [
        "gpt-6.2-astra",
        "gpt-6.2-sol",
        "gpt-6.1-terra",
        "gpt-6-luna",
        "gpt-7.0-nova_1",
        "codex-mini-latest",
        "custom_model.v2",
    ] {
        assert!(validate_codex_model(ok).is_ok(), "expected valid: '{ok}'");
    }

    // Exact 128-char boundary accepted; 129+ rejected.
    let at_limit = format!("gpt-6-{}", "a".repeat(MAX_CODEX_MODEL_LEN - "gpt-6-".len()));
    assert_eq!(at_limit.len(), MAX_CODEX_MODEL_LEN);
    assert!(validate_codex_model(&at_limit).is_ok());
    assert!(is_codex_model(&at_limit));

    let over_limit = format!(
        "gpt-6-{}",
        "a".repeat(MAX_CODEX_MODEL_LEN + 1 - "gpt-6-".len())
    );
    assert!(matches!(
        validate_codex_model(&over_limit),
        Err(CoreError::InvalidModel { .. })
    ));
    assert!(!is_codex_model(&over_limit));

    // Invalid syntax and Gemini prefix collisions rejected.
    for bad in [
        "",
        " ",
        ".hidden",
        "-leading-dash",
        "_leading_underscore",
        "gpt-6..astra",
        "../evil",
        "gpt-6.2-sol/foo",
        "gpt-6.2-sol?k=v",
        "gpt-6.2-sol#frag",
        "gpt-6.2-sol%2f",
        "gpt-6.2-sol;x",
        "gpt-6.2-sol\n",
        "gpt-6.2-sol\0",
        " gpt-6.2-sol",
        "gpt-6.2-sol ",
        "gemini",
        "GEMINI",
        "gemini-4-hydrogen",
        "Gemini-4-Carbon",
        "gemini.custom",
    ] {
        assert!(
            matches!(
                validate_codex_model(bad),
                Err(CoreError::InvalidModel { .. })
            ),
            "expected InvalidModel for '{bad:?}'"
        );
        assert!(
            !is_codex_model(bad),
            "expected !is_codex_model for '{bad:?}'"
        );
    }

    // Non-Gemini arbitrary slugs validate in config but are not auto-dispatched as Codex.
    assert!(validate_codex_model("claude-4-opus").is_ok());
    assert!(!is_codex_model("claude-4-opus"));
    assert!(!is_codex_model("gpt-"));
    assert!(!is_codex_model("codex-"));
    assert!(!is_codex_model("GPT-"));
    assert!(!is_codex_model("CODEX-"));
    assert!(!is_codex_model("gpt--"));
    assert!(!is_codex_model("gpt-."));
    assert!(!is_codex_model("gpt-_"));
    assert!(!is_codex_model("codex--"));
    assert!(is_codex_model("gpt-6.2-astra"));
    assert!(is_codex_model("GPT-6.3-Preview"));
    assert!(is_codex_model("codex-next"));
}

#[test]
fn normalize_enabled_codex_models_supports_empty_pause_dedup_and_fail_closed() {
    assert_eq!(
        normalize_enabled_codex_models(Vec::new()).unwrap(),
        Vec::<String>::new()
    );

    let deduped = normalize_enabled_codex_models(vec![
        "gpt-6.2-sol".to_string(),
        "gpt-6.3-astra".to_string(),
        "gpt-6.2-sol".to_string(),
        "gpt-6-luna".to_string(),
        "gpt-6.2-astra".to_string(),
    ])
    .unwrap();
    assert_eq!(
        deduped,
        vec![
            "gpt-6.2-sol".to_string(),
            "gpt-6.3-astra".to_string(),
            "gpt-6-luna".to_string(),
        ]
    );

    assert_eq!(
        normalize_enabled_codex_models(vec!["gpt-6.2-astra".to_string()]).unwrap(),
        vec!["gpt-6.3-astra".to_string()]
    );

    for bad in ["gemini-4-hydrogen", "../evil", "", "gpt-6..bad"] {
        assert!(matches!(
            normalize_enabled_codex_models(vec!["gpt-6.2-sol".to_string(), bad.to_string()]),
            Err(CoreError::InvalidModel { .. })
        ));
    }
}

#[test]
fn static_placeholder_lookup_maps_known_enums_and_numeric_aliases() {
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M561"),
        Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-helium",
            display_name: "Gemini Helium",
        })
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M567"),
        lookup_static_placeholder("MODEL_PLACEHOLDER_M561")
    );
    // Historical Hydrogen mappings remain intact for older rows.
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M530"),
        Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "gemini-4-hydrogen",
            display_name: "Gemini 4 Hydrogen",
        })
    );
    assert_eq!(
        lookup_static_placeholder("530"),
        lookup_static_placeholder("MODEL_PLACEHOLDER_M530")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M432").map(|m| m.model_id),
        Some("gemini-4-hydrogen")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M669").map(|m| m.model_id),
        Some("gemini-4-hydrogen")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M535").map(|m| m.model_id),
        Some("gemini-4-neon")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M468").map(|m| m.model_id),
        Some("gemini-4-neon")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M427").map(|m| m.model_id),
        Some("gemini-4-carbon")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M438").map(|m| m.model_id),
        Some("gemini-4-carbon")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M417").map(|m| m.model_id),
        Some("gemini-4-argon")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M670").map(|m| m.model_id),
        Some("gemini-4-argon")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M318").map(|m| m.model_id),
        Some("gemini-3.8-flash")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M322").map(|m| m.model_id),
        Some("gemini-3.8-flash")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M400"),
        Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "claude-opus-5-5",
            display_name: "Claude Opus 5.5",
        })
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M405"),
        Some(StaticPlaceholderMapping {
            provider: "antigravity",
            model_id: "claude-sonnet-5-5",
            display_name: "Claude Sonnet 5.5",
        })
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M50").map(|m| m.model_id),
        Some("gemini-2.5-flash")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M198").map(|m| m.model_id),
        Some("gemini-2.5-flash")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M537").map(|m| m.model_id),
        Some("gemini-pro-orchestrator-neon")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M667").map(|m| m.model_id),
        Some("gemini-pro-orchestrator")
    );
    assert_eq!(
        lookup_static_placeholder("MODEL_PLACEHOLDER_M681").map(|m| m.model_id),
        Some("gemini-pro-orchestrator-argon")
    );
    assert_eq!(lookup_static_placeholder("MODEL_PLACEHOLDER_M9999"), None);
    assert_eq!(
        normalize_placeholder_enum_key("530").as_deref(),
        Some("MODEL_PLACEHOLDER_M530")
    );
    assert_eq!(
        placeholder_numeric_alias("MODEL_PLACEHOLDER_M530").as_deref(),
        Some("530")
    );
}

#[test]
fn upstream_model_catalog_tracks_placeholder_entries_and_versions() {
    let catalog = UpstreamModelCatalog::new();
    assert_eq!(catalog.version(), 0);
    let payload = br#"{
        "models": {
            "gemini-4-hydrogen-tiered-high": {
                "model": "MODEL_PLACEHOLDER_M530",
                "displayName": "Gemini 4 Hydrogen (High)",
                "modelProvider": "MODEL_PROVIDER_GOOGLE",
                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI"
            },
            "companion/gpt-6.2-sol-medium": {
                "model": 356,
                "displayName": "GPT-6.2 Sol (Codex) (Medium)",
                "modelUrl": "gemini-api://gpt-6.2-sol",
                "modelProvider": "MODEL_PROVIDER_GOOGLE",
                "apiProvider": "API_PROVIDER_GOOGLE_GEMINI"
            }
        }
    }"#;
    catalog.update_from_fetch_available_models(payload);
    assert!(catalog.version() > 0);
    let snap = catalog.snapshot();
    let m530 = snap.get("MODEL_PLACEHOLDER_M530").expect("M530 entry");
    assert_eq!(
        m530.model_id.as_deref(),
        Some("gemini-4-hydrogen-tiered-high")
    );
    assert_eq!(
        m530.display_name.as_deref(),
        Some("Gemini 4 Hydrogen (High)")
    );
    let m356 = snap
        .get("MODEL_PLACEHOLDER_M356")
        .expect("M356 numeric normalized");
    assert_eq!(
        m356.model_id.as_deref(),
        Some("companion/gpt-6.2-sol-medium")
    );
    assert_eq!(m356.model_url.as_deref(), Some("gemini-api://gpt-6.2-sol"));
}

#[test]
fn curated_ollama_catalog_order_metadata_and_presets_roundtrip() {
    assert!(CURATED_OLLAMA_MODELS.len() <= 12);
    assert_eq!(CURATED_OLLAMA_MODELS.len(), 12);
    let ids: Vec<&str> = CURATED_OLLAMA_MODELS.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        vec![
            "deepseek-v4-pro:0813",
            "deepseek-v4.1-flash",
            "gemma4:31b",
            "glm-5.3",
            "glm-5.3-flash",
            "gpt-oss:120b",
            "hy4",
            "kimi-k3.1-pro",
            "mimo-v2.6-pro",
            "minimax-m3.1-flash",
            "mistral-large-4",
            "muse-spark-open",
        ]
    );
    let labels: Vec<String> = CURATED_OLLAMA_MODELS
        .iter()
        .map(|m| m.short_label.to_ascii_lowercase())
        .collect();
    let mut sorted_labels = labels.clone();
    sorted_labels.sort();
    assert_eq!(
        labels, sorted_labels,
        "CURATED_OLLAMA_MODELS must be sorted A-Z by short_label"
    );
    assert!(!ids.contains(&"clef:27b"));
    assert_eq!(DEFAULT_OLLAMA_MODEL, "kimi-k3.1-pro");
    assert_eq!(OLLAMA_BACKEND_LABEL, "Ollama");
    assert_eq!(
        DEFAULT_ENABLED_OLLAMA_MODELS,
        &[
            "deepseek-v4.1-flash",
            "gemma4:31b",
            "glm-5.3",
            "kimi-k3.1-pro",
        ]
    );
    assert!(DEFAULT_ENABLED_OLLAMA_MODELS.contains(&DEFAULT_OLLAMA_MODEL));
    let default_enabled = CURATED_OLLAMA_MODELS
        .iter()
        .filter(|m| m.default_enabled)
        .map(|m| m.id)
        .collect::<Vec<_>>();
    assert_eq!(default_enabled, DEFAULT_ENABLED_OLLAMA_MODELS);
    assert_eq!(
        default_enabled_ollama_models(),
        vec![
            "deepseek-v4.1-flash".to_string(),
            "gemma4:31b".to_string(),
            "glm-5.3".to_string(),
            "kimi-k3.1-pro".to_string(),
        ]
    );

    let gemma = find_curated_ollama_model("gemma4:31b").expect("gemma4:31b");
    assert_eq!(gemma.context_window, 262_144);
    assert_eq!(gemma.max_output_tokens, DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS);
    assert_eq!(
        gemma.thinking,
        OllamaThinkingSupport::Bool { default: false }
    );
    assert!(gemma.supports_vision);
    assert!(gemma.default_enabled);

    let gpt_oss = find_curated_ollama_model("gpt-oss:120b").expect("gpt-oss:120b");
    assert_eq!(gpt_oss.context_window, FALLBACK_OLLAMA_CONTEXT_WINDOW);
    assert_eq!(gpt_oss.max_output_tokens, FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS);
    assert_eq!(
        gpt_oss.thinking,
        OllamaThinkingSupport::Levels {
            values: &["low", "medium", "high"],
            default: "medium",
            allow_disable: false,
        }
    );
    assert!(!gpt_oss.supports_vision);
    assert!(!gpt_oss.default_enabled);

    let mistral = find_curated_ollama_model("mistral-large-4").expect("mistral-large-4");
    assert_eq!(mistral.thinking, OllamaThinkingSupport::None);

    let glm = find_curated_ollama_model("glm-5.3").expect("glm-5.3");
    assert_eq!(
        glm.thinking,
        OllamaThinkingSupport::Levels {
            values: &["low", "high", "max"],
            default: "max",
            allow_disable: false,
        }
    );

    let kimi = find_curated_ollama_model("kimi-k3.1-pro").expect("kimi-k3.1-pro");
    assert_eq!(
        kimi.thinking,
        OllamaThinkingSupport::Levels {
            values: &["low", "medium", "high", "max"],
            default: "max",
            allow_disable: true,
        }
    );

    for model in CURATED_OLLAMA_MODELS {
        assert_eq!(model.backend_label, OLLAMA_BACKEND_LABEL);
        assert!(
            !model.publisher.trim().is_empty(),
            "publisher must not be empty for {}",
            model.id
        );
        assert_eq!(
            model.compaction_window,
            compute_compaction_window(model.context_window, model.max_output_tokens)
        );
        assert!(model.compaction_window < model.context_window - model.max_output_tokens);
        assert!(
            ollama_picker_display_name(model.display_name).ends_with("(Ollama)"),
            "picker display name should end with (Ollama): {}",
            model.display_name
        );
    }
    let publishers: Vec<(&str, &str)> = CURATED_OLLAMA_MODELS
        .iter()
        .map(|m| (m.id, m.publisher))
        .collect();
    assert_eq!(
        publishers,
        vec![
            ("deepseek-v4-pro:0813", "DeepSeek"),
            ("deepseek-v4.1-flash", "DeepSeek"),
            ("gemma4:31b", "Google"),
            ("glm-5.3", "Z.ai"),
            ("glm-5.3-flash", "Z.ai"),
            ("gpt-oss:120b", "OpenAI"),
            ("hy4", "Tencent"),
            ("kimi-k3.1-pro", "Moonshot AI"),
            ("mimo-v2.6-pro", "Xiaomi"),
            ("minimax-m3.1-flash", "MiniMax"),
            ("mistral-large-4", "Mistral AI"),
            ("muse-spark-open", "Meta"),
        ]
    );
    assert_eq!(
        ollama_picker_display_name("Gemma 4 31B"),
        "Gemma 4 31B (Ollama)"
    );

    let presets = curated_ollama_model_presets();
    assert_eq!(presets.len(), 12);
    let json = serde_json::to_string(&presets).expect("serialize presets");
    let parsed: Vec<ModelPreset> = serde_json::from_str(&json).expect("deserialize presets");
    assert_eq!(parsed, presets);
}

#[test]
fn validate_and_classify_ollama_models_enforce_colon_tags_bounds_and_reject_gemini_codex() {
    for ok in [
        "kimi-k3.1-pro",
        "gemma4:31b",
        "gpt-oss:120b",
        "deepseek-v4.1-flash:1017",
        "custom_model:v2",
        "qwen3:32b",
        "gpt-oss-120b",
    ] {
        assert!(validate_ollama_model(ok).is_ok(), "expected valid: '{ok}'");
    }

    let at_limit = format!(
        "gemma4:{}",
        "a".repeat(MAX_OLLAMA_MODEL_LEN - "gemma4:".len())
    );
    assert_eq!(at_limit.len(), MAX_OLLAMA_MODEL_LEN);
    assert!(validate_ollama_model(&at_limit).is_ok());

    let over_limit = format!(
        "gemma4:{}",
        "a".repeat(MAX_OLLAMA_MODEL_LEN + 1 - "gemma4:".len())
    );
    assert!(matches!(
        validate_ollama_model(&over_limit),
        Err(CoreError::InvalidModel { .. })
    ));

    for bad in [
        "",
        " ",
        ".hidden",
        "-leading-dash",
        "_leading_underscore",
        ":leading-colon",
        "gemma4:",
        "gemma4::31b",
        "gemma4:-31b",
        "a:b:c",
        "gemma4..31b",
        "../evil",
        "gemma4/31b",
        "gemma4\\31b",
        "gemma4?k=v",
        "gemma4#frag",
        "gemma4%2f",
        "gemma4;x",
        "gemma4\n",
        "gemma4\0",
        "gemma4\u{200b}",
        " gemma4:31b",
        "gemma4:31b ",
        "gemini",
        "GEMINI",
        "gemini-4-hydrogen",
        "Gemini-4-Carbon",
        "gemini.custom",
        "gemini:latest",
        "gpt-6.2-sol",
        "GPT-6.2-Astra",
        "codex-next",
    ] {
        assert!(
            matches!(
                validate_ollama_model(bad),
                Err(CoreError::InvalidModel { .. })
            ),
            "expected InvalidModel for '{bad:?}'"
        );
        assert!(
            !is_ollama_model(bad),
            "expected !is_ollama_model for '{bad:?}'"
        );
    }

    for expected_ollama in [
        "kimi-k3.1-pro",
        "gemma4:31b",
        "gpt-oss:120b",
        "gpt-oss:20b",
        "gpt-oss-120b",
        "gemma3:27b",
        "qwen3:32b",
        "llama4:scout",
    ] {
        assert!(
            is_ollama_model(expected_ollama),
            "expected is_ollama_model('{expected_ollama}')"
        );
    }
    for not_ollama in ["claude-4-opus", "gemini-4-hydrogen", "gpt-6.2-sol"] {
        assert!(
            !is_ollama_model(not_ollama),
            "expected !is_ollama_model('{not_ollama}')"
        );
    }
}

#[test]
fn is_codex_model_excludes_gpt_oss_variants_across_delimiters() {
    for gpt_oss in [
        "gpt-oss:120b",
        "gpt-oss:20b",
        "gpt-oss-120b",
        "gpt-oss-20b",
        "GPT-OSS-120B",
        "gpt-oss",
    ] {
        assert!(
            !is_codex_model(gpt_oss),
            "expected !is_codex_model('{gpt_oss}')"
        );
    }
    assert!(is_codex_model("gpt-6.2-sol"));
    assert!(is_codex_model("gpt-5.4"));
}

#[test]
fn normalize_enabled_ollama_models_supports_empty_pause_dedup_and_fail_closed() {
    assert_eq!(
        normalize_enabled_ollama_models(Vec::new()).unwrap(),
        Vec::<String>::new()
    );

    let deduped = normalize_enabled_ollama_models(vec![
        "deepseek-v4.1-flash:1017".to_string(),
        "deepseek-v4.1-flash:1214".to_string(),
        "gemma4:31b".to_string(),
        "kimi-k3.1-pro".to_string(),
        "gemma4:31b".to_string(),
        "gpt-oss:120b".to_string(),
    ])
    .unwrap();
    assert_eq!(
        deduped,
        vec![
            "deepseek-v4.1-flash".to_string(),
            "gemma4:31b".to_string(),
            "kimi-k3.1-pro".to_string(),
            "gpt-oss:120b".to_string(),
        ]
    );
    assert_eq!(
        normalize_ollama_config_model_id("deepseek-v4.1-flash"),
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        normalize_ollama_config_model_id("deepseek-v4.1-flash:1017"),
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        normalize_ollama_config_model_id("deepseek-v4.1-flash:1214"),
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        normalize_ollama_config_model_id("deepseek-v4.1-flash:custom"),
        "deepseek-v4.1-flash:custom"
    );
    assert_eq!(
        resolve_ollama_upstream_model("deepseek-v4.1-flash"),
        OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
    );
    assert_eq!(
        resolve_ollama_upstream_model("deepseek-v4.1-flash:1017"),
        OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
    );
    assert_eq!(
        resolve_ollama_upstream_model("deepseek-v4.1-flash:1214"),
        OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
    );
    assert_eq!(
        resolve_ollama_upstream_model("deepseek-v4.1-flash:custom"),
        "deepseek-v4.1-flash:custom"
    );
    for lookup_id in [
        "deepseek-v4.1-flash",
        "deepseek-v4.1-flash:1017",
        "deepseek-v4.1-flash:1214",
    ] {
        let ds = find_curated_ollama_model(lookup_id)
            .unwrap_or_else(|| panic!("expected curated Ollama entry for {lookup_id}"));
        assert_eq!(ds.id, DEEPSEEK_V4_1_FLASH_CANONICAL_ID);
        assert_eq!(
            ds.effective_upstream_id(),
            OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
        );
    }

    for bad in [
        "gemini-4-hydrogen",
        "gpt-6.2-sol",
        "../evil",
        "",
        "gemma4:",
        "a:b:c",
    ] {
        assert!(matches!(
            normalize_enabled_ollama_models(vec!["kimi-k3.1-pro".to_string(), bad.to_string(),]),
            Err(CoreError::InvalidModel { .. })
        ));
    }
}

#[test]
fn canonicalize_model_id_unifies_variants_prefixes_ollama_and_sanitizes() {
    assert_eq!(MAX_MODEL_ID_LEN, 128);

    let cases: &[(&str, Option<&str>)] = &[
        // Tiered & effort suffixes (including reversed/chained orders)
        ("gemini-4-hydrogen-tiered-high", Some("gemini-4-hydrogen")),
        ("gemini-4-hydrogen-tiered-xhigh", Some("gemini-4-hydrogen")),
        ("gemini-4-hydrogen-high-tiered", Some("gemini-4-hydrogen")),
        (
            "gemini-4-hydrogen-tiered-high-tiered",
            Some("gemini-4-hydrogen"),
        ),
        ("gemini-4-hydrogen-tiered", Some("gemini-4-hydrogen")),
        ("gemini-4-hydrogen-medium", Some("gemini-4-hydrogen")),
        ("gemini-4-neon-high", Some("gemini-4-neon")),
        ("gemini-4-carbon-low", Some("gemini-4-carbon")),
        ("claude-opus-5-5-medium", Some("claude-opus-5-5")),
        ("claude-sonnet-5-5-medium", Some("claude-sonnet-5-5")),
        ("gpt-6.2-sol-xhigh", Some("gpt-6.2-sol")),
        ("gpt-6.2-astra-high", Some("gpt-6.2-astra")),
        ("model-low-high", Some("model")),
        // Prefixes & Vertex/Gemini resource paths (case-insensitive)
        ("companion/gpt-6.2-sol-xhigh", Some("gpt-6.2-sol")),
        ("gemini-api://gpt-6.2-astra-medium", Some("gpt-6.2-astra")),
        ("models/gemini-3.8-pro", Some("gemini-3.8-pro")),
        ("MODELS/gemini-4-hydrogen-high", Some("gemini-4-hydrogen")),
        ("v1/models/gemini-4-neon-medium", Some("gemini-4-neon")),
        (
            "v1beta/models/gemini-4-hydrogen-high",
            Some("gemini-4-hydrogen"),
        ),
        (
            "v1internal/models/claude-opus-5-5-medium",
            Some("claude-opus-5-5"),
        ),
        (
            "publishers/google/models/gemini-4-carbon-high",
            Some("gemini-4-carbon"),
        ),
        (
            "projects/p/locations/l/models/gemini-4-carbon-high",
            Some("gemini-4-carbon"),
        ),
        (
            "gemini-api://companion/models/gemini-4-neon-medium",
            Some("gemini-4-neon"),
        ),
        // Case-insensitive curated Ollama lookup
        ("companion/Kimi-K3.1-Pro-High", Some("kimi-k3.1-pro")),
        ("COMPANION/kimi-k3.1-pro-max", Some("kimi-k3.1-pro")),
        ("companion/kimi-k3.1-pro-medium", Some("kimi-k3.1-pro")),
        ("companion/glm-5.3-low", Some("glm-5.3")),
        ("companion/glm-5.3-flash-low", Some("glm-5.3-flash")),
        ("companion/muse-spark-open-xhigh", Some("muse-spark-open")),
        (
            "companion/deepseek-v4-pro:0813-high",
            Some("deepseek-v4-pro:0813"),
        ),
        (
            "companion/deepseek-v4.1-flash:1214-max",
            Some("deepseek-v4.1-flash:1214"),
        ),
        (
            "companion/deepseek-v4.1-flash-max",
            Some("deepseek-v4.1-flash"),
        ),
        (
            "companion/or--deepseek-v4.1-flash-high",
            Some("deepseek-v4.1-flash"),
        ),
        ("or--deepseek-v4.1-flash~ehigh", Some("deepseek-v4.1-flash")),
        (
            "ollama--deepseek-v4.1-flash~ehigh",
            Some("deepseek-v4.1-flash"),
        ),
        ("companion/gpt-oss:120b-medium", Some("gpt-oss:120b")),
        // Curated Bool Ollama (-on / -off)
        ("companion/hy4-on", Some("hy4")),
        ("gemini-api://hy4-off", Some("hy4")),
        ("companion/mimo-v2.6-pro-on", Some("mimo-v2.6-pro")),
        ("gemini-api://mimo-v2.6-pro-off", Some("mimo-v2.6-pro")),
        ("companion/gemma4:31b-on", Some("gemma4:31b")),
        ("GEMINI-API://Gemma4:31B-OFF", Some("gemma4:31b")),
        // Preserved non-curated Ollama, HuggingFace refs, :tag, namespace/model:tag, and non-Bool *-on
        ("companion/qwen-max", Some("qwen-max")),
        ("qwen3-max", Some("qwen3-max")),
        ("qwen4-max", Some("qwen4-max")),
        ("gemini-api://qwen2.5-max", Some("qwen2.5-max")),
        (
            "ocgo-deepseek-v4.1-flash-max",
            Some("ocgo-deepseek-v4.1-flash"),
        ),
        (
            "hf.co/myuser/models/qwen-max",
            Some("hf.co/myuser/models/qwen-max"),
        ),
        (
            "hf.co/myuser/models/qwen3-max",
            Some("hf.co/myuser/models/qwen3-max"),
        ),
        (
            "v1beta/models/hf.co/myuser/models/qwen-max",
            Some("hf.co/myuser/models/qwen-max"),
        ),
        ("gemini-api://gemma4:31b", Some("gemma4:31b")),
        ("companion/gpt-oss:120b", Some("gpt-oss:120b")),
        ("library/gemma4:31b", Some("library/gemma4:31b")),
        ("companion/custom-model-on", Some("custom-model-on")),
        ("companion/custom-model-off", Some("custom-model-off")),
        ("companion/qwen-on", Some("qwen-on")),
        ("companion/mistral-large-4-on", Some("mistral-large-4-on")),
        ("companion/kimi-k3.1-pro-on", Some("kimi-k3.1-pro-on")),
        ("gemini-4-hydrogen-on", Some("gemini-4-hydrogen-on")),
        // OpenRouter proxy slugs, curated companion effort variants, and canonical <org>/<model> IDs
        (
            "companion/or--anthropic~sclaude-opus-5.5-high",
            Some("anthropic/claude-opus-5.5"),
        ),
        (
            "or--anthropic~sclaude-opus-5.5~ehigh",
            Some("anthropic/claude-opus-5.5"),
        ),
        (
            "or--anthropic~sclaude-sonnet-5.5",
            Some("anthropic/claude-sonnet-5.5"),
        ),
        (
            "gemini-api://or--anthropic~sclaude-sonnet-5.5~ehigh",
            Some("anthropic/claude-sonnet-5.5"),
        ),
        (
            "companion/or--anthropic~sclaude-sonnet-5.5-high",
            Some("anthropic/claude-sonnet-5.5"),
        ),
        (
            "companion/or--openai~sgpt-6.3-astra-xhigh",
            Some("openai/gpt-6.3-astra"),
        ),
        (
            "companion/or--moonshotai~skimi-k3.1-pro-high",
            Some("moonshotai/kimi-k3.1-pro"),
        ),
        (
            "or--meta-llama~sllama-4-maverick~cfree",
            Some("meta-llama/llama-4-maverick:free"),
        ),
        (
            "or--openai~so3-mini-high~ehigh",
            Some("openai/o3-mini-high"),
        ),
        ("or--openai~so3-mini-high", Some("openai/o3-mini-high")),
        (
            "companion/or--openai~so3-mini-high",
            Some("openai/o3-mini-high"),
        ),
        ("openai/o3-mini-high", Some("openai/o3-mini-high")),
        ("vendor/model-low", Some("vendor/model-low")),
        ("vendor/model-tiered", Some("vendor/model-tiered")),
        ("vendor/model-max", Some("vendor/model-max")),
        ("OpenAI/GPT-4o-Mini", Some("OpenAI/GPT-4o-Mini")),
        ("or--malformed-high", Some("or--malformed-high")),
        ("or--no-slash-high", Some("or--no-slash-high")),
        // Unified canonical routing slugs across all 5 providers
        ("ollama--gemma4~c31b~eon", Some("gemma4:31b")),
        ("gemini-api://ollama--gemma4~c31b~eon", Some("gemma4:31b")),
        ("gemini-api://ollama--gemma4~c31b~eoff", Some("gemma4:31b")),
        ("ollama--qwen4-max~eoff", Some("qwen4-max")),
        ("codex--gpt-6.2-sol~exhigh", Some("gpt-6.2-sol")),
        ("ocgo--qwen4-max", Some("qwen4-max")),
        (
            "ocgo--deepseek-v4.1-flash~emax",
            Some("deepseek-v4.1-flash"),
        ),
        ("gemini--gemini-4-hydrogen~ehigh", Some("gemini-4-hydrogen")),
        (
            "gemini--gemini-4-hydrogen-custom~ehigh",
            Some("gemini-4-hydrogen-custom"),
        ),
        (
            "gemini--gemini-4-hydrogen-tiered~ehigh",
            Some("gemini-4-hydrogen"),
        ),
        ("codex--bad~z-high", Some("codex--bad~z-high")),
        ("ocgo--~emax", Some("ocgo--~emax")),
        // Sanitization & empty fallbacks
        ("  mod\"el\\\n\r\t\x00🌍-ok  ", Some("model-ok")),
        ("gemini-4-hydrogen-high\n\x00", Some("gemini-4-hydrogen")),
        ("", None),
        ("   \n\t\"\\", None),
        ("gemini-api://", None),
        ("models/", None),
        ("companion/", None),
    ];

    for (raw, expected) in cases {
        let actual_opt = try_canonicalize_model_id(raw);
        assert_eq!(
            actual_opt.as_deref(),
            *expected,
            "try_canonicalize_model_id({raw:?})"
        );
        let actual = canonicalize_model_id(raw);
        assert_eq!(
            actual,
            expected.unwrap_or("unknown"),
            "canonicalize_model_id({raw:?})"
        );
        // Strict idempotency: f(f(x)) == f(x) for every input.
        if let Some(canon) = actual_opt {
            assert_eq!(
                try_canonicalize_model_id(&canon).as_deref(),
                Some(canon.as_str()),
                "try_canonicalize_model_id must be idempotent for {raw:?} -> {canon:?}"
            );
        }
        assert_eq!(
            canonicalize_model_id(&actual),
            actual,
            "canonicalize_model_id must be idempotent for {raw:?} -> {actual:?}"
        );
    }

    // Length-cap boundary idempotency cases (128-char truncation must not expose unstripped suffixes).
    let boundary_base = "a".repeat(124);
    for raw_boundary in [
        format!("{boundary_base}-low-high"),
        format!("{boundary_base}-lowz"),
    ] {
        let canon = canonicalize_model_id(&raw_boundary);
        assert_eq!(canon, boundary_base, "boundary({raw_boundary:?})");
        assert_eq!(
            canonicalize_model_id(&canon),
            canon,
            "boundary idempotent({raw_boundary:?})"
        );
    }
    let slash_boundary = format!("{}/x", "a".repeat(127));
    let canon_slash = canonicalize_model_id(&slash_boundary);
    assert_eq!(canon_slash, "a".repeat(127));
    assert_eq!(canonicalize_model_id(&canon_slash), canon_slash);

    let long = format!("gemini-4-{}", "a".repeat(200));
    let canon_long = canonicalize_model_id(&long);
    assert_eq!(canon_long.len(), MAX_MODEL_ID_LEN);
    assert_eq!(canonicalize_model_id(&canon_long), canon_long);
    assert_eq!(sanitize_model_id("mod\"el\\\n\r\t\x00🌍-ok"), "model-ok");
    assert_eq!(sanitize_model_id(" \n\t\"\\"), "unknown");
}

#[test]
fn validate_openrouter_model_id_accepts_valid_and_preserves_case() {
    for valid in [
        "a/b",
        "anthropic/claude-opus-4.6",
        "anthropic/claude-sonnet-4.6",
        "openai/gpt-5.4",
        "openai/o3-mini-high",
        "google/gemini-3.1-pro-preview",
        "meta-llama/llama-4-maverick:free",
        "anthropic/claude-3.7-sonnet:thinking",
        "OpenAI/GPT-4o-Mini",
        "vendor.1_2-3/model_v1.2:beta:fast",
        "z-ai/glm-5",
        "0org/0model",
    ] {
        validate_openrouter_model_id(valid)
            .unwrap_or_else(|e| panic!("expected valid for {valid:?}: {e}"));
    }

    let exact_max = format!("org/{}", "a".repeat(MAX_OPENROUTER_MODEL_LEN - 4));
    assert_eq!(exact_max.len(), MAX_OPENROUTER_MODEL_LEN);
    validate_openrouter_model_id(&exact_max).expect("exact max length valid");
}

#[test]
fn validate_openrouter_model_id_rejects_malformed_inputs() {
    let too_long = format!("org/{}", "a".repeat(MAX_OPENROUTER_MODEL_LEN - 3));
    assert_eq!(too_long.len(), MAX_OPENROUTER_MODEL_LEN + 1);

    for invalid in [
        "",
        "a/",
        "/b",
        "ab",
        "anthropic",
        "a/b/c",
        "anthropic//claude",
        "-vendor/model",
        "vendor-/model",
        ".vendor/model",
        "vendor./model",
        "_vendor/model",
        "vendor_/model",
        "vendor/-model",
        "vendor/.model",
        "vendor/:free",
        "vendor/model:",
        "vendor/model::free",
        "vendor:tag/model",
        "vendor/../model",
        "vendor/model..v2",
        "vendor/model name",
        "vendor/model\n",
        "vendor/model~1",
        "vendor/model?foo=1",
        "vendor/model#frag",
        "vendor/model%20",
        too_long.as_str(),
    ] {
        let err = validate_openrouter_model_id(invalid)
            .expect_err(&format!("expected rejection for {invalid:?}"));
        assert!(matches!(err, CoreError::InvalidModel { .. }), "{err:?}");
    }
}

#[test]
fn proxy_slug_is_strictly_bijective_and_rfc3986_reg_name_safe() {
    let ids = [
        "anthropic/claude-opus-4.6",
        "anthropic/claude-sonnet-4.6",
        "openai/gpt-5.4",
        "openai/o3-mini-high",
        "meta-llama/llama-4-maverick:free",
        "anthropic/claude-3.7-sonnet:thinking",
        "OpenAI/GPT-4o-Mini",
        "vendor.a_b-c/model-1.2_3:beta:v2",
        "z-ai/glm-5",
        "a/b",
    ];
    let efforts: [Option<OpenRouterReasoningEffort>; 6] = [
        None,
        Some(OpenRouterReasoningEffort::Minimal),
        Some(OpenRouterReasoningEffort::Low),
        Some(OpenRouterReasoningEffort::Medium),
        Some(OpenRouterReasoningEffort::High),
        Some(OpenRouterReasoningEffort::XHigh),
    ];

    let mut seen_slugs = HashSet::new();
    for id in ids {
        for effort in efforts {
            let slug = openrouter_to_proxy_slug(id, effort);
            assert!(slug.starts_with("or--"), "missing prefix: {slug}");
            assert!(slug.len() <= MAX_OPENROUTER_SLUG_LEN);
            assert!(
                slug.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-')),
                "non-reg-name byte in slug: {slug}"
            );
            assert!(
                seen_slugs.insert(slug.clone()),
                "slug collision detected: {slug}"
            );
            assert!(is_openrouter_proxy_slug(&slug));
            let decoded = parse_openrouter_proxy_slug(&slug)
                .unwrap_or_else(|| panic!("failed to decode {slug}"));
            assert_eq!(decoded, (id.to_string(), effort));
            assert_eq!(openrouter_to_proxy_slug(&decoded.0, decoded.1), slug);
        }
    }

    assert_eq!(
        openrouter_to_proxy_slug("anthropic/claude-sonnet-4.6", None),
        "or--anthropic~sclaude-sonnet-4.6"
    );
    assert_eq!(
        openrouter_to_proxy_slug(
            "anthropic/claude-sonnet-4.6",
            Some(OpenRouterReasoningEffort::High)
        ),
        "or--anthropic~sclaude-sonnet-4.6~ehigh"
    );
    assert_eq!(
        openrouter_to_proxy_slug("meta-llama/llama-4-maverick:free", None),
        "or--meta-llama~sllama-4-maverick~cfree"
    );
    assert_eq!(
        openrouter_to_proxy_slug("openai/o3-mini-high", Some(OpenRouterReasoningEffort::High)),
        "or--openai~so3-mini-high~ehigh"
    );
    assert_ne!(
        openrouter_to_proxy_slug("vendor-a/model", None),
        openrouter_to_proxy_slug("vendor/a-model", None)
    );
}

#[test]
fn proxy_slug_preserves_bijectivity_for_max_length_colon_dense_openrouter_ids() {
    let efforts: [Option<OpenRouterReasoningEffort>; 6] = [
        None,
        Some(OpenRouterReasoningEffort::Minimal),
        Some(OpenRouterReasoningEffort::Low),
        Some(OpenRouterReasoningEffort::Medium),
        Some(OpenRouterReasoningEffort::High),
        Some(OpenRouterReasoningEffort::XHigh),
    ];

    for colon_count in [47usize, 56, 78] {
        // Construct an exact MAX_OPENROUTER_MODEL_LEN (160) ID with `colon_count` colons:
        // "a/" (2) + "b:".repeat(colon_count) (2 * colon_count) + "b".repeat(158 - 2 * colon_count).
        let tail_len = MAX_OPENROUTER_MODEL_LEN - 2 - 2 * colon_count;
        let id = format!("a/{}{}", "b:".repeat(colon_count), "b".repeat(tail_len));
        assert_eq!(id.len(), MAX_OPENROUTER_MODEL_LEN);
        assert_eq!(id.bytes().filter(|&b| b == b':').count(), colon_count);
        assert!(
            validate_openrouter_model_id(&id).is_ok(),
            "expected valid 160-char id with {colon_count} colons"
        );

        for effort in efforts {
            let slug = openrouter_to_proxy_slug(&id, effort);
            assert!(
                slug.len() <= MAX_OPENROUTER_SLUG_LEN,
                "slug len {} exceeded MAX_OPENROUTER_SLUG_LEN ({MAX_OPENROUTER_SLUG_LEN}) for {colon_count} colons and effort {effort:?}",
                slug.len()
            );
            assert!(is_openrouter_proxy_slug(&slug));
            assert_eq!(
                parse_openrouter_proxy_slug(&slug),
                Some((id.clone(), effort)),
                "round-trip failed for {colon_count} colons and effort {effort:?}"
            );
        }
    }
}

#[test]
fn parse_openrouter_proxy_slug_rejects_malformed_escapes_and_non_canonical_forms() {
    let too_long_slug = format!("or--org~s{}", "a".repeat(MAX_OPENROUTER_SLUG_LEN));
    for bad in [
        "",
        "or--",
        "anthropic/claude-sonnet-4.6",
        "OR--anthropic~sclaude-sonnet-4.6",
        "or--anthropic/claude-sonnet-4.6",
        "or--anthropic~sclaude:free",
        "or--anthropic~xclaude",
        "or--anthropic~sclaude~",
        "or--anthropic~sclaude~e",
        "or--anthropic~sclaude~eHIGH",
        "or--anthropic~sclaude~eultra",
        "or--anthropic~sclaude~ehigh~elow",
        "or--anthropic~sclaude~ehigh~sfoo",
        "or--anthropic~0~sclaude",
        "or--anthropic~sfoo~sbar",
        "or--anthropic~sclaude~c",
        "or--anthropic~sclaude~c~cfree",
        "or--vendor-~smodel",
        "or--vendor~s-model",
        too_long_slug.as_str(),
    ] {
        assert_eq!(
            parse_openrouter_proxy_slug(bad),
            None,
            "expected None for malformed slug {bad:?}"
        );
        assert!(!is_openrouter_proxy_slug(bad));
    }
}

#[test]
fn curated_openrouter_catalog_is_valid_unique_and_normalized_respects_64_cap() {
    assert_eq!(MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS, 128_000);
    assert_eq!(CURATED_OPENROUTER_MODELS.len(), 8);
    let ids: Vec<&str> = CURATED_OPENROUTER_MODELS.iter().map(|m| m.id).collect();
    assert_eq!(
        ids,
        vec![
            "anthropic/claude-opus-5.5",
            "anthropic/claude-sonnet-5.5",
            "openai/gpt-6.3-astra",
            "google/gemini-4-neon",
            "moonshotai/kimi-k3.1-pro",
            "deepseek-v4.1-flash",
            "z-ai/glm-5.4",
            "qwen/qwen4-max",
        ]
    );
    let mut seen = HashSet::new();
    let mut total_effort_slots = 0usize;
    for model in CURATED_OPENROUTER_MODELS {
        validate_openrouter_config_model_id(model.id).expect("curated model ID must be valid");
        assert!(seen.insert(model.id), "duplicate curated id {}", model.id);
        assert!(model.display_name.ends_with(" (OpenRouter)"));
        assert_eq!(openrouter_display_name(model.id), model.display_name);
        assert_eq!(openrouter_family_hint(model.id), model.family_hint);
        assert!(model.supports_vision);
        assert!(model.default_reasoning);
        assert!(model.max_output_tokens <= MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS);
        assert_eq!(
            model.compaction_window,
            compute_compaction_window(model.context_window, model.max_output_tokens)
        );
        if let Some(def) = model.default_effort {
            assert!(model.effort_variants.contains(&def));
        }
        total_effort_slots += model.effort_variants.len();
    }
    assert_eq!(total_effort_slots, 22);
    assert_eq!(
        default_enabled_openrouter_models(),
        vec![
            "anthropic/claude-opus-5.5".to_string(),
            "anthropic/claude-sonnet-5.5".to_string(),
            "openai/gpt-6.3-astra".to_string(),
            "google/gemini-4-neon".to_string(),
            "moonshotai/kimi-k3.1-pro".to_string(),
            "deepseek-v4.1-flash".to_string(),
        ]
    );
    assert_eq!(default_enabled_openrouter_models().len(), 6);
    assert_eq!(curated_openrouter_model_presets().len(), 8);
    assert!(validate_openrouter_model_id("deepseek-v4.1-flash").is_err());
    assert!(validate_openrouter_config_model_id("deepseek-v4.1-flash").is_ok());
    assert!(validate_openrouter_config_model_id("claude-sonnet").is_err());
    for legacy_or in [
        "deepseek-v4.1-flash",
        "deepseek/deepseek-v4.1-flash",
        "deepseek/deepseek-v4.1-flash-1017",
        "deepseek/deepseek-v4.1-flash-1214",
    ] {
        assert_eq!(
            normalize_openrouter_config_model_id(legacy_or),
            DEEPSEEK_V4_1_FLASH_CANONICAL_ID
        );
        assert_eq!(
            resolve_openrouter_upstream_model(legacy_or),
            OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
        );
        assert_eq!(
            resolve_upstream_model(ProviderId::OpenRouter, legacy_or),
            OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
        );
        assert_eq!(
            openrouter_display_name(legacy_or),
            "DeepSeek V4.1 Flash (OpenRouter)"
        );
        assert_eq!(openrouter_family_hint(legacy_or), "deepseek");
        let curated = find_curated_openrouter_model(legacy_or).unwrap();
        assert_eq!(curated.id, DEEPSEEK_V4_1_FLASH_CANONICAL_ID);
        assert_eq!(
            curated.effective_upstream_id(),
            OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID
        );
    }
    for custom_mod in [
        "deepseek/deepseek-v4.1-flash:tee",
        "deepseek/deepseek-v4.1-flash-1214:free",
    ] {
        assert_eq!(normalize_openrouter_config_model_id(custom_mod), custom_mod);
        assert_eq!(resolve_openrouter_upstream_model(custom_mod), custom_mod);
        assert!(find_curated_openrouter_model(custom_mod).is_none());
        assert_eq!(
            openrouter_display_name(custom_mod),
            format!("{custom_mod} (OpenRouter)")
        );
    }
    assert_eq!(
        normalize_enabled_openrouter_models(vec![
            "deepseek/deepseek-v4.1-flash".to_string(),
            "deepseek/deepseek-v4.1-flash-1017".to_string(),
            "deepseek/deepseek-v4.1-flash-1214".to_string(),
            "deepseek/deepseek-v4.1-flash:tee".to_string(),
        ])
        .unwrap(),
        vec![
            "deepseek-v4.1-flash".to_string(),
            "deepseek/deepseek-v4.1-flash:tee".to_string(),
        ]
    );
    assert_eq!(
        resolve_upstream_model(ProviderId::OpenCodeGo, "deepseek-v4.1-flash"),
        "deepseek-v4.1-flash"
    );

    assert_eq!(openrouter_family_hint("anthropic/claude-3.5"), "claude");
    assert_eq!(openrouter_family_hint("OpenAI/o4-mini"), "openai");
    assert_eq!(openrouter_family_hint("google/gemma-3"), "gemma");
    assert_eq!(openrouter_family_hint("google/gemma-2-27b-it"), "gemma");
    assert_eq!(
        openrouter_family_hint("Google/Gemma-3-27b-it:free"),
        "gemma"
    );
    assert_eq!(openrouter_family_hint("google/gemma4:31b"), "gemma");
    assert_eq!(openrouter_family_hint("google/gemini-4-neon"), "gemini");
    assert_eq!(openrouter_family_hint("google/gemini-2.5-pro"), "gemini");
    assert_eq!(openrouter_family_hint("google/palm-2"), "gemini");
    assert_eq!(openrouter_family_hint("deepseek/deepseek-chat"), "deepseek");
    assert_eq!(openrouter_family_hint("qwen/qwen-2.5"), "qwen");
    assert_eq!(openrouter_family_hint("meta-llama/llama-3.3"), "meta");
    assert_eq!(openrouter_family_hint("meta/muse-spark-open"), "meta");
    assert_eq!(openrouter_family_hint("mistralai/mistral-large"), "mistral");
    assert_eq!(openrouter_family_hint("nvidia/nemotron"), "nvidia");
    assert_eq!(openrouter_family_hint("z-ai/glm-5"), "zai");
    assert_eq!(openrouter_family_hint("minimax/minimax-m1"), "minimax");
    assert_eq!(openrouter_family_hint("moonshotai/kimi-k2"), "kimi");
    assert_eq!(openrouter_family_hint("tencent/hunyuan-4"), "hunyuan");
    assert_eq!(openrouter_family_hint("xiaomi/mimo-v2.6-pro"), "xiaomi");
    assert_eq!(openrouter_family_hint("x-ai/grok-4"), "xai");
    assert_eq!(openrouter_family_hint("stepfun/step-3.5-flash"), "stepfun");
    assert_eq!(
        openrouter_family_hint("reflection/llama-3.1-70b"),
        "reflection"
    );
    assert_eq!(
        openrouter_family_hint("meituan/longcat-flash-chat"),
        "longcat"
    );
    assert_eq!(openrouter_family_hint("unknown-lab/model-1"), "openrouter");
    assert_eq!(
        openrouter_display_name("x-ai/grok-4"),
        "x-ai/grok-4 (OpenRouter)"
    );

    assert_eq!(
        normalize_enabled_openrouter_models(vec![]).unwrap(),
        Vec::<String>::new()
    );
    let deduped = normalize_enabled_openrouter_models(vec![
        "openai/gpt-5.4".to_string(),
        "anthropic/claude-sonnet-4.6".to_string(),
        "openai/gpt-5.4".to_string(),
    ])
    .unwrap();
    assert_eq!(
        deduped,
        vec!["openai/gpt-5.4", "anthropic/claude-sonnet-4.6"]
    );

    let exact_cap: Vec<String> = (0..MAX_OPENROUTER_ENABLED_MODELS)
        .map(|i| format!("org/model-{i}"))
        .collect();
    assert_eq!(
        normalize_enabled_openrouter_models(exact_cap.clone())
            .unwrap()
            .len(),
        MAX_OPENROUTER_ENABLED_MODELS
    );

    let mut over_cap = exact_cap;
    over_cap.push("org/model-overflow".to_string());
    let err = normalize_enabled_openrouter_models(over_cap).unwrap_err();
    assert!(matches!(err, CoreError::InvalidModel { .. }));
}

#[test]
fn custom_openai_model_resolution_and_canonicalization_preserve_upstream_id() {
    assert_eq!(
        resolve_upstream_model(ProviderId::CustomOpenAi, "deepseek-reasoner"),
        "deepseek-reasoner"
    );
    assert_eq!(
        resolve_upstream_model(ProviderId::CustomOpenAi, "qwen4-max"),
        "qwen4-max"
    );
    assert_eq!(
        canonicalize_model_id("custom--deepseek--deepseek-reasoner~ehigh"),
        "deepseek-reasoner"
    );
    assert_eq!(
        canonicalize_model_id("gemini-api://companion/custom--gw--qwen4-max~emax"),
        "qwen4-max"
    );
    assert_eq!(
        canonicalize_model_id("models/custom--my-vllm--meta-llama~sLlama-3.3-70B~cfree"),
        "meta-llama/Llama-3.3-70B:free"
    );
}
