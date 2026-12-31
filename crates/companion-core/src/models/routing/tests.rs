use std::error::Error;

use super::*;
use crate::models::OpenRouterReasoningEffort;

#[test]
fn provider_id_wire_and_db_mappings() {
    let cases = [
        (ProviderId::Gemini, "gemini", "gemini", &["gemini"][..]),
        (
            ProviderId::OpenAiCodex,
            "codex",
            "openai-codex",
            &["openai-codex", "codex"][..],
        ),
        (ProviderId::Ollama, "ollama", "ollama", &["ollama"][..]),
        (
            ProviderId::OllamaLocal,
            "olocal",
            "ollama-local",
            &["ollama-local"][..],
        ),
        (
            ProviderId::OpenRouter,
            "or",
            "openrouter",
            &["openrouter"][..],
        ),
        (
            ProviderId::OpenCodeGo,
            "ocgo",
            "opencode-go",
            &["opencode-go"][..],
        ),
        (
            ProviderId::CustomOpenAi,
            "custom",
            "custom",
            &["custom", "custom:deepseek", "custom:my-vllm-1"][..],
        ),
    ];

    for (provider, wire, db, db_aliases) in cases {
        assert_eq!(provider.wire_prefix(), wire);
        assert_eq!(ProviderId::from_wire_prefix(wire), Some(provider));
        assert_eq!(
            ProviderId::from_wire_prefix(&wire.to_ascii_uppercase()),
            None
        );

        assert_eq!(provider.db_provider(), db);
        for alias in db_aliases {
            assert_eq!(ProviderId::from_db_provider(alias), Some(provider));
        }
    }

    for unknown in [
        "",
        "openai-codex",
        "opencode-go",
        "openrouter",
        "anthropic",
        "Gemini",
    ] {
        assert_eq!(ProviderId::from_wire_prefix(unknown), None);
    }
    for unknown_db in ["", "or", "ocgo", "Gemini", "anthropic"] {
        assert_eq!(ProviderId::from_db_provider(unknown_db), None);
    }
}

#[test]
fn routing_effort_parsing_and_openrouter_interop() {
    let cases = [
        (RoutingEffort::Off, "off", "OFF", None),
        (RoutingEffort::On, "on", "On", None),
        (
            RoutingEffort::Minimal,
            "minimal",
            "MiNiMaL",
            Some(OpenRouterReasoningEffort::Minimal),
        ),
        (
            RoutingEffort::Low,
            "low",
            "LOW",
            Some(OpenRouterReasoningEffort::Low),
        ),
        (
            RoutingEffort::Medium,
            "medium",
            "Medium",
            Some(OpenRouterReasoningEffort::Medium),
        ),
        (
            RoutingEffort::High,
            "high",
            "HIGH",
            Some(OpenRouterReasoningEffort::High),
        ),
        (
            RoutingEffort::XHigh,
            "xhigh",
            "XHigh",
            Some(OpenRouterReasoningEffort::XHigh),
        ),
        (RoutingEffort::Max, "max", "MAX", None),
    ];

    for (effort, wire, mixed, or_effort) in cases {
        assert_eq!(effort.as_str(), wire);
        assert_eq!(RoutingEffort::parse_wire(wire), Some(effort));
        assert_eq!(RoutingEffort::parse_wire(mixed), None);
        assert_eq!(RoutingEffort::parse_ci(wire), Some(effort));
        assert_eq!(RoutingEffort::parse_ci(mixed), Some(effort));

        match or_effort {
            Some(expected_or) => {
                assert_eq!(RoutingEffort::from(expected_or), effort);
                assert_eq!(OpenRouterReasoningEffort::try_from(effort), Ok(expected_or));
            }
            None => {
                assert_eq!(OpenRouterReasoningEffort::try_from(effort), Err(()));
            }
        }
    }

    for invalid in ["", "none", "bogus", " off", "high "] {
        assert_eq!(RoutingEffort::parse_wire(invalid), None);
        assert_eq!(RoutingEffort::parse_ci(invalid), None);
    }
}

