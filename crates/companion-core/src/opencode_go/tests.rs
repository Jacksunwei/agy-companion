use std::sync::{Mutex, MutexGuard};

use super::*;

static LIVE_CATALOG_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Serializes tests that mutate or observe the process-global `LIVE_CATALOG` and restores the
/// previous state on drop (even if a test panics).
struct LiveCatalogGuard {
    _lock: MutexGuard<'static, ()>,
    previous: Option<Arc<OpenCodeGoCatalog>>,
}

impl LiveCatalogGuard {
    fn acquire() -> Self {
        let lock = LIVE_CATALOG_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = LIVE_CATALOG
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Self {
            _lock: lock,
            previous,
        }
    }
}

impl Drop for LiveCatalogGuard {
    fn drop(&mut self) {
        *LIVE_CATALOG
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.previous.take();
    }
}

#[test]
fn reasoning_efforts_drive_picker_variants_defaults_and_clamping() {
    let _guard = LiveCatalogGuard::acquire();
    assert_eq!(
        opencode_go_reasoning_efforts("deepseek-v4.1-flash"),
        vec!["low", "high", "max"]
    );
    assert_eq!(
        opencode_go_picker_efforts("deepseek-v4.1-flash"),
        vec!["low", "high", "max"]
    );
    assert_eq!(
        opencode_go_picker_efforts("grok-4.7"),
        vec!["low", "medium", "high", "xhigh"]
    );
    assert_eq!(
        opencode_go_picker_efforts("step-5"),
        vec!["low", "medium", "high", "xhigh", "max"]
    );
    assert!(
        opencode_go_picker_efforts("kimi-k3").is_empty(),
        "single effort"
    );
    assert_eq!(
        opencode_go_picker_efforts("hy4"),
        vec!["off", "high"],
        "none maps to off"
    );
    assert_eq!(opencode_go_picker_efforts("hy4-flash"), vec!["off", "high"]);
    assert_eq!(
        opencode_go_picker_efforts("gpt-6-luna"),
        vec!["off", "low", "medium", "high", "xhigh", "max"]
    );
    assert!(opencode_go_picker_efforts("longcat-2.5").is_empty());
    assert!(opencode_go_picker_efforts("unknown-model").is_empty());

    assert_eq!(
        opencode_go_default_effort("deepseek-v4.1-flash"),
        Some("high")
    );
    assert_eq!(opencode_go_default_effort("hy4"), Some("high"));
    assert_eq!(opencode_go_default_effort("hy4-flash"), Some("high"));
    assert_eq!(opencode_go_default_effort("grok-4.7"), Some("medium"));
    assert_eq!(opencode_go_default_effort("kimi-k3"), None);

    // Exact, clamped down to the strongest supported effort, or up to the weakest.
    let r = resolve_opencode_go_effort;
    assert_eq!(r("deepseek-v4.1-flash", OpenCodeGoEffort::Max), Some("max"));
    assert_eq!(
        r("deepseek-v4.1-flash", OpenCodeGoEffort::XHigh),
        Some("high")
    );
    assert_eq!(
        r("deepseek-v4.1-flash", OpenCodeGoEffort::Medium),
        Some("low")
    );
    assert_eq!(r("deepseek-v4-pro", OpenCodeGoEffort::Low), Some("high"));
    assert_eq!(r("grok-4.7", OpenCodeGoEffort::Max), Some("xhigh"));
    assert_eq!(r("grok-4.7", OpenCodeGoEffort::Minimal), Some("low"));
    assert_eq!(r("hy4", OpenCodeGoEffort::Off), Some("none"));
    assert_eq!(r("deepseek-v4.1-flash", OpenCodeGoEffort::Off), None);
    assert_eq!(r("longcat-2.5", OpenCodeGoEffort::Max), None);

    assert_eq!(
        split_opencode_go_effort_suffix("deepseek-v4.1-flash-max"),
        ("deepseek-v4.1-flash", Some("max"))
    );
    assert_eq!(
        split_opencode_go_effort_suffix("deepseek-v4.1-flash"),
        ("deepseek-v4.1-flash", None)
    );
    // An unknown base model is never split.
    assert_eq!(
        split_opencode_go_effort_suffix("nonexistent-max"),
        ("nonexistent-max", None)
    );
    assert_eq!(
        split_opencode_go_effort_suffix("deepseek-v4.1-flash-medium"),
        ("deepseek-v4.1-flash-medium", None),
        "unsupported effort suffix stays part of the ID"
    );
    assert_eq!(
        split_opencode_go_effort_suffix("hy4-flash-off"),
        ("hy4-flash", Some("off"))
    );
    assert_eq!(
        split_opencode_go_effort_suffix("deepseek-v4.1-flash-off"),
        ("deepseek-v4.1-flash-off", None),
        "off suffix only splits when base model supports off/none"
    );

    // Single-effort "none"-only model is not a picker choice.
    let none_only = OpenCodeGoCatalog::from_models_json(
        br#"{"object":"list","data":[{"id":"none-only","type":"chat","capabilities":{"reasoning":{"supported":true,"effort":["none"]}},"api":{"chat-completions":{}}}]}"#,
    )
    .unwrap();
    assert!(none_only.picker_efforts("none-only").is_empty());
}

#[test]
fn live_catalog_none_default_effort_maps_to_off_picker_default() {
    let _guard = LiveCatalogGuard::acquire();
    let json = br#"{"object":"list","data":[
      {"id":"hy4-live","type":"chat",
       "capabilities":{"reasoning":{"supported":true,"effort":["none","high"],"default":{"type":"effort","value":"none"}}},
       "api":{"chat-completions":{}}}
    ]}"#;
    let catalog = OpenCodeGoCatalog::from_models_json(json).unwrap();
    install_opencode_go_catalog(catalog);

    assert_eq!(opencode_go_picker_efforts("hy4-live"), vec!["off", "high"]);
    assert_eq!(opencode_go_default_effort("hy4-live"), Some("off"));
    assert_eq!(
        split_opencode_go_effort_suffix("hy4-live-off"),
        ("hy4-live", Some("off"))
    );
}

#[test]
fn namespaced_ids_round_trip_and_reject_bare_ids() {
    let _guard = LiveCatalogGuard::acquire();
    assert_eq!(opencode_go_upstream_model("ocgo-glm-5.4"), Some("glm-5.4"));
    assert!(is_opencode_go_model("ocgo-deepseek-v4.1-flash"));
    assert!(!is_opencode_go_model("glm-5.4"));
    assert!(!is_opencode_go_model("ocgo-"));
    assert!(!is_opencode_go_model("ocgo-../x"));
    assert!(!is_opencode_go_model("ocgo-GLM"));
    assert_eq!(opencode_go_picker_model_id("kimi-k3"), "ocgo-kimi-k3");

    let max_len_base = "a".repeat(MAX_OPENCODE_GO_MODEL_LEN);
    let json = format!(
        r#"{{"object":"list","data":[{{"id":"{max_len_base}","name":"Long Model","type":"chat","capabilities":{{"reasoning":{{"supported":true,"effort":["low","medium"]}}}},"api":{{"chat-completions":{{}}}}}}]}}"#
    );
    let catalog = OpenCodeGoCatalog::from_models_json(json.as_bytes()).unwrap();
    let with_effort = format!("{max_len_base}-medium");
    let (base, effort) = catalog.split_effort_suffix(&with_effort);
    assert_eq!(base, max_len_base);
    assert_eq!(effort, Some("medium"));
    assert!(validate_opencode_go_model(base).is_ok());
    assert!(validate_opencode_go_model(&format!("{max_len_base}a")).is_err());
}

