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
        opencode_go_picker_efforts("muse-spark-1.3-contributor"),
        vec!["low", "medium", "high", "xhigh"],
        "minimal has no Antigravity effort label"
    );
    assert!(
        opencode_go_picker_efforts("kimi-k3").is_empty(),
        "single effort"
    );
    assert!(
        opencode_go_picker_efforts("hy4").is_empty(),
        "none/high only"
    );
    assert!(opencode_go_picker_efforts("step-5").is_empty());
    assert!(opencode_go_picker_efforts("unknown-model").is_empty());

    assert_eq!(
        opencode_go_default_effort("deepseek-v4.1-flash"),
        Some("high")
    );
    assert_eq!(
        opencode_go_default_effort("muse-spark-1.3-contributor"),
        Some("medium")
    );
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
    assert_eq!(
        r("muse-spark-1.3-contributor", OpenCodeGoEffort::Max),
        Some("xhigh")
    );
    assert_eq!(
        r("muse-spark-1.3-contributor", OpenCodeGoEffort::Minimal),
        Some("minimal")
    );
    assert_eq!(r("hy4", OpenCodeGoEffort::Off), Some("none"));
    assert_eq!(r("deepseek-v4.1-flash", OpenCodeGoEffort::Off), None);
    assert_eq!(r("step-5", OpenCodeGoEffort::Max), None);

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
        split_opencode_go_effort_suffix("qwen4-max"),
        ("qwen4-max", None)
    );
    assert_eq!(
        split_opencode_go_effort_suffix("deepseek-v4.1-flash-medium"),
        ("deepseek-v4.1-flash-medium", None),
        "unsupported effort suffix stays part of the ID"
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
    assert!(flash.reasoning_content_field);
    assert!(!flash.responses_api);
    assert_eq!(flash.efforts, ["low", "high", "max"]);

    let grok = catalog.find("grok-4.7").unwrap();
    assert_eq!(grok.display_name, "Grok 4.7");
    assert!(grok.responses_api);
    assert!(!grok.supports_vision);
    assert!(!grok.reasoning_content_field);
    assert_eq!(
        grok.efforts,
        ["low", "medium", "high", "xhigh"],
        "ordered, unknown dropped"
    );
    assert_eq!(grok.default_effort, Some("high"));

    let plain = catalog.find("plain-chat").unwrap();
    assert_eq!(plain.display_name, "Plain Chat");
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
        reasoning_content_field: false,
        responses_api: false,
        efforts: vec!["low", "high", "max"],
        default_effort: None,
        featured: false,
        training: false,
        release_date: None,
        input_per_m: None,
        cached_per_m: None,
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
    let m = find_opencode_go_model("subq-savant-1.4-free").expect("curated");
    assert!(m.responses_api);
    assert!(m.supports_vision);
    assert_eq!(m.context_window, 4_194_304);
    assert_eq!(
        opencode_go_picker_efforts("subq-savant-1.4-free"),
        vec!["low", "high", "max"]
    );
    assert_eq!(
        opencode_go_default_effort("subq-savant-1.4-free"),
        Some("high")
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
        seed.find("muse-spark-1.3-contributor")
            .unwrap()
            .publisher
            .as_deref(),
        Some("Meta")
    );
}