#[test]
fn roundtrip_bijectivity_across_all_providers_and_efforts() {
    let efforts = [
        None,
        Some(RoutingEffort::Off),
        Some(RoutingEffort::On),
        Some(RoutingEffort::Minimal),
        Some(RoutingEffort::Low),
        Some(RoutingEffort::Medium),
        Some(RoutingEffort::High),
        Some(RoutingEffort::XHigh),
        Some(RoutingEffort::Max),
    ];

    let models = [
        (ProviderId::Gemini, "gemini-helium"),
        (ProviderId::Gemini, "gemini-helium-preview"),
        (ProviderId::Gemini, "gemini-4-hydrogen"),
        (ProviderId::Gemini, "gemini-3.8-flash:preview"),
        (ProviderId::Gemini, "foo~bar"),
        (ProviderId::Gemini, "foo~ebar"),
        (ProviderId::Gemini, "foo~0~s~c~e"),
        (ProviderId::OpenAiCodex, "gpt-6.2-sol"),
        (ProviderId::OpenAiCodex, "codex--v1.2_beta"),
        (ProviderId::Ollama, "gemma4:31b"),
        (ProviderId::Ollama, "deepseek-v4.1-flash:1017"),
        (ProviderId::Ollama, "model.v1--beta:tag"),
        (ProviderId::OllamaLocal, "qwen3:32b"),
        (
            ProviderId::OllamaLocal,
            "hf.co/bartowski/Llama-3.3-70B-Instruct-GGUF:Q4_K_M",
        ),
        (ProviderId::OllamaLocal, "llama3.3:latest"),
        (ProviderId::OpenRouter, "anthropic/claude-sonnet-5.5"),
        (ProviderId::OpenRouter, "meta-llama/llama-4-maverick:free"),
        (ProviderId::OpenCodeGo, "deepseek-v4.1-flash"),
        (ProviderId::OpenCodeGo, "qwen4-max"),
    ];

    for (provider, upstream) in models {
        let target = CanonicalModelRef::new(provider, upstream);
        for effort in efforts {
            let encoded = encode_routing_slug(&target, effort);
            let try_encoded =
                try_encode_routing_slug(&target, effort).expect("valid target should encode");
            assert_eq!(encoded, try_encoded);
            assert!(
                encoded.starts_with(&format!("{}--", provider.wire_prefix())),
                "missing wire prefix on {encoded}"
            );
            assert!(
                !encoded.contains(['/', ':', '?', '#', '\\', '%', ';', ' ']),
                "unsafe wire char in {encoded}"
            );

            let parsed = parse_routing_slug(&encoded)
                .unwrap_or_else(|e| panic!("failed to parse encoded slug {encoded}: {e}"));
            assert_eq!(parsed.target, target);
            assert_eq!(parsed.effort, effort);
        }
    }

    let exact_vectors = [
        (
            ProviderId::Ollama,
            "gemma4:31b",
            Some(RoutingEffort::On),
            "ollama--gemma4~c31b~eon",
        ),
        (
            ProviderId::OpenRouter,
            "meta-llama/llama-4-maverick:free",
            Some(RoutingEffort::XHigh),
            "or--meta-llama~sllama-4-maverick~cfree~exhigh",
        ),
        (
            ProviderId::OpenCodeGo,
            "deepseek-v4.1-flash",
            Some(RoutingEffort::Max),
            "ocgo--deepseek-v4.1-flash~emax",
        ),
        (
            ProviderId::OpenAiCodex,
            "gpt-6.2-sol",
            Some(RoutingEffort::XHigh),
            "codex--gpt-6.2-sol~exhigh",
        ),
        (
            ProviderId::Gemini,
            "gemini-helium",
            Some(RoutingEffort::High),
            "gemini--gemini-helium~ehigh",
        ),
        (
            ProviderId::Gemini,
            "gemini-4-hydrogen",
            Some(RoutingEffort::High),
            "gemini--gemini-4-hydrogen~ehigh",
        ),
        (ProviderId::OpenCodeGo, "qwen4-max", None, "ocgo--qwen4-max"),
        (
            ProviderId::OpenCodeGo,
            "qwen4",
            Some(RoutingEffort::Max),
            "ocgo--qwen4~emax",
        ),
        (ProviderId::Gemini, "foo~bar", None, "gemini--foo~0bar"),
        (
            ProviderId::Gemini,
            "foo~ebar",
            Some(RoutingEffort::Low),
            "gemini--foo~0ebar~elow",
        ),
        (
            ProviderId::Gemini,
            "foo~0~s~c~e",
            None,
            "gemini--foo~00~0s~0c~0e",
        ),
    ];

    for (provider, upstream, effort, expected_slug) in exact_vectors {
        let target = CanonicalModelRef::new(provider, upstream);
        assert_eq!(encode_routing_slug(&target, effort), expected_slug);
        let parsed = parse_routing_slug(expected_slug).expect("golden slug should parse");
        assert_eq!(parsed, RoutedModel { target, effort });
    }
}