const LIVE_MODELS: &str = r#"{"object":"list","data":[
  {"id":"deepseek-v4.1-flash","name":"DeepSeek V4.1 Flash 1017","type":"chat",
   "modalities":{"input":["text","image/png"],"output":["text"]},
   "capabilities":{"reasoning":{"supported":true,"effort":["low","high","max"]}},
   "limit":{"context":1000000,"output":384000},
   "api":{"chat-completions":{"compatibility":{"reasoning_field":"reasoning_content"}}},
   "recommended_api":"chat-completions"},
  {"id":"grok-4.7","name":"Grok 4.7","type":"chat",
   "modalities":{"input":["text"]},
   "capabilities":{"reasoning":{"supported":true,"default":{"type":"effort","value":"high"},
                                "effort":["xhigh","low","bogus","medium","high"]}},
   "limit":{"context":500000,"output":500000},
   "api":{"responses":{}},"recommended_api":"responses"},
  {"id":"plain-chat","type":"chat","capabilities":{"reasoning":{"supported":false,"effort":["low","high"]}},
   "api":{"chat-completions":{}}},
  {"id":"text-embedding-3-small","type":"embedding","api":{"embeddings":{}}},
  {"id":"old-model","type":"chat","status":"deprecated","api":{"chat-completions":{}}},
  {"id":"Bad/ID","type":"chat","api":{"chat-completions":{}}},
  {"id":"no-api","type":"chat"},
  {"id":"grok-4.7","type":"chat","api":{"chat-completions":{}}}
]}"#;

#[test]
fn live_catalog_keeps_usable_chat_models_with_their_capabilities() {
    let catalog = OpenCodeGoCatalog::from_models_json(LIVE_MODELS.as_bytes()).unwrap();
    assert!(catalog.live);
    let ids: Vec<&str> = catalog.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["deepseek-v4.1-flash", "grok-4.7", "plain-chat"]);

    let flash = catalog.find("deepseek-v4.1-flash").unwrap();
    assert_eq!(
        flash.display_name, "DeepSeek V4.1 Flash",
        "built-in label wins"
    );
    assert_eq!(flash.context_window, 1_000_000);
    assert_eq!(
        flash.max_output_tokens,
        MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS
    );
    assert!(flash.supports_vision);
    assert_eq!(
        flash.reasoning_field,
        OpenCodeGoReasoningField::ReasoningContent
    );
    assert!(flash.reasoning_supported);
    assert_eq!(flash.tool_choices, None);
    assert_eq!(flash.api, OpenCodeGoApi::ChatCompletions);
    assert_eq!(flash.efforts, ["low", "high", "max"]);

    let grok = catalog.find("grok-4.7").unwrap();
    assert_eq!(grok.display_name, "Grok 4.7");
    assert_eq!(grok.api, OpenCodeGoApi::Responses);
    assert!(!grok.supports_vision);
    assert_eq!(grok.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(grok.reasoning_supported);
    assert_eq!(grok.tool_choices, None);
    assert_eq!(
        grok.efforts,
        ["low", "medium", "high", "xhigh"],
        "ordered, unknown dropped"
    );
    assert_eq!(grok.default_effort, Some("high"));

    let plain = catalog.find("plain-chat").unwrap();
    assert_eq!(plain.display_name, "Plain Chat");
    assert!(!plain.reasoning_supported);
    assert_eq!(plain.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(plain.efforts.is_empty(), "reasoning unsupported");
    assert_eq!(plain.context_window, FALLBACK_OPENCODE_GO_CONTEXT_WINDOW);
}

#[test]
fn live_catalog_bounds_untrusted_limits_and_names() {
    let body = r#"{"data":[
      {"id":"huge","name":"Huge\u202eevil","type":"chat","limit":{"context":999999999999},
       "api":{"chat-completions":{}}},
      {"id":"zero-width","name":"Zero\u200bWidth","type":"chat","api":{"chat-completions":{}}},
      {"id":"nice","name":"Nice Model 2.0 (Free)","type":"chat","api":{"chat-completions":{}}}
    ]}"#;
    let catalog = OpenCodeGoCatalog::from_models_json(body.as_bytes()).unwrap();
    let huge = catalog.find("huge").unwrap();
    assert_eq!(huge.context_window, MAX_OPENCODE_GO_CONTEXT_WINDOW);
    assert_eq!(
        huge.display_name, "Huge",
        "bidi override rejected, ID title-cased"
    );
    assert_eq!(
        catalog.find("zero-width").unwrap().display_name,
        "Zero Width"
    );
    assert_eq!(
        catalog.find("nice").unwrap().display_name,
        "Nice Model 2.0 (Free)"
    );
}

#[test]
fn live_catalog_caps_models_at_max_catalog_models() {
    let entries: Vec<String> = (0..(MAX_OPENCODE_GO_CATALOG_MODELS + 25))
        .map(|i| format!(r#"{{"id":"model-{i}","type":"chat","api":{{"chat-completions":{{}}}}}}"#))
        .collect();
    let body = format!(r#"{{"data":[{}]}}"#, entries.join(","));
    let catalog = OpenCodeGoCatalog::from_models_json(body.as_bytes()).unwrap();
    assert_eq!(catalog.models.len(), MAX_OPENCODE_GO_CATALOG_MODELS);
    assert!(catalog.find("model-0").is_some());
    assert!(
        catalog
            .find(&format!("model-{}", MAX_OPENCODE_GO_CATALOG_MODELS - 1))
            .is_some()
    );
    assert!(
        catalog
            .find(&format!("model-{MAX_OPENCODE_GO_CATALOG_MODELS}"))
            .is_none()
    );
}

#[test]
fn live_catalog_sorts_popular_paid_before_free_and_training_and_parses_costs() {
    let body = br#"{
      "data": [
        {"id":"contrib-new","name":"Contrib New","type":"chat","release_date":"2026-12-09","go":{"featured":true,"training":true},"api":{"chat-completions":{}},"cost":{"text":{"input":{"price":0.1,"cache":{"read":0.002}},"output":{"price":0.2}}}},
        {"id":"subq-savant-1.4-free","name":"SubQ Savant 1.4 (Free)","type":"chat","release_date":"2026-12-06","go":{"featured":true,"training":false},"api":{"responses":{}},"cost":{"text":{"input":{"price":0,"cache":{"read":0}},"output":{"price":0}}}},
        {"id":"old-std","name":"Old Std","type":"chat","release_date":"2026-06-01","go":{"featured":false,"training":false},"api":{"chat-completions":{}}},
        {"id":"glm-5.4","name":"GLM-5.4","type":"chat","release_date":"2026-12-03","go":{"featured":false,"training":false},"api":{"chat-completions":{}},"cost":{"text":{"input":{"price":1.4,"cache":{"read":0.26}},"output":{"price":4.4}}}},
        {"id":"new-feat","name":"New Feat","type":"chat","release_date":"2026-12-01","go":{"featured":true,"training":false},"api":{"chat-completions":{}},"cost":{"text":{"input":{"price":1.5,"cache":{"read":0.15}},"output":{"price":4.5}}}},
        {"id":"kimi-k3.1-pro","name":"Kimi K3.1 Pro","type":"chat","release_date":"2026-10-23","go":{"featured":true,"training":false},"api":{"chat-completions":{}}}
      ]
    }"#;
    let catalog = OpenCodeGoCatalog::from_models_json(body).unwrap();
    let ids: Vec<&str> = catalog.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "glm-5.4",
            "kimi-k3.1-pro",
            "new-feat",
            "old-std",
            "subq-savant-1.4-free",
            "contrib-new",
        ]
    );
    let nf = catalog.find("new-feat").unwrap();
    assert_eq!(nf.input_per_m, Some(1.5));
    assert_eq!(nf.cached_per_m, Some(0.15));
    assert_eq!(nf.output_per_m, Some(4.5));
    assert!(!nf.training);
    assert!(nf.featured);
    assert!(catalog.find("contrib-new").unwrap().training);
}

#[test]
fn catalog_id_ending_like_an_effort_is_never_split() {
    let model = |id: &str| OpenCodeGoModelInfo {
        id: id.to_string(),
        display_name: id.to_string(),
        publisher: None,
        description: None,
        context_window: 1,
        max_output_tokens: 1,
        supports_vision: false,
        reasoning_field: OpenCodeGoReasoningField::None,
        reasoning_supported: true,
        api: OpenCodeGoApi::ChatCompletions,
        reasoning_toggle: false,
        reasoning_budget_supported: false,
        reasoning_budget_max: None,
        supports_temperature: true,
        supports_top_p: true,
        supports_top_k: true,
        supports_pdf: false,
        supports_explicit_cache: false,
        efforts: vec!["low", "high", "max"],
        default_effort: None,
        tool_choices: None,
        featured: false,
        training: false,
        release_date: None,
        input_per_m: None,
        cached_per_m: None,
        cache_write_per_m: None,
        output_per_m: None,
    };
    let catalog = OpenCodeGoCatalog {
        models: vec![model("zeta"), model("zeta-max")],
        live: true,
    };
    assert_eq!(catalog.split_effort_suffix("zeta-max"), ("zeta-max", None));
    assert_eq!(
        catalog.split_effort_suffix("zeta-high"),
        ("zeta", Some("high"))
    );
    assert_eq!(
        catalog.split_effort_suffix("zeta-medium"),
        ("zeta-medium", None)
    );
}

#[test]
fn live_catalog_rejects_unusable_bodies() {
    assert!(OpenCodeGoCatalog::from_models_json(b"not json").is_err());
    assert!(OpenCodeGoCatalog::from_models_json(br#"{"models":[]}"#).is_err());
    assert!(
        OpenCodeGoCatalog::from_models_json(
            br#"{"data":[{"id":"e","type":"embedding","api":{"embeddings":{}}}]}"#
        )
        .is_err()
    );
}

#[test]
fn installed_live_catalog_drives_lookups() {
    let _guard = LiveCatalogGuard::acquire();
    let mut catalog = OpenCodeGoCatalog::seed();
    let live = OpenCodeGoCatalog::from_models_json(LIVE_MODELS.as_bytes()).unwrap();
    catalog.models.retain(|m| m.id != "grok-4.7");
    catalog
        .models
        .extend(live.models.into_iter().filter(|m| m.id == "grok-4.7"));
    catalog.live = true;
    install_opencode_go_catalog(catalog);

    assert_eq!(opencode_go_display_name("grok-4.7"), "Grok 4.7");
    assert_eq!(opencode_go_default_effort("grok-4.7"), Some("high"));
    assert_eq!(
        split_opencode_go_effort_suffix("grok-4.7-xhigh"),
        ("grok-4.7", Some("xhigh"))
    );
    assert!(opencode_go_model_available("grok-4.7"));
    assert!(!opencode_go_model_available("vanished-model"));
    assert!(
        opencode_go_model_presets()
            .iter()
            .any(|p| p.id == "grok-4.7")
    );

    install_opencode_go_catalog(OpenCodeGoCatalog::seed());
    assert!(
        opencode_go_model_available("vanished-model"),
        "built-in list is not live"
    );
}

#[test]
fn subq_savant_is_a_responses_model_with_effort_variants() {
    let _guard = LiveCatalogGuard::acquire();
    for id in ["subq-savant-1.5", "subq-savant-1.4"] {
        let m = find_opencode_go_model(id).expect("curated");
        assert_eq!(m.api, OpenCodeGoApi::Responses);
        assert!(m.supports_vision);
        assert!(!m.supports_temperature, "{id} disables temperature");
        assert!(m.supports_pdf, "{id} supports PDF");
        assert_eq!(m.context_window, 4_194_304);
        assert_eq!(opencode_go_picker_efforts(id), vec!["low", "high", "max"]);
        assert_eq!(opencode_go_default_effort(id), Some("high"));
    }
    assert!(
        find_opencode_go_model("subq-savant-1.4-free").is_none(),
        "retired subq-savant-1.4-free should be removed from seed catalog"
    );
}

#[test]
fn namespaced_ids_never_collide_with_other_providers() {
    for m in CURATED_OPENCODE_GO_MODELS {
        let id = opencode_go_picker_model_id(m.id);
        assert!(!crate::is_ollama_model(&id), "{id} routed to Ollama");
        assert!(!crate::is_codex_model(&id), "{id} routed to Codex");
        assert!(
            !crate::is_supported_gemini_model(&id),
            "{id} routed to Gemini"
        );
        assert_eq!(crate::canonicalize_model_id(&id), id);
    }
}

#[test]
fn defaults_are_curated_and_valid() {
    let _guard = LiveCatalogGuard::acquire();
    assert_eq!(
        DEFAULT_ENABLED_OPENCODE_GO_MODELS,
        &["kimi-k3.1-pro", "deepseek-v4.1-flash"]
    );
    let defaults = normalize_enabled_opencode_go_models(default_enabled_opencode_go_models())
        .expect("valid defaults");
    for id in defaults {
        let model = find_opencode_go_model(&id).unwrap_or_else(|| panic!("missing default {id}"));
        assert!(
            !model.training,
            "default model {id} must not require training opt-in"
        );
    }
}

#[test]
fn limits_fall_back_for_unknown_models() {
    let _guard = LiveCatalogGuard::acquire();
    let (ctx, out, compaction, vision) = opencode_go_model_limits("some-new-model");
    assert_eq!(ctx, FALLBACK_OPENCODE_GO_CONTEXT_WINDOW);
    assert_eq!(out, FALLBACK_OPENCODE_GO_MAX_OUTPUT_TOKENS);
    assert!(compaction > 0 && compaction < ctx);
    assert!(!vision);
    assert_eq!(opencode_go_display_name("some-new-model"), "Some New Model");
}

#[test]
fn live_catalog_derives_publishers_and_sanitizes_descriptions() {
    let long_desc = "a".repeat(MAX_OPENCODE_GO_DESCRIPTION_LEN + 1);
    let max_desc = "b".repeat(MAX_OPENCODE_GO_DESCRIPTION_LEN);
    let body = format!(
        r#"{{"data":[
          {{"id":"m-meta","canonical_id":"meta/llama-5","description":"  Fast multimodal model.  ","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-zhipu","canonical_id":"zhipu/glm-x","description":"{max_desc}","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-zai","canonical_id":"z-ai/glm-y","description":"{long_desc}","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-moon","canonical_id":"moonshotai/kimi-x","description":"Line1\nLine2","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-xai","canonical_id":"x-ai/grok-x","description":"Bidi\u202eoverride","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-zw","canonical_id":"deepseek/ds-x","description":"Zero\u200bwidth","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-custom","canonical_id":"acme-labs_2/model-1","description":"   ","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-dot","canonical_id":"acme.ai/model-1","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-bad-pub","canonical_id":"Bad Prefix/model-1","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-no-slash","canonical_id":"noslash","type":"chat","api":{{"chat-completions":{{}}}}}},
          {{"id":"m-trailing-slash","canonical_id":"openai/","type":"chat","api":{{"chat-completions":{{}}}}}}
        ]}}"#
    );
    let catalog = OpenCodeGoCatalog::from_models_json(body.as_bytes()).unwrap();

    let meta = catalog.find("m-meta").unwrap();
    assert_eq!(meta.publisher.as_deref(), Some("Meta"));
    assert_eq!(meta.description.as_deref(), Some("Fast multimodal model."));

    let zhipu = catalog.find("m-zhipu").unwrap();
    assert_eq!(zhipu.publisher.as_deref(), Some("Z.ai"));
    assert_eq!(zhipu.description.as_deref(), Some(max_desc.as_str()));

    let zai = catalog.find("m-zai").unwrap();
    assert_eq!(zai.publisher.as_deref(), Some("Z.ai"));
    assert_eq!(zai.description, None, "over-length description rejected");

    let moon = catalog.find("m-moon").unwrap();
    assert_eq!(moon.publisher.as_deref(), Some("Moonshot AI"));
    assert_eq!(moon.description, None, "control char rejected");

    let xai = catalog.find("m-xai").unwrap();
    assert_eq!(xai.publisher.as_deref(), Some("xAI"));
    assert_eq!(xai.description, None, "bidi override rejected");

    let zw = catalog.find("m-zw").unwrap();
    assert_eq!(zw.publisher.as_deref(), Some("DeepSeek"));
    assert_eq!(zw.description, None, "zero-width char rejected");

    let custom = catalog.find("m-custom").unwrap();
    assert_eq!(custom.publisher.as_deref(), Some("Acme Labs 2"));
    assert_eq!(custom.description, None, "blank description rejected");

    assert_eq!(
        catalog.find("m-dot").unwrap().publisher.as_deref(),
        Some("Acme.ai")
    );
    assert_eq!(catalog.find("m-bad-pub").unwrap().publisher, None);
    assert_eq!(catalog.find("m-no-slash").unwrap().publisher, None);
    assert_eq!(catalog.find("m-trailing-slash").unwrap().publisher, None);
}