#[test]
fn shared_domain_parity_and_max_slug_len_boundary() {
    for provider in [
        ProviderId::Gemini,
        ProviderId::OpenAiCodex,
        ProviderId::Ollama,
    ] {
        let with_slash = CanonicalModelRef::new(provider, "org/model");
        assert!(matches!(
            try_encode_routing_slug(&with_slash, None),
            Err(RoutingSlugError::InvalidUpstreamModel(_))
        ));
        let wire_slash = format!("{}--org~smodel", provider.wire_prefix());
        assert!(matches!(
            parse_routing_slug(&wire_slash),
            Err(RoutingSlugError::InvalidUpstreamModel(_))
        ));
    }

    for bad_or in ["missing-slash", "org/a/b", "org/model:", "ab", ""] {
        let target = CanonicalModelRef::new(ProviderId::OpenRouter, bad_or);
        assert!(try_encode_routing_slug(&target, None).is_err());
        let escaped = format!("or--{}", bad_or.replace('/', "~s").replace(':', "~c"));
        assert!(parse_routing_slug(&escaped).is_err());
    }

    let too_long_ocgo = "a".repeat(97);
    for bad_ocgo in ["Upper", "-leading-dash", "", &too_long_ocgo] {
        let target = CanonicalModelRef::new(ProviderId::OpenCodeGo, bad_ocgo);
        assert!(try_encode_routing_slug(&target, None).is_err());
        let wire = format!("ocgo--{bad_ocgo}");
        assert!(parse_routing_slug(&wire).is_err());
    }

    for bad_upstream in [
        "",
        ".",
        "..",
        "foo..bar",
        "foo?bar",
        "foo#bar",
        "foo\\bar",
        "foo%20bar",
        "foo;bar",
        "foo bar",
        "foo\nbar",
    ] {
        let target = CanonicalModelRef::new(ProviderId::Gemini, bad_upstream);
        assert!(
            try_encode_routing_slug(&target, None).is_err(),
            "try_encode_routing_slug must reject {bad_upstream:?}"
        );
    }

    let ok_128 = format!("{}{}", "a".repeat(8), "~".repeat(120));
    assert_eq!(ok_128.len(), 128);
    let target_256 = CanonicalModelRef::new(ProviderId::Gemini, ok_128);
    let slug_256 = try_encode_routing_slug(&target_256, None).expect("256-byte slug must succeed");
    assert_eq!(slug_256.len(), MAX_ROUTING_SLUG_LEN);
    assert_eq!(
        parse_routing_slug(&slug_256).expect("256-byte slug must parse"),
        RoutedModel {
            target: target_256,
            effort: None,
        }
    );

    let over_128 = format!("{}{}", "a".repeat(7), "~".repeat(121));
    assert_eq!(over_128.len(), 128);
    let target_257 = CanonicalModelRef::new(ProviderId::Gemini, over_128);
    assert_eq!(
        try_encode_routing_slug(&target_257, None),
        Err(RoutingSlugError::TooLong {
            len: MAX_ROUTING_SLUG_LEN + 1,
            max: MAX_ROUTING_SLUG_LEN,
        })
    );
    let raw_257 = encode_routing_slug(&target_257, None);
    assert_eq!(raw_257.len(), MAX_ROUTING_SLUG_LEN + 1);
    assert_eq!(
        parse_routing_slug(&raw_257),
        Err(RoutingSlugError::TooLong {
            len: MAX_ROUTING_SLUG_LEN + 1,
            max: MAX_ROUTING_SLUG_LEN,
        })
    );

    let target_129 = CanonicalModelRef::new(ProviderId::Gemini, "a".repeat(129));
    assert!(matches!(
        try_encode_routing_slug(&target_129, None),
        Err(RoutingSlugError::InvalidUpstreamModel(_))
    ));
    assert!(matches!(
        parse_routing_slug(&format!("gemini--{}", "a".repeat(129))),
        Err(RoutingSlugError::InvalidUpstreamModel(_))
    ));
}

#[test]
fn parse_routing_slug_fail_closed_and_cross_provider_acceptance() {
    assert_eq!(parse_routing_slug(""), Err(RoutingSlugError::Empty));

    for traversal in [".", "..", "gemini--foo..bar", "codex--.."] {
        assert_eq!(
            parse_routing_slug(traversal),
            Err(RoutingSlugError::PathTraversal),
            "expected PathTraversal for {traversal:?}"
        );
    }

    for bad_char in [
        "gemini--foo?bar=1",
        "gemini--foo#frag",
        "gemini--foo\\bar",
        "gemini--foo%2fbar",
        "gemini--foo;bar",
        "gemini--foo/bar",
        "gemini--foo bar",
        "gemini--foo\nbar",
        "gemini--foo\x7fbar",
        "gemini--café",
    ] {
        assert!(
            matches!(
                parse_routing_slug(bad_char),
                Err(RoutingSlugError::InvalidChar)
            ),
            "expected InvalidChar for {bad_char:?}"
        );
    }

    for bad_escape in ["ollama--bad~z", "gemini--bad~x", "codex--trailing~"] {
        assert!(
            matches!(
                parse_routing_slug(bad_escape),
                Err(RoutingSlugError::InvalidEscape(_))
            ),
            "expected InvalidEscape for {bad_escape:?}"
        );
    }

    assert_eq!(
        parse_routing_slug("codex--gpt-6.2-sol~elow~ehigh"),
        Err(RoutingSlugError::DuplicateEffort)
    );

    for bad_effort in [
        "gemini--gemini-4-hydrogen~ebogus",
        "codex--gpt-6.2-sol~eHigh",
        "ollama--gemma4~c31b~e",
    ] {
        assert!(
            matches!(
                parse_routing_slug(bad_effort),
                Err(RoutingSlugError::InvalidEffort(_))
            ),
            "expected InvalidEffort for {bad_effort:?}"
        );
    }

    assert!(matches!(
        parse_routing_slug("or--anthropic~sclaude-sonnet-5.5~ehigh~0"),
        Err(RoutingSlugError::InvalidEscape(_) | RoutingSlugError::InvalidEffort(_))
    ));

    for empty_upstream in [
        "codex--",
        "or--~ehigh",
        "gemini--~eoff",
        "ollama--",
        "ocgo--~emax",
    ] {
        assert_eq!(
            parse_routing_slug(empty_upstream),
            Err(RoutingSlugError::EmptyUpstreamModel),
            "expected EmptyUpstreamModel for {empty_upstream:?}"
        );
    }

    for malformed_known in [
        "or--missing-slash",
        "or--gemini-4-hydrogen",
        "or--a~sb~sc",
        "ollama--bad~smodel",
        "ocgo--bad~sid",
        "ocgo--UpperCase",
        "gemini--gpt-6.2-sol~sfoo",
    ] {
        assert!(
            matches!(
                parse_routing_slug(malformed_known),
                Err(RoutingSlugError::InvalidUpstreamModel(_))
            ),
            "expected InvalidUpstreamModel (no legacy fallback) for {malformed_known:?}"
        );
    }

    let cross_provider = [
        (
            "codex--gemini-4-hydrogen",
            ProviderId::OpenAiCodex,
            "gemini-4-hydrogen",
            None,
        ),
        (
            "ollama--gpt-6.2-sol",
            ProviderId::Ollama,
            "gpt-6.2-sol",
            None,
        ),
        (
            "gemini--gpt-6.2-sol~ehigh",
            ProviderId::Gemini,
            "gpt-6.2-sol",
            Some(RoutingEffort::High),
        ),
    ];
    for (slug, provider, upstream, effort) in cross_provider {
        assert_eq!(
            parse_routing_slug(slug).expect("explicit canonical routing must be accepted"),
            RoutedModel {
                target: CanonicalModelRef::new(provider, upstream),
                effort,
            }
        );
    }
}

#[test]
fn parse_legacy_slug_compatibility_and_error_trait() {
    let legacy_cases = [
        ("gemini-helium", ProviderId::Gemini, "gemini-helium", None),
        (
            "gemini-helium-preview",
            ProviderId::Gemini,
            "gemini-helium-preview",
            None,
        ),
        (
            "gemini-4-hydrogen",
            ProviderId::Gemini,
            "gemini-4-hydrogen",
            None,
        ),
        (
            "gemini-3.8-flash:preview",
            ProviderId::Gemini,
            "gemini-3.8-flash:preview",
            None,
        ),
        ("gpt-6.2-sol", ProviderId::OpenAiCodex, "gpt-6.2-sol", None),
        ("gemma4:31b", ProviderId::Ollama, "gemma4:31b", None),
        ("gpt-oss", ProviderId::Ollama, "gpt-oss", None),
        ("gpt-oss:120b", ProviderId::Ollama, "gpt-oss:120b", None),
        (
            "ocgo-deepseek-v4.1-flash",
            ProviderId::OpenCodeGo,
            "deepseek-v4.1-flash",
            None,
        ),
        (
            "ocgo-deepseek-v4.1-flash-max",
            ProviderId::OpenCodeGo,
            "deepseek-v4.1-flash",
            Some(RoutingEffort::Max),
        ),
        ("ocgo-qwen4-max", ProviderId::OpenCodeGo, "qwen4-max", None),
    ];

    for (slug, provider, upstream, effort) in legacy_cases {
        let expected = RoutedModel {
            target: CanonicalModelRef::new(provider, upstream),
            effort,
        };
        assert_eq!(parse_legacy_slug(slug), Ok(expected.clone()));
        assert_eq!(parse_routing_slug(slug), Ok(expected));
    }

    for unknown in [
        "claude-opus-4",
        "unknown-model",
        "gemini-3.7-flash",
        "gpt-",
        "codex-",
        "ocgo-",
        "or--anthropic~sclaude-sonnet-5.5",
    ] {
        let err = parse_legacy_slug(unknown).expect_err("unknown legacy slug must fail");
        assert_eq!(err, RoutingSlugError::UnknownProvider(unknown.to_string()));
        assert!(!err.to_string().is_empty());
        let _: &dyn Error = &err;
    }
}