#[test]
fn seed_catalog_provides_curated_publisher_and_description_fallbacks() {
    let seed = OpenCodeGoCatalog::seed();
    assert_eq!(seed.models.len(), CURATED_OPENCODE_GO_MODELS.len());
    for model in &seed.models {
        let desc = model
            .description
            .as_deref()
            .unwrap_or_else(|| panic!("missing seed description for {}", model.id));
        assert!(
            !desc.is_empty()
                && desc.len() <= MAX_OPENCODE_GO_DESCRIPTION_LEN
                && desc.chars().all(|c| c == ' ' || c.is_ascii_graphic()),
            "invalid seed description for {}: {desc:?}",
            model.id
        );
    }
    assert_eq!(
        seed.find("glm-5.4").unwrap().publisher.as_deref(),
        Some("Z.ai")
    );
    assert_eq!(
        seed.find("kimi-k3.1-pro").unwrap().publisher.as_deref(),
        Some("Moonshot AI")
    );
    assert_eq!(
        seed.find("deepseek-v4.1-flash")
            .unwrap()
            .publisher
            .as_deref(),
        Some("DeepSeek")
    );
    assert_eq!(
        seed.find("minimax-m4").unwrap().publisher.as_deref(),
        Some("MiniMax")
    );
    assert_eq!(
        seed.find("mimo-v2.6-pro").unwrap().publisher.as_deref(),
        Some("Xiaomi")
    );
    assert_eq!(
        seed.find("hy4").unwrap().publisher.as_deref(),
        Some("Tencent")
    );
    assert_eq!(
        seed.find("longcat-2.5").unwrap().publisher.as_deref(),
        Some("Meituan")
    );
    assert_eq!(
        seed.find("step-5").unwrap().publisher.as_deref(),
        Some("StepFun")
    );
    assert_eq!(
        seed.find("grok-4.7").unwrap().publisher.as_deref(),
        Some("xAI")
    );
}

#[test]
fn minimal_effort_resolves_without_picker_label_in_live_catalog() {
    let _guard = LiveCatalogGuard::acquire();
    let json = br#"{"object":"list","data":[
      {"id":"minimal-model","type":"chat",
       "capabilities":{"reasoning":{"supported":true,"effort":["minimal","low","high"]}},
       "api":{"chat-completions":{}}}
    ]}"#;
    let catalog = OpenCodeGoCatalog::from_models_json(json).unwrap();
    install_opencode_go_catalog(catalog);

    assert_eq!(
        opencode_go_picker_efforts("minimal-model"),
        vec!["low", "high"],
        "minimal has no Antigravity effort label"
    );
    assert_eq!(
        resolve_opencode_go_effort("minimal-model", OpenCodeGoEffort::Minimal),
        Some("minimal")
    );
}

#[test]
fn live_catalog_parses_reasoning_field_and_supported_invariants() {
    let body = br#"{"object":"list","data":[
      {"id":"rc-model","type":"chat",
       "capabilities":{"reasoning":{"supported":true,"effort":["low","high"]}},
       "api":{"chat-completions":{"compatibility":{"reasoning_field":"reasoning_content"}}}},
      {"id":"rd-model","type":"chat",
       "capabilities":{"reasoning":{"supported":true}},
       "api":{"chat-completions":{"compatibility":{"reasoning_field":"reasoning_details"}}}},
      {"id":"absent-field","type":"chat",
       "capabilities":{"reasoning":{"supported":true}},
       "api":{"chat-completions":{}}},
      {"id":"unknown-field","type":"chat",
       "capabilities":{"reasoning":{"supported":true}},
       "api":{"chat-completions":{"compatibility":{"reasoning_field":"thinking_trace"}}}},
      {"id":"rc-without-supported-flag","type":"chat",
       "capabilities":{"reasoning":{"supported":false,"effort":["low","high"]}},
       "api":{"chat-completions":{"compatibility":{"reasoning_field":"reasoning_content"}}}},
      {"id":"dual-responses","type":"chat",
       "capabilities":{"reasoning":{"supported":true,"effort":["low","high"]}},
       "api":{
         "chat-completions":{"compatibility":{"reasoning_field":"reasoning_content"}},
         "responses":{}
       },
       "recommended_api":"responses"},
      {"id":"no-reasoning","type":"chat",
       "capabilities":{"reasoning":{"supported":false,"effort":["low","high"]}},
       "api":{"chat-completions":{}}}
    ]}"#;
    let catalog = OpenCodeGoCatalog::from_models_json(body).unwrap();

    let rc = catalog.find("rc-model").unwrap();
    assert_eq!(
        rc.reasoning_field,
        OpenCodeGoReasoningField::ReasoningContent
    );
    assert!(rc.reasoning_supported);
    assert_eq!(rc.efforts, ["low", "high"]);

    let rd = catalog.find("rd-model").unwrap();
    assert_eq!(
        rd.reasoning_field,
        OpenCodeGoReasoningField::ReasoningDetails
    );
    assert!(rd.reasoning_supported);
    assert!(rd.efforts.is_empty());

    let absent = catalog.find("absent-field").unwrap();
    assert_eq!(absent.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(absent.reasoning_supported);
    assert!(absent.efforts.is_empty());

    let unknown = catalog.find("unknown-field").unwrap();
    assert_eq!(unknown.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(unknown.reasoning_supported);

    let rc_unsup = catalog.find("rc-without-supported-flag").unwrap();
    assert_eq!(
        rc_unsup.reasoning_field,
        OpenCodeGoReasoningField::ReasoningContent
    );
    assert!(
        rc_unsup.reasoning_supported,
        "non-None reasoning_field forces reasoning_supported = true"
    );
    assert!(
        rc_unsup.efforts.is_empty(),
        "efforts remain empty when capabilities.reasoning.supported is false"
    );

    let dual = catalog.find("dual-responses").unwrap();
    assert_eq!(dual.api, OpenCodeGoApi::Responses);
    assert_eq!(dual.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(dual.reasoning_supported);

    let no_r = catalog.find("no-reasoning").unwrap();
    assert!(!no_r.reasoning_supported);
    assert!(no_r.efforts.is_empty());
    assert_eq!(no_r.reasoning_field, OpenCodeGoReasoningField::None);
}

#[test]
fn live_catalog_parses_tool_choices_from_active_api_branch() {
    let body = br#"{"object":"list","data":[
      {"id":"all-choices","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":["auto","none","required","tool"]}}}}},
      {"id":"auto-only","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":["auto"]}}}}},
      {"id":"auto-none-resp","type":"chat",
       "api":{"responses":{"capabilities":{"tools":{"choice":["auto","none"]}}}}},
      {"id":"dedup-filter","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":["required","auto","future_mode",123,"required"]}}}}},
      {"id":"absent-choices","type":"chat",
       "api":{"chat-completions":{}}},
      {"id":"null-choices","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":null}}}}},
      {"id":"object-choices","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":{"auto":true}}}}}},
      {"id":"string-choices","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":"auto"}}}}},
      {"id":"empty-choices","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":[]}}}}},
      {"id":"unknown-only","type":"chat",
       "api":{"chat-completions":{"capabilities":{"tools":{"choice":["future_mode"]}}}}},
      {"id":"dual-uses-active","type":"chat",
       "api":{
         "chat-completions":{"capabilities":{"tools":{"choice":["auto"]}}},
         "responses":{"capabilities":{"tools":{"choice":["auto","none","required"]}}}
       },
       "recommended_api":"responses"},
      {"id":"dual-no-leak","type":"chat",
       "api":{
         "chat-completions":{"capabilities":{"tools":{"choice":["auto"]}}},
         "responses":{}
       },
       "recommended_api":"responses"},
      {"id":"dual-chat-active","type":"chat",
       "capabilities":{"reasoning":{"supported":true,"effort":["low","high"]}},
       "api":{
         "chat-completions":{
           "compatibility":{"reasoning_field":"reasoning_content"},
           "capabilities":{"tools":{"choice":["auto","required"]}}
         },
         "responses":{
           "capabilities":{"tools":{"choice":["auto","none","required","tool"]}}
         }
       },
       "recommended_api":"chat-completions"}
    ]}"#;
    let catalog = OpenCodeGoCatalog::from_models_json(body).unwrap();

    assert_eq!(
        catalog.find("all-choices").unwrap().tool_choices,
        Some(vec!["auto", "none", "required", "tool"])
    );
    assert_eq!(
        catalog.find("auto-only").unwrap().tool_choices,
        Some(vec!["auto"])
    );
    assert_eq!(
        catalog.find("auto-none-resp").unwrap().tool_choices,
        Some(vec!["auto", "none"])
    );
    assert_eq!(
        catalog.find("dedup-filter").unwrap().tool_choices,
        Some(vec!["required", "auto"])
    );
    assert_eq!(catalog.find("absent-choices").unwrap().tool_choices, None);
    assert_eq!(catalog.find("null-choices").unwrap().tool_choices, None);
    assert_eq!(catalog.find("object-choices").unwrap().tool_choices, None);
    assert_eq!(catalog.find("string-choices").unwrap().tool_choices, None);
    assert_eq!(
        catalog.find("empty-choices").unwrap().tool_choices,
        Some(vec![])
    );
    assert_eq!(catalog.find("unknown-only").unwrap().tool_choices, None);
    assert_eq!(
        catalog.find("dual-uses-active").unwrap().tool_choices,
        Some(vec!["auto", "none", "required"])
    );
    assert_eq!(catalog.find("dual-no-leak").unwrap().tool_choices, None);

    let dual_chat = catalog.find("dual-chat-active").unwrap();
    assert_eq!(dual_chat.api, OpenCodeGoApi::ChatCompletions);
    assert_eq!(
        dual_chat.reasoning_field,
        OpenCodeGoReasoningField::ReasoningContent
    );
    assert_eq!(dual_chat.tool_choices, Some(vec!["auto", "required"]));
}