#[test]
fn max_slug_len_boundary_with_effort_and_multi_char_escapes() {
    // 8 ("gemini--") + 121 * 2 ("~0") + 6 ("~ehigh") = 256 bytes (exact limit).
    let at_256 = CanonicalModelRef::new(ProviderId::Gemini, "~".repeat(121));
    let encoded_256 = try_encode_routing_slug(&at_256, Some(RoutingEffort::High))
        .expect("256-byte slug with escapes and effort must succeed");
    assert_eq!(encoded_256.len(), MAX_ROUTING_SLUG_LEN);
    assert_eq!(
        parse_routing_slug(&encoded_256),
        Ok(RoutedModel {
            target: at_256,
            effort: Some(RoutingEffort::High),
        })
    );

    // 8 ("gemini--") + 121 * 2 ("~0") + 1 ("a") + 6 ("~ehigh") = 257 bytes (1 byte over).
    let over_257 = CanonicalModelRef::new(ProviderId::Gemini, format!("{}a", "~".repeat(121)));
    assert_eq!(
        try_encode_routing_slug(&over_257, Some(RoutingEffort::High)),
        Err(RoutingSlugError::TooLong {
            len: MAX_ROUTING_SLUG_LEN + 1,
            max: MAX_ROUTING_SLUG_LEN,
        })
    );
    let raw_257 = encode_routing_slug(&over_257, Some(RoutingEffort::High));
    assert_eq!(raw_257.len(), MAX_ROUTING_SLUG_LEN + 1);
    assert_eq!(
        parse_routing_slug(&raw_257),
        Err(RoutingSlugError::TooLong {
            len: MAX_ROUTING_SLUG_LEN + 1,
            max: MAX_ROUTING_SLUG_LEN,
        })
    );
}