#[test]
fn live_catalog_recognizes_zhipuai_publisher_prefix() {
    let body = br#"{"data":[
      {"id":"glm-5.4","canonical_id":"zhipuai/glm-5.4","type":"chat","api":{"chat-completions":{}}}
    ]}"#;
    let catalog = OpenCodeGoCatalog::from_models_json(body).unwrap();
    assert_eq!(
        catalog.find("glm-5.4").unwrap().publisher.as_deref(),
        Some("Z.ai")
    );
}

#[test]
fn seed_catalog_preserves_model_count_capabilities_and_invariants() {
    fn assert_copy<T: Copy>() {}
    assert_copy::<CuratedOpenCodeGoModel>();
    assert_copy::<OpenCodeGoApi>();
    assert_copy::<OpenCodeGoReasoningField>();

    let seed = OpenCodeGoCatalog::seed();
    assert_eq!(seed.models.len(), 28);

    for retired in [
        "hy4-preview",
        "hy3",
        "muse-spark-1.3-contributor",
        "muse-spark-1.2-contributor",
        "muse-ember-1.1-free",
        "subq-savant-1.4-free",
    ] {
        assert!(
            seed.find(retired).is_none(),
            "retired/non-durable model {retired} must not be in seed"
        );
    }

    for model in &seed.models {
        assert!(
            model.reasoning_supported,
            "all 28 seed models support reasoning: {}",
            model.id
        );
        let expected_tool_choices: Option<&[&str]> = match model.id.as_str() {
            "grok-4.7"
            | "gpt-6-luna"
            | "gpt-5.6-luna"
            | "deepseek-v4.1-flash"
            | "deepseek-v4-pro"
            | "beam-contributor"
            | "claude-haiku-5-5" => Some(&["auto", "none", "required", "tool"]),
            "qwen4-max" | "qwen3.8-max" | "qwen3.8-flash" | "qwen3.7-plus" => {
                Some(&["auto", "none", "tool"])
            }
            "kimi-k3.1-pro" | "kimi-k3" => Some(&["auto", "none", "required"]),
            "subq-savant-1.5" | "subq-savant-1.4" => Some(&["auto", "none"]),
            "glm-5.4" | "glm-5.3" | "glm-5.3-flash" | "minimax-m4" | "minimax-m3.1-flash"
            | "minimax-m3" | "mimo-v2.6-pro" | "mimo-v2.6-flash" => Some(&["auto"]),
            "hy4" | "hy4-flash" | "longcat-2.5" | "step-5" | "iceman-contributor-free" => None,
            other => panic!("unexpected seed model in tool_choices assertion: {other}"),
        };
        assert_eq!(
            model.tool_choices.as_deref(),
            expected_tool_choices,
            "seed tool_choices mismatch for {}",
            model.id
        );
    }

    for no_effort in [
        "iceman-contributor-free",
        "mimo-v2.6-pro",
        "mimo-v2.6-flash",
        "longcat-2.5",
    ] {
        let model = seed.find(no_effort).unwrap();
        assert!(model.efforts.is_empty(), "{no_effort} has no efforts");
        assert!(
            model.reasoning_supported,
            "{no_effort} still has reasoning_supported = true"
        );
    }

    let grok = seed.find("grok-4.7").unwrap();
    assert_eq!(grok.api, OpenCodeGoApi::Responses);
    assert_eq!(grok.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(grok.reasoning_supported);
    assert_eq!(grok.context_window, 500_000);
    assert_eq!(grok.max_output_tokens, 131_072);
    assert!(grok.supports_vision);
    assert!(!grok.training);
    assert_eq!(grok.publisher.as_deref(), Some("xAI"));
    assert_eq!(grok.efforts, ["low", "medium", "high", "xhigh"]);
    assert_eq!(grok.default_effort, None);
    assert_eq!(
        grok.tool_choices.as_deref(),
        Some(["auto", "none", "required", "tool"].as_slice())
    );

    let gpt6 = seed.find("gpt-6-luna").unwrap();
    assert_eq!(gpt6.api, OpenCodeGoApi::Responses);
    assert_eq!(gpt6.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(gpt6.reasoning_supported);
    assert_eq!(gpt6.context_window, 1_050_000);
    assert_eq!(gpt6.max_output_tokens, 128_000);
    assert!(gpt6.supports_vision);
    assert!(!gpt6.training);
    assert_eq!(gpt6.publisher.as_deref(), Some("OpenAI"));
    assert_eq!(
        gpt6.efforts,
        ["none", "low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(gpt6.default_effort, None);
    assert_eq!(
        gpt6.tool_choices.as_deref(),
        Some(["auto", "none", "required", "tool"].as_slice())
    );

    let gpt56 = seed.find("gpt-5.6-luna").unwrap();
    assert_eq!(gpt56.api, OpenCodeGoApi::Responses);
    assert_eq!(gpt56.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(gpt56.reasoning_supported);
    assert_eq!(gpt56.context_window, 1_050_000);
    assert_eq!(gpt56.max_output_tokens, 128_000);
    assert!(gpt56.supports_vision);
    assert!(!gpt56.training);
    assert_eq!(gpt56.publisher.as_deref(), Some("OpenAI"));
    assert_eq!(
        gpt56.efforts,
        ["none", "low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(gpt56.default_effort, None);
    assert_eq!(
        gpt56.tool_choices.as_deref(),
        Some(["auto", "none", "required", "tool"].as_slice())
    );

    let iceman = seed.find("iceman-contributor-free").unwrap();
    assert_eq!(
        iceman.reasoning_field,
        OpenCodeGoReasoningField::ReasoningDetails
    );
    assert!(iceman.reasoning_supported);
    assert_eq!(iceman.tool_choices, None);

    let hy4 = seed.find("hy4").unwrap();
    assert_eq!(
        hy4.reasoning_field,
        OpenCodeGoReasoningField::ReasoningContent
    );
    assert!(hy4.reasoning_supported);
    assert_eq!(hy4.tool_choices, None);

    let step5 = seed.find("step-5").unwrap();
    assert_eq!(step5.efforts, ["low", "medium", "high", "xhigh", "max"]);
    assert_eq!(
        step5.reasoning_field,
        OpenCodeGoReasoningField::ReasoningContent
    );
    assert!(step5.reasoning_supported);
    assert_eq!(step5.tool_choices, None);

    let kimi_pro = seed.find("kimi-k3.1-pro").unwrap();
    assert_eq!(kimi_pro.default_effort, Some("max"));
    assert_eq!(
        kimi_pro.tool_choices.as_deref(),
        Some(["auto", "none", "required"].as_slice())
    );

    let minimax_m4 = seed.find("minimax-m4").unwrap();
    assert_eq!(minimax_m4.default_effort, Some("max"));
    assert_eq!(
        minimax_m4.tool_choices.as_deref(),
        Some(["auto"].as_slice())
    );

    let subq = seed.find("subq-savant-1.5").unwrap();
    assert_eq!(subq.default_effort, Some("high"));
    assert_eq!(subq.publisher.as_deref(), Some("Subquadratic"));
    assert_eq!(
        subq.tool_choices.as_deref(),
        Some(["auto", "none"].as_slice())
    );
    assert!(!subq.supports_temperature);

    let beam = seed.find("beam-contributor").unwrap();
    assert_eq!(beam.publisher.as_deref(), Some("Reflection"));
    assert_eq!(
        beam.tool_choices.as_deref(),
        Some(["auto", "none", "required", "tool"].as_slice())
    );

    let _guard = LiveCatalogGuard::acquire();
    assert_eq!(opencode_go_default_effort("kimi-k3.1-pro"), Some("max"));
    assert_eq!(opencode_go_default_effort("minimax-m4"), Some("max"));
}

#[test]
fn seed_catalog_places_paid_frontier_models_ahead_of_contributor_and_in_top_eight() {
    let seed = OpenCodeGoCatalog::seed();
    let idx = |id: &str| {
        seed.models
            .iter()
            .position(|m| m.id == id)
            .unwrap_or_else(|| panic!("missing seed model {id}"))
    };
    let beam_idx = idx("beam-contributor");
    assert!(idx("gpt-6-luna") < 8, "gpt-6-luna should be in top 8");
    assert!(idx("grok-4.7") < 8, "grok-4.7 should be in top 8");
    assert!(idx("gpt-6-luna") < beam_idx);
    assert!(idx("grok-4.7") < beam_idx);
    assert!(idx("gpt-5.6-luna") < beam_idx);

    let pop_idx = |id: &str| {
        OPENCODE_GO_POPULARITY_ORDER
            .iter()
            .position(|m| *m == id)
            .unwrap_or_else(|| panic!("missing popularity model {id}"))
    };
    assert!(
        pop_idx("gpt-6-luna") < 8,
        "gpt-6-luna should remain in live top 8"
    );
    assert!(
        pop_idx("grok-4.7") < 8,
        "grok-4.7 should remain in live top 8"
    );
    assert!(pop_idx("claude-haiku-5-5") < pop_idx("qwen3.8-max"));
    assert!(pop_idx("qwen4-max") < pop_idx("qwen3.8-max"));
}

#[test]
fn live_catalog_falls_back_when_active_api_reasoning_is_null() {
    let body = serde_json::json!({
        "data": [{
            "id": "null-reasoning-model",
            "name": "Null Reasoning Fallback",
            "type": "chat",
            "recommended_api": "chat-completions",
            "capabilities": {
                "reasoning": { "supported": true, "effort": ["low", "high"] }
            },
            "api": {
                "chat-completions": {
                    "capabilities": {
                        "reasoning": null
                    }
                }
            },
            "limit": { "context": 128_000, "output": 32_768 }
        }]
    });
    let catalog = OpenCodeGoCatalog::from_models_json(&serde_json::to_vec(&body).expect("json"))
        .expect("catalog");
    let model = catalog.find("null-reasoning-model").expect("model");
    assert!(model.reasoning_supported);
    assert_eq!(model.efforts, vec!["low", "high"]);
}

#[test]
fn live_catalog_selects_messages_api_and_per_field_capability_fallback() {
    let body = br#"{
      "data": [
        {
          "id": "partial-cap-fallback",
          "name": "Partial Cap Fallback",
          "type": "chat",
          "canonical_id": "alibaba/partial-cap",
          "modalities": { "input": ["text", "image/png", "application/pdf"] },
          "capabilities": {
            "temperature": false,
            "top_p": true,
            "top_k": false,
            "reasoning": {
              "supported": true,
              "effort": ["low", "high"],
              "default": { "type": "effort", "value": "high" },
              "budget": { "max": 262144 }
            },
            "cache": { "explicit": ["5m"] }
          },
          "limit": { "context": 1000000, "output": 262144 },
          "api": {
            "messages": {
              "capabilities": {
                "reasoning": { "toggle": true },
                "tools": { "choice": ["auto", "none", "tool"] }
              }
            }
          }
        },
        {
          "id": "minimax-m4",
          "name": "MiniMax M4",
          "type": "chat",
          "canonical_id": "minimax/minimax-m4",
          "capabilities": {
            "temperature": false,
            "top_p": false,
            "top_k": false,
            "reasoning": {
              "supported": true,
              "effort": ["low", "medium", "high", "xhigh", "max"],
              "default": { "type": "effort", "value": "max" }
            }
          },
          "limit": { "context": 1000000, "output": 131072 },
          "api": {
            "chat-completions": {
              "compatibility": { "reasoning_field": "reasoning_content" },
              "capabilities": { "tools": { "choice": ["auto"] } }
            },
            "messages": {
              "capabilities": { "tools": { "choice": ["auto"] } }
            }
          },
          "recommended_api": "chat-completions"
        },
        {
          "id": "prefer-messages-over-chat",
          "type": "chat",
          "api": {
            "chat-completions": { "compatibility": { "reasoning_field": "reasoning_content" } },
            "messages": {}
          },
          "recommended_api": "messages"
        },
        {
          "id": "fallback-order-chat-wins",
          "type": "chat",
          "api": {
            "chat-completions": { "compatibility": { "reasoning_field": "reasoning_content" } },
            "responses": {},
            "messages": {}
          },
          "recommended_api": "unknown-api"
        },
        {
          "id": "fallback-order-responses-wins",
          "type": "chat",
          "api": {
            "responses": {},
            "messages": {}
          }
        },
        {
          "id": "non-object-recommended-falls-back",
          "type": "chat",
          "api": {
            "messages": null,
            "responses": {}
          },
          "recommended_api": "messages"
        },
        {
          "id": "no-supported-api",
          "type": "chat",
          "api": { "embeddings": {} }
        }
      ]
    }"#;

    let catalog = OpenCodeGoCatalog::from_models_json(body).unwrap();
    assert!(catalog.find("no-supported-api").is_none());

    let p = catalog.find("partial-cap-fallback").unwrap();
    assert_eq!(p.api, OpenCodeGoApi::Messages);
    assert_eq!(p.publisher.as_deref(), Some("Alibaba"));
    assert_eq!(p.reasoning_field, OpenCodeGoReasoningField::None);
    assert!(p.reasoning_supported);
    assert!(p.reasoning_toggle);
    assert!(p.reasoning_budget_supported);
    assert_eq!(
        p.reasoning_budget_max,
        Some(MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS)
    );
    assert_eq!(
        p.max_output_tokens,
        MAX_ADVERTISED_OPENCODE_GO_OUTPUT_TOKENS
    );
    assert_eq!(p.efforts, ["low", "high"]);
    assert_eq!(p.default_effort, Some("high"));
    assert!(!p.supports_temperature);
    assert!(p.supports_top_p);
    assert!(!p.supports_top_k);
    assert!(p.supports_vision);
    assert!(p.supports_pdf);
    assert!(p.supports_explicit_cache);
    assert_eq!(
        p.tool_choices.as_deref(),
        Some(["auto", "none", "tool"].as_slice())
    );

    let m4 = catalog.find("minimax-m4").unwrap();
    assert_eq!(m4.api, OpenCodeGoApi::ChatCompletions);
    assert_eq!(
        m4.reasoning_field,
        OpenCodeGoReasoningField::ReasoningContent
    );
    assert!(!m4.supports_temperature);
    assert!(!m4.supports_top_p);
    assert!(!m4.supports_top_k);

    let pref_msg = catalog.find("prefer-messages-over-chat").unwrap();
    assert_eq!(pref_msg.api, OpenCodeGoApi::Messages);
    assert_eq!(pref_msg.reasoning_field, OpenCodeGoReasoningField::None);

    let chat_fallback = catalog.find("fallback-order-chat-wins").unwrap();
    assert_eq!(chat_fallback.api, OpenCodeGoApi::ChatCompletions);

    let resp_fallback = catalog.find("fallback-order-responses-wins").unwrap();
    assert_eq!(resp_fallback.api, OpenCodeGoApi::Responses);

    let non_obj = catalog.find("non-object-recommended-falls-back").unwrap();
    assert_eq!(non_obj.api, OpenCodeGoApi::Responses);
}

#[test]
fn live_catalog_parses_cache_write_costs_and_explicit_cache_signals() {
    let body = br#"{
      "data": [
        {
          "id": "scalar-write",
          "type": "chat",
          "api": { "messages": {} },
          "cost": { "text": { "input": { "price": 0.1, "cache": { "read": 0.01, "write": 0.125 } }, "output": { "price": 0.5 } } }
        },
        {
          "id": "tiered-write",
          "type": "chat",
          "api": { "messages": {} },
          "cost": { "text": { "input": { "price": 1.5, "cache": { "read": 0.075, "write": { "5m": 1.875, "1h": 3.75 } } }, "output": { "price": 4.5 } } }
        },
        {
          "id": "explicit-bool-only",
          "type": "chat",
          "capabilities": { "cache": { "explicit": true } },
          "api": { "messages": {} }
        },
        {
          "id": "explicit-object-only",
          "type": "chat",
          "api": { "messages": { "capabilities": { "cache": { "explicit": {} } } } }
        },
        {
          "id": "null-write-empty-explicit",
          "type": "chat",
          "capabilities": { "cache": { "explicit": [] } },
          "api": { "messages": {} },
          "cost": { "text": { "input": { "price": 0.3, "cache": { "read": 0.06, "write": null } }, "output": { "price": 1.2 } } }
        },
        {
          "id": "negative-write",
          "type": "chat",
          "api": { "messages": {} },
          "cost": { "text": { "input": { "price": 0.3, "cache": { "write": -0.5 } }, "output": { "price": 1.2 } } }
        }
      ]
    }"#;

    let catalog = OpenCodeGoCatalog::from_models_json(body).unwrap();

    let scalar = catalog.find("scalar-write").unwrap();
    assert_eq!(scalar.cache_write_per_m, Some(0.125));
    assert!(scalar.supports_explicit_cache);

    let tiered = catalog.find("tiered-write").unwrap();
    assert_eq!(tiered.cache_write_per_m, Some(1.875));
    assert!(tiered.supports_explicit_cache);

    let exp_bool = catalog.find("explicit-bool-only").unwrap();
    assert_eq!(exp_bool.cache_write_per_m, None);
    assert!(exp_bool.supports_explicit_cache);

    let exp_obj = catalog.find("explicit-object-only").unwrap();
    assert!(exp_obj.supports_explicit_cache);

    let null_write = catalog.find("null-write-empty-explicit").unwrap();
    assert_eq!(null_write.cache_write_per_m, None);
    assert!(!null_write.supports_explicit_cache);

    let neg = catalog.find("negative-write").unwrap();
    assert_eq!(neg.cache_write_per_m, None);
    assert!(!neg.supports_explicit_cache);
}

#[test]
fn curated_messages_models_seed_matches_live_catalog_capabilities() {
    let live_body = br#"{
      "data": [
        {
          "id": "claude-haiku-5-5",
          "name": "Claude Haiku 5.5",
          "canonical_id": "anthropic/claude-haiku-5-5",
          "type": "chat",
          "modalities": { "input": ["text", "image/png", "application/pdf"] },
          "capabilities": {
            "temperature": false,
            "top_p": false,
            "top_k": false,
            "reasoning": {
              "supported": true,
              "toggle": true,
              "effort": ["low", "medium", "high", "xhigh", "max"]
            }
          },
          "limit": { "context": 1000000, "output": 128000 },
          "cost": { "text": { "input": { "price": 0.1, "cache": { "read": 0.01, "write": 0.125 } }, "output": { "price": 0.5 } } },
          "api": { "messages": { "capabilities": { "tools": { "choice": ["auto", "none", "required", "tool"] } } } },
          "recommended_api": "messages"
        },
        {
          "id": "qwen4-max",
          "name": "Qwen4 Max",
          "canonical_id": "alibaba/qwen4-max",
          "type": "chat",
          "modalities": { "input": ["text", "image/png"] },
          "capabilities": {
            "temperature": true,
            "top_p": true,
            "top_k": true,
            "cache": { "explicit": ["5m", "1h"] },
            "reasoning": {
              "supported": true,
              "toggle": true,
              "effort": ["low", "high", "xhigh"],
              "budget": { "max": 262144 }
            }
          },
          "limit": { "context": 1000000, "output": 262144 },
          "cost": { "text": { "input": { "price": 1.5, "cache": { "read": 0.075, "write": { "5m": 1.875 } } }, "output": { "price": 4.5 } } },
          "api": { "messages": { "capabilities": { "tools": { "choice": ["auto", "none", "tool"] } } } },
          "recommended_api": "messages"
        },
        {
          "id": "qwen3.8-max",
          "name": "Qwen3.8 Max",
          "canonical_id": "alibaba/qwen3.8-max",
          "type": "chat",
          "modalities": { "input": ["text", "image/png"] },
          "capabilities": {
            "temperature": true,
            "top_p": true,
            "top_k": true,
            "reasoning": {
              "supported": true,
              "toggle": true,
              "effort": ["low", "medium", "xhigh"],
              "budget": { "max": 262144 }
            }
          },
          "limit": { "context": 1000000, "output": 131072 },
          "cost": { "text": { "input": { "price": 2.0, "cache": { "read": 0.25, "write": 2.5 } }, "output": { "price": 6.0 } } },
          "api": { "messages": { "capabilities": { "tools": { "choice": ["auto", "none", "tool"] } } } }
        },
        {
          "id": "qwen3.8-flash",
          "name": "Qwen3.8 Flash",
          "canonical_id": "alibaba/qwen3.8-flash",
          "type": "chat",
          "modalities": { "input": ["text", "image/png"] },
          "capabilities": {
            "temperature": true,
            "top_p": true,
            "top_k": true,
            "reasoning": {
              "supported": true,
              "toggle": true,
              "effort": ["low", "medium", "xhigh"],
              "budget": {}
            }
          },
          "limit": { "context": 1000000, "output": 131072 },
          "cost": { "text": { "input": { "price": 0.15, "cache": { "read": 0.016, "write": 0.2 } }, "output": { "price": 0.47 } } },
          "api": { "messages": { "capabilities": { "tools": { "choice": ["auto", "none", "tool"] } } } }
        },
        {
          "id": "qwen3.7-plus",
          "name": "Qwen3.7 Plus",
          "canonical_id": "alibaba/qwen3.7-plus",
          "type": "chat",
          "modalities": { "input": ["text", "image/png"] },
          "capabilities": {
            "temperature": true,
            "top_p": true,
            "top_k": true,
            "reasoning": {
              "supported": true,
              "toggle": true,
              "budget": { "max": 262144 }
            }
          },
          "limit": { "context": 1000000, "output": 65536 },
          "cost": { "text": { "input": { "price": 0.4, "cache": { "read": 0.04, "write": 0.5 } }, "output": { "price": 1.6 } } },
          "api": { "messages": { "capabilities": { "tools": { "choice": ["auto", "none", "tool"] } } } }
        },
        {
          "id": "minimax-m3",
          "name": "MiniMax-M3",
          "canonical_id": "minimax/minimax-m3",
          "type": "chat",
          "modalities": { "input": ["text", "image/png"] },
          "capabilities": {
            "temperature": true,
            "top_p": true,
            "top_k": false,
            "reasoning": {
              "supported": true,
              "toggle": true
            }
          },
          "limit": { "context": 1000000, "output": 131072 },
          "cost": { "text": { "input": { "price": 0.3, "cache": { "read": 0.06, "write": null } }, "output": { "price": 1.2 } } },
          "api": { "messages": { "capabilities": { "tools": { "choice": ["auto"] } } } }
        }
      ]
    }"#;

    let seed = OpenCodeGoCatalog::seed();
    let live = OpenCodeGoCatalog::from_models_json(live_body).unwrap();

    // Popularity order puts claude-haiku-5-5 and qwen4-max ahead of mid-tier models.
    let live_ids: Vec<&str> = live.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        live_ids,
        [
            "claude-haiku-5-5",
            "qwen4-max",
            "qwen3.8-max",
            "qwen3.8-flash",
            "qwen3.7-plus",
            "minimax-m3",
        ]
    );

    for id in live_ids {
        let s = seed.find(id).unwrap_or_else(|| panic!("missing seed {id}"));
        let l = live.find(id).unwrap_or_else(|| panic!("missing live {id}"));
        assert_eq!(s.api, OpenCodeGoApi::Messages, "{id} api");
        assert_eq!(s.api, l.api, "{id} api parity");
        assert_eq!(s.display_name, l.display_name, "{id} display_name");
        assert_eq!(s.publisher, l.publisher, "{id} publisher");
        assert_eq!(s.context_window, l.context_window, "{id} context_window");
        assert_eq!(
            s.max_output_tokens, l.max_output_tokens,
            "{id} max_output_tokens"
        );
        assert_eq!(s.supports_vision, l.supports_vision, "{id} supports_vision");
        assert_eq!(s.supports_pdf, l.supports_pdf, "{id} supports_pdf");
        assert_eq!(s.reasoning_field, l.reasoning_field, "{id} reasoning_field");
        assert_eq!(
            s.reasoning_supported, l.reasoning_supported,
            "{id} reasoning_supported"
        );
        assert_eq!(
            s.reasoning_toggle, l.reasoning_toggle,
            "{id} reasoning_toggle"
        );
        assert_eq!(
            s.reasoning_budget_supported, l.reasoning_budget_supported,
            "{id} reasoning_budget_supported"
        );
        assert_eq!(
            s.reasoning_budget_max, l.reasoning_budget_max,
            "{id} reasoning_budget_max"
        );
        assert_eq!(
            s.supports_temperature, l.supports_temperature,
            "{id} supports_temperature"
        );
        assert_eq!(s.supports_top_p, l.supports_top_p, "{id} supports_top_p");
        assert_eq!(s.supports_top_k, l.supports_top_k, "{id} supports_top_k");
        assert_eq!(
            s.supports_explicit_cache, l.supports_explicit_cache,
            "{id} supports_explicit_cache"
        );
        assert_eq!(s.efforts, l.efforts, "{id} efforts");
        assert_eq!(s.default_effort, l.default_effort, "{id} default_effort");
        assert_eq!(s.tool_choices, l.tool_choices, "{id} tool_choices");
    }

    let _guard = LiveCatalogGuard::acquire();
    assert_eq!(
        opencode_go_default_effort("claude-haiku-5-5"),
        Some("medium")
    );
    assert_eq!(opencode_go_default_effort("qwen4-max"), Some("high"));
    assert_eq!(opencode_go_default_effort("qwen3.8-max"), Some("medium"));
}

#[test]
fn messages_reasoning_toggle_exposes_off_and_on_picker_efforts_only_on_messages() {
    let _guard = LiveCatalogGuard::acquire();
    // Seed OpenCode Go models across all thinking profiles.
    assert_eq!(opencode_go_picker_efforts("hy4"), vec!["off", "high"]);
    assert_eq!(opencode_go_default_effort("hy4"), Some("high"));
    assert_eq!(opencode_go_picker_efforts("hy4-flash"), vec!["off", "high"]);
    assert_eq!(opencode_go_default_effort("hy4-flash"), Some("high"));
    assert_eq!(
        opencode_go_picker_efforts("gpt-6-luna"),
        vec!["off", "low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(opencode_go_default_effort("gpt-6-luna"), Some("medium"));
    assert_eq!(
        opencode_go_picker_efforts("gpt-5.6-luna"),
        vec!["off", "low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(opencode_go_default_effort("gpt-5.6-luna"), Some("medium"));
    assert_eq!(
        opencode_go_picker_efforts("claude-haiku-5-5"),
        vec!["off", "low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(
        opencode_go_default_effort("claude-haiku-5-5"),
        Some("medium")
    );
    assert_eq!(
        opencode_go_picker_efforts("qwen4-max"),
        vec!["off", "low", "high", "xhigh"]
    );
    assert_eq!(opencode_go_default_effort("qwen4-max"), Some("high"));
    assert_eq!(
        opencode_go_picker_efforts("qwen3.8-max"),
        vec!["off", "low", "medium", "xhigh"]
    );
    assert_eq!(opencode_go_default_effort("qwen3.8-max"), Some("medium"));
    assert_eq!(
        opencode_go_picker_efforts("qwen3.8-flash"),
        vec!["off", "low", "medium", "xhigh"]
    );
    assert_eq!(opencode_go_default_effort("qwen3.8-flash"), Some("medium"));
    assert_eq!(opencode_go_picker_efforts("minimax-m3"), vec!["off", "on"]);
    assert_eq!(opencode_go_default_effort("minimax-m3"), Some("on"));
    assert_eq!(
        opencode_go_picker_efforts("qwen3.7-plus"),
        vec!["off", "on"]
    );
    assert_eq!(opencode_go_default_effort("qwen3.7-plus"), Some("on"));

    assert_eq!(
        split_opencode_go_effort_suffix("minimax-m3-on"),
        ("minimax-m3", Some("on"))
    );
    assert_eq!(
        split_opencode_go_effort_suffix("minimax-m3-off"),
        ("minimax-m3", Some("off"))
    );
    assert_eq!(
        split_opencode_go_effort_suffix("qwen3.7-plus-on"),
        ("qwen3.7-plus", Some("on"))
    );
    assert_eq!(
        split_opencode_go_effort_suffix("qwen3.7-plus-off"),
        ("qwen3.7-plus", Some("off"))
    );
    assert_eq!(
        split_opencode_go_effort_suffix("claude-haiku-5-5-off"),
        ("claude-haiku-5-5", Some("off"))
    );
    assert_eq!(
        split_opencode_go_effort_suffix("hy4-on"),
        ("hy4-on", None),
        "on suffix only splits for toggle-only models"
    );

    // Non-Messages chat-completions models with `toggle: true` must NOT synthesize off/on
    // without an explicit `"none"` in `capabilities.reasoning.effort`.
    let live = OpenCodeGoCatalog::from_models_json(
        br#"{"object":"list","data":[
          {"id":"longcat-2.5","type":"chat",
           "capabilities":{"reasoning":{"supported":true,"toggle":true}},
           "api":{"chat-completions":{}}},
          {"id":"deepseek-v4.1-flash-fast","type":"chat",
           "capabilities":{"reasoning":{"supported":true,"toggle":true,"effort":["low","high","max"]}},
           "api":{"chat-completions":{}}}
        ]}"#,
    )
    .unwrap();
    assert!(live.picker_efforts("longcat-2.5").is_empty());
    assert_eq!(
        live.picker_efforts("deepseek-v4.1-flash-fast"),
        vec!["low", "high", "max"]
    );
}