#[test]
fn challenger_edge_cases_openrouter_parity_prefixes_and_domain_agreement() {
    use crate::models::{openrouter_to_proxy_slug, parse_openrouter_proxy_slug};

    // OpenRouter ADR 0002 differential parity: case, :free/:thinking, trailing -high, ~ in ID.
    for (id, or_effort, expected_slug) in [
        ("OpenAI/GPT-4o-Mini", None, "or--OpenAI~sGPT-4o-Mini"),
        (
            "anthropic/claude-3.7-sonnet:thinking",
            Some(OpenRouterReasoningEffort::Medium),
            "or--anthropic~sclaude-3.7-sonnet~cthinking~emedium",
        ),
        (
            "meta-llama/llama-4-maverick:free",
            None,
            "or--meta-llama~sllama-4-maverick~cfree",
        ),
        ("openai/o3-mini-high", None, "or--openai~so3-mini-high"),
        (
            "openai/o3-mini-high",
            Some(OpenRouterReasoningEffort::High),
            "or--openai~so3-mini-high~ehigh",
        ),
    ] {
        let legacy_slug = openrouter_to_proxy_slug(id, or_effort);
        let target = CanonicalModelRef::new(ProviderId::OpenRouter, id);
        let canonical_slug =
            try_encode_routing_slug(&target, or_effort.map(Into::into)).expect("valid OR");
        assert_eq!(legacy_slug, expected_slug);
        assert_eq!(canonical_slug, expected_slug);
        assert_eq!(
            parse_openrouter_proxy_slug(&canonical_slug),
            Some((id.to_string(), or_effort))
        );
        assert_eq!(
            parse_routing_slug(&canonical_slug),
            Ok(RoutedModel {
                target,
                effort: or_effort.map(Into::into),
            })
        );
    }

    // '~' in OpenRouter ID is rejected by both try_encode_routing_slug and parse_openrouter_proxy_slug.
    let tilde_or = CanonicalModelRef::new(ProviderId::OpenRouter, "vendor/model~1");
    assert!(matches!(
        try_encode_routing_slug(&tilde_or, None),
        Err(RoutingSlugError::InvalidUpstreamModel(_))
    ));
    let raw_tilde_or = openrouter_to_proxy_slug("vendor/model~1", None);
    assert_eq!(raw_tilde_or, "or--vendor~smodel~01");
    assert_eq!(parse_openrouter_proxy_slug(&raw_tilde_or), None);
    assert!(matches!(
        parse_routing_slug(&raw_tilde_or),
        Err(RoutingSlugError::InvalidUpstreamModel(_))
    ));

    // Off/On/Max efforts are valid RoutingEfforts for or-- in parse_routing_slug, while
    // parse_openrouter_proxy_slug returns None since OpenRouterReasoningEffort only covers Minimal..=XHigh.
    for (suffix, effort) in [
        ("off", RoutingEffort::Off),
        ("on", RoutingEffort::On),
        ("max", RoutingEffort::Max),
    ] {
        let slug = format!("or--anthropic~sclaude-sonnet-5.5~e{suffix}");
        assert_eq!(parse_openrouter_proxy_slug(&slug), None);
        assert_eq!(
            parse_routing_slug(&slug).map(|r| r.effort),
            Ok(Some(effort))
        );
    }

    // Malformed canonical slugs and exact error contracts.
    assert_eq!(
        parse_routing_slug("or--a/b"),
        Err(RoutingSlugError::InvalidChar)
    );
    assert_eq!(
        parse_routing_slug("or--a~s..~sb"),
        Err(RoutingSlugError::PathTraversal)
    );
    assert_eq!(
        parse_routing_slug("gemini--."),
        Err(RoutingSlugError::PathTraversal)
    );
    assert_eq!(
        parse_routing_slug("gemini--.."),
        Err(RoutingSlugError::PathTraversal)
    );
    assert_eq!(
        parse_routing_slug("ollama--a..b"),
        Err(RoutingSlugError::PathTraversal)
    );
    assert_eq!(
        parse_routing_slug("codex--a~eb"),
        Err(RoutingSlugError::InvalidEffort("b".to_string()))
    );
    assert_eq!(
        parse_routing_slug("ocgo--a~ehigh~elow"),
        Err(RoutingSlugError::DuplicateEffort)
    );
    assert_eq!(
        parse_routing_slug("ocgo--a~e"),
        Err(RoutingSlugError::InvalidEffort(String::new()))
    );
    assert_eq!(
        parse_routing_slug("gemini--a~"),
        Err(RoutingSlugError::InvalidEscape("~".to_string()))
    );
    assert_eq!(
        parse_routing_slug("or--a~sb~efoo"),
        Err(RoutingSlugError::InvalidEffort("foo".to_string()))
    );
    assert_eq!(parse_openrouter_proxy_slug("or--a~sb~e"), None);

    // Raw ':' inside a canonical prefix fails closed (never falls back to parse_legacy_slug).
    assert_eq!(
        parse_routing_slug("ollama--gemma4:31b"),
        Err(RoutingSlugError::InvalidChar)
    );
    assert_eq!(
        parse_routing_slug("gemini--gemini-3.8-flash:preview"),
        Err(RoutingSlugError::InvalidChar)
    );

    // Uppercase wire prefixes are not treated as canonical prefixes and fail cleanly as unknown.
    for upper in [
        "OR--a~sb",
        "GEMINI--gemini-4-hydrogen",
        "CODEX--gpt-6.2-sol",
        "OLLAMA--gemma4~c31b",
        "OCGO--deepseek-v4.1-flash",
    ] {
        assert_eq!(
            parse_routing_slug(upper),
            Err(RoutingSlugError::UnknownProvider(upper.to_string())),
            "uppercase prefix {upper:?} must not match canonical or legacy provider"
        );
    }

    // "---" / "----" and legacy vs canonical ocgo-* effort handling.
    for dash_upstream in ["-", "--"] {
        let target = CanonicalModelRef::new(ProviderId::Gemini, dash_upstream);
        let encoded = try_encode_routing_slug(&target, None).expect("gemini dash slug");
        assert_eq!(
            parse_routing_slug(&encoded),
            Ok(RoutedModel {
                target,
                effort: None
            })
        );
    }
    for bad_provider in [
        ProviderId::OpenAiCodex,
        ProviderId::Ollama,
        ProviderId::OpenCodeGo,
    ] {
        let bad_target = CanonicalModelRef::new(bad_provider, "-");
        assert!(matches!(
            try_encode_routing_slug(&bad_target, None),
            Err(RoutingSlugError::InvalidUpstreamModel(_))
        ));
        assert!(matches!(
            parse_routing_slug(&format!("{}---", bad_provider.wire_prefix())),
            Err(RoutingSlugError::InvalidUpstreamModel(_))
        ));
    }

    assert_eq!(
        parse_routing_slug("ocgo-foo-max"),
        Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::OpenCodeGo, "foo-max"),
            effort: None,
        })
    );
    assert_eq!(
        parse_routing_slug("ocgo--foo-max"),
        Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::OpenCodeGo, "foo-max"),
            effort: None,
        })
    );
    for (legacy_ocgo, expected_upstream, expected_effort) in [
        (
            "ocgo-deepseek-v4.1-flash-off",
            "deepseek-v4.1-flash-off",
            None,
        ),
        (
            "ocgo-deepseek-v4.1-flash-on",
            "deepseek-v4.1-flash-on",
            None,
        ),
        (
            "ocgo-deepseek-v4.1-flash-max",
            "deepseek-v4.1-flash",
            Some(RoutingEffort::Max),
        ),
        (
            "ocgo-deepseek-v4.1-flash-xhigh",
            "deepseek-v4.1-flash-xhigh",
            None,
        ),
    ] {
        let expected = RoutedModel {
            target: CanonicalModelRef::new(ProviderId::OpenCodeGo, expected_upstream),
            effort: expected_effort,
        };
        assert_eq!(parse_legacy_slug(legacy_ocgo), Ok(expected.clone()));
        assert_eq!(parse_routing_slug(legacy_ocgo), Ok(expected));
    }

    // try_encode_routing_slug and parse_routing_slug share exact domain bounds for '.', '..', 'a..b', 'foo.bar'.
    for (upstream, should_succeed) in [
        (".", false),
        ("..", false),
        ("a..b", false),
        ("foo.bar", true),
        ("gemini-4-hydrogen", true),
    ] {
        let target = CanonicalModelRef::new(ProviderId::Gemini, upstream);
        let encoded_res = try_encode_routing_slug(&target, None);
        let parsed_res = parse_routing_slug(&encode_routing_slug(&target, None));
        assert_eq!(
            encoded_res.is_ok(),
            should_succeed,
            "encode mismatch for {upstream:?}"
        );
        assert_eq!(
            parsed_res.is_ok(),
            should_succeed,
            "parse mismatch for {upstream:?}"
        );
    }

    // Canonical rolling DeepSeek V4.1 Flash OpenRouter & Ollama slugs decode cleanly,
    // while legacy snapshot slugs continue decoding and arbitrary bare OpenRouter IDs fail.
    assert_eq!(
        parse_routing_slug("or--deepseek-v4.1-flash~emedium"),
        Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::OpenRouter, "deepseek-v4.1-flash"),
            effort: Some(RoutingEffort::Medium),
        })
    );
    assert_eq!(
        parse_routing_slug("or--deepseek~sdeepseek-v4.1-flash-1214~ehigh"),
        Ok(RoutedModel {
            target: CanonicalModelRef::new(
                ProviderId::OpenRouter,
                "deepseek/deepseek-v4.1-flash-1214"
            ),
            effort: Some(RoutingEffort::High),
        })
    );
    assert_eq!(
        parse_routing_slug("ollama--deepseek-v4.1-flash~ehigh"),
        Ok(RoutedModel {
            target: CanonicalModelRef::new(ProviderId::Ollama, "deepseek-v4.1-flash"),
            effort: Some(RoutingEffort::High),
        })
    );
    assert!(matches!(
        parse_routing_slug("or--claude-sonnet~ehigh"),
        Err(RoutingSlugError::InvalidUpstreamModel(_))
    ));
}

#[test]
fn custom_openai_routing_slug_bijectivity_and_validation() {
    let cases = [
        (
            "deepseek",
            "deepseek-reasoner",
            None,
            "custom--deepseek--deepseek-reasoner",
        ),
        (
            "my-vllm",
            "meta-llama/Llama-3.3-70B",
            Some(RoutingEffort::High),
            "custom--my-vllm--meta-llama~sLlama-3.3-70B~ehigh",
        ),
        ("gw", "my--model--v2", None, "custom--gw--my--model--v2"),
        (
            "gw",
            "my--model--v2:128",
            Some(RoutingEffort::High),
            "custom--gw--my--model--v2~c128~ehigh",
        ),
        (
            "gw",
            "my~model--v2:free",
            Some(RoutingEffort::Medium),
            "custom--gw--my~0model--v2~cfree~emedium",
        ),
        (
            "gw",
            "--leading-double-dash",
            None,
            "custom--gw----leading-double-dash",
        ),
    ];

    for (endpoint_id, upstream, effort, expected_slug) in cases {
        let target = CanonicalModelRef::custom(endpoint_id, upstream);
        assert_eq!(target.db_provider_key(), format!("custom:{endpoint_id}"));
        let encoded = encode_routing_slug(&target, effort);
        assert_eq!(encoded, expected_slug);
        assert_eq!(
            try_encode_routing_slug(&target, effort),
            Ok(encoded.clone())
        );
        let parsed = parse_routing_slug(&encoded).expect("custom slug parses");
        assert_eq!(parsed.target, target);
        assert_eq!(parsed.effort, effort);
    }

    // Built-in db_provider_key borrows static str
    assert_eq!(
        CanonicalModelRef::new(ProviderId::Gemini, "gemini-helium").db_provider_key(),
        "gemini"
    );
    assert_eq!(
        CanonicalModelRef::new(ProviderId::OpenAiCodex, "gpt-6.2-sol").db_provider_key(),
        "openai-codex"
    );

    // CustomOpenAi without endpoint_id fails try_encode_routing_slug; built-in with endpoint_id fails
    assert!(matches!(
        try_encode_routing_slug(&CanonicalModelRef::new(ProviderId::CustomOpenAi, "m"), None),
        Err(RoutingSlugError::InvalidUpstreamModel(_))
    ));
    for (builtin_provider, sample_model) in [
        (ProviderId::Gemini, "gemini-helium"),
        (ProviderId::OpenAiCodex, "gpt-6.2-sol"),
        (ProviderId::Ollama, "gemma4:31b"),
        (ProviderId::OllamaLocal, "qwen3:32b"),
        (ProviderId::OpenRouter, "anthropic/claude-sonnet-5.5"),
        (ProviderId::OpenCodeGo, "deepseek-v4.1-flash"),
    ] {
        let bad_builtin = CanonicalModelRef {
            provider: builtin_provider,
            upstream_model: sample_model.to_string(),
            endpoint_id: Some("deepseek".to_string()),
        };
        assert!(
            matches!(
                try_encode_routing_slug(&bad_builtin, None),
                Err(RoutingSlugError::InvalidUpstreamModel(_))
            ),
            "built-in provider {builtin_provider:?} with endpoint_id must be rejected"
        );
    }

    // Invalid endpoint_id in try_encode_routing_slug (--, uppercase, _, ~, leading/trailing -, empty, >32)
    let over_32_eid = "a".repeat(33);
    for bad_eid in [
        "",
        "my--gw",
        "DeepSeek",
        "bad_id",
        "a~b",
        "-lead",
        "trail-",
        over_32_eid.as_str(),
    ] {
        assert!(
            matches!(
                try_encode_routing_slug(&CanonicalModelRef::custom(bad_eid, "model"), None),
                Err(RoutingSlugError::InvalidUpstreamModel(_))
            ),
            "try_encode_routing_slug must reject endpoint_id '{bad_eid}'"
        );
    }

    // Unambiguous split: `custom--trail---deepseek-chat` decodes uniquely to endpoint "trail" + model "-deepseek-chat"
    // (never "trail-" because endpoint IDs cannot end with '-' or contain '--').
    assert_eq!(
        parse_routing_slug("custom--trail---deepseek-chat").unwrap(),
        RoutedModel {
            target: CanonicalModelRef::custom("trail", "-deepseek-chat"),
            effort: None,
        }
    );

    // Invalid endpoint_ids or missing model separator fail closed
    for bad_slug in [
        "custom--",
        "custom--deepseek",
        "custom--trail-",
        "custom--deepseek--",
        "custom--deepseek--~ehigh",
        "custom--DeepSeek--deepseek-chat",
        "custom--bad_id--deepseek-chat",
        "custom--a~b--deepseek-chat",
        "custom---lead--deepseek-chat",
        "custom--a--b--", // endpoint "a", model "b--" is valid!
        &format!("custom--{}--model", "a".repeat(33)),
        "custom--deepseek--foo..bar",
        "custom--deepseek--.",
        "custom--deepseek--..",
        "CUSTOM--deepseek--model",
    ] {
        if bad_slug == "custom--a--b--" {
            // Confirm `a` + `b--` actually round-trips cleanly as upstream "b--".
            let parsed = parse_routing_slug(bad_slug).expect("valid custom slug");
            assert_eq!(parsed.target, CanonicalModelRef::custom("a", "b--"));
            continue;
        }
        assert!(
            parse_routing_slug(bad_slug).is_err(),
            "expected error for '{bad_slug}'"
        );
    }

    // Max slug length boundary (256 passes, 257 fails on both encode and parse)
    // "custom--e--" = 11 bytes + 122 * 2 ("~0") + 1 ("a") = 256 bytes
    let at_256 = CanonicalModelRef::custom("e", format!("{}a", "~".repeat(122)));
    let slug_256 = try_encode_routing_slug(&at_256, None).expect("256-byte custom slug passes");
    assert_eq!(slug_256.len(), MAX_ROUTING_SLUG_LEN);
    assert_eq!(parse_routing_slug(&slug_256).unwrap().target, at_256);

    let over_257 = CanonicalModelRef::custom("e", "~".repeat(123));
    assert_eq!(
        try_encode_routing_slug(&over_257, None),
        Err(RoutingSlugError::TooLong {
            len: MAX_ROUTING_SLUG_LEN + 1,
            max: MAX_ROUTING_SLUG_LEN,
        })
    );
    let raw_257 = encode_routing_slug(&over_257, None);
    assert_eq!(raw_257.len(), MAX_ROUTING_SLUG_LEN + 1);
    assert_eq!(
        parse_routing_slug(&raw_257),
        Err(RoutingSlugError::TooLong {
            len: MAX_ROUTING_SLUG_LEN + 1,
            max: MAX_ROUTING_SLUG_LEN,
        })
    );
}
