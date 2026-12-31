use std::collections::HashMap;

use companion_core::{
    CanonicalModelRef, CustomEndpointConfig, DEFAULT_CODEX_COMPACTION_WINDOW,
    DEFAULT_GEMINI_CONTEXT_WINDOW, DEFAULT_GEMINI_MAX_OUTPUT_TOKENS, FALLBACK_CODEX_CONTEXT_WINDOW,
    FALLBACK_CODEX_MAX_OUTPUT_TOKENS, FALLBACK_OLLAMA_CONTEXT_WINDOW,
    FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS, LocalOllamaModelInfo, OllamaThinkingSupport,
    OpenRouterModelPriceRecord, ProviderId, RoutingEffort, compute_compaction_window,
    encode_routing_slug, find_curated_codex_model, find_curated_ollama_model,
    find_opencode_go_model, is_supported_gemini_model, ollama_local_picker_display_name,
    ollama_picker_display_name, opencode_go_display_name, opencode_go_model_limits,
    opencode_go_upstream_model, openrouter_display_name, openrouter_to_proxy_slug,
    split_opencode_go_effort_suffix,
};
use serde_json::{Map, Value, json};

use super::custom_openai_meta::{
    build_injected_custom_openai_details, custom_openai_base_id, custom_openai_picker_display_name,
};
use super::icons::{
    ModelIconFamily, model_icon_details_json, ollama_icon_family, opencode_go_icon_family,
    sanitize_upstream_icon_details,
};
use super::ollama_local_meta::{build_injected_ollama_local_details, ollama_local_base_id};
use super::openrouter_meta::build_injected_openrouter_variant_details;
use super::slots::{
    ThinkingVariant, assign_custom_openai_placeholder_enums,
    assign_deterministic_placeholder_enums, assign_gemini_helium_placeholder_enums,
    assign_ollama_local_placeholder_enums, assign_ollama_off_placeholder_enums,
    assign_opencode_go_placeholder_enums, assign_openrouter_placeholder_enums,
    available_placeholder_slots, collect_used_model_enums, custom_openai_variants_for_model,
    ollama_default_thinking_suffix, ollama_local_default_thinking_suffix,
    ollama_local_variants_for_model, ollama_variants_for_model, opencode_go_variants_for_model,
    openrouter_default_thinking_suffix, openrouter_variants_for_model,
    select_all_provider_models_for_available_slots, select_custom_openai_models,
    select_ollama_local_models, select_opencode_go_models, select_openrouter_models,
    variants_for_model,
};

const GEMINI_BACKEND_LABEL: &str = "AI Studio";
const CODEX_BACKEND_LABEL: &str = "Codex";
const CHECKPOINTER_EXPERIMENT_KEY: &str = "CASCADE_USE_EXPERIMENT_CHECKPOINTER";
const CHECKPOINTER_VARIANT_PREFIX: &str = "CASCADE_USE_EXPERIMENT_CHECKPOINTER/";
const CONTEXT_WINDOW_VARIANT_PREFIX: &str = "CASCADE_USE_EXPERIMENT_CHECKPOINTER/context-window_";

fn should_override_checkpointer_key(key: &str) -> bool {
    key == CHECKPOINTER_EXPERIMENT_KEY
        || (key.starts_with(CHECKPOINTER_VARIANT_PREFIX)
            && !key.starts_with(CONTEXT_WINDOW_VARIANT_PREFIX))
}

fn parse_json_u64(val: &Value) -> Option<u64> {
    val.as_u64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn override_checkpointer_value(existing: Option<&Value>, compaction_window: u64) -> Value {
    if let Some(raw) = existing
        .and_then(|v| v.get("stringValue"))
        .and_then(Value::as_str)
        && let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(raw)
    {
        // Remove both snake_case and camelCase spellings before inserting so protojson
        // never rejects the payload with a duplicate-field error.
        obj.remove("max_token_limit");
        obj.remove("maxTokenLimit");
        obj.insert("maxTokenLimit".to_string(), json!(compaction_window));
        for key in ["token_threshold", "tokenThreshold"] {
            if let Some(v) = obj.get_mut(key)
                && parse_json_u64(v).is_some_and(|n| n > compaction_window)
            {
                *v = json!(compaction_window);
            }
        }
        return json!({ "stringValue": Value::Object(obj).to_string() });
    }
    json!({ "stringValue": json!({ "maxTokenLimit": compaction_window }).to_string() })
}

pub(super) fn apply_compaction_window_override(
    details_map: &mut Map<String, Value>,
    shared_experiments: Option<&Map<String, Value>>,
    compaction_window: u64,
) {
    if compaction_window == 0 {
        return;
    }

    let mut targets: std::collections::BTreeMap<String, Option<Value>> =
        std::collections::BTreeMap::new();
    targets.insert(CHECKPOINTER_EXPERIMENT_KEY.to_string(), None);

    if let Some(shared) = shared_experiments
        && let Some(ids) = details_map
            .get("modelExperimentIds")
            .and_then(Value::as_array)
    {
        for id in ids.iter().filter_map(Value::as_str) {
            if let Some(exps) = shared
                .get(id)
                .and_then(|entry| entry.get("experiments"))
                .and_then(Value::as_object)
            {
                for (key, value) in exps {
                    if should_override_checkpointer_key(key) {
                        targets.insert(key.clone(), Some(value.clone()));
                    }
                }
            }
        }
    }

    if let Some(exps) = details_map
        .get("modelExperiments")
        .and_then(|m| m.get("experiments"))
        .and_then(Value::as_object)
    {
        for (key, value) in exps {
            if should_override_checkpointer_key(key) {
                targets.insert(key.clone(), Some(value.clone()));
            }
        }
    }

    let model_exps = details_map
        .entry("modelExperiments".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !model_exps.is_object() {
        *model_exps = Value::Object(Map::new());
    }
    if let Some(model_exps_obj) = model_exps.as_object_mut() {
        let exps = model_exps_obj
            .entry("experiments".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !exps.is_object() {
            *exps = Value::Object(Map::new());
        }
        if let Some(exps_obj) = exps.as_object_mut() {
            for (key, existing) in &targets {
                exps_obj.insert(
                    key.clone(),
                    override_checkpointer_value(existing.as_ref(), compaction_window),
                );
            }
        }
    }

    if let Some(ignored) = details_map
        .get_mut("ignoreExperimentNames")
        .and_then(Value::as_array_mut)
    {
        ignored.retain(|entry| {
            entry
                .as_str()
                .is_none_or(|name| !targets.contains_key(name))
        });
    }
}

pub fn pretty_model_name(model_id: &str) -> String {
    model_id
        .split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) if first.is_ascii_alphabetic() => {
                    let mut word = String::with_capacity(part.len());
                    word.push(first.to_ascii_uppercase());
                    word.push_str(chars.as_str());
                    word
                }
                _ => part.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn codex_supported_mime_types() -> Value {
    json!({
        "text/plain": true,
        "image/png": true,
        "image/jpeg": true,
        "image/webp": true
    })
}

fn pretty_codex_model_name(model_id: &str) -> String {
    if let Some(curated) = find_curated_codex_model(model_id) {
        return curated.display_name.to_string();
    }
    model_id
        .split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.eq_ignore_ascii_case("gpt") {
                "GPT".to_string()
            } else {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) if first.is_ascii_alphabetic() => {
                        let mut word = String::with_capacity(part.len());
                        word.push(first.to_ascii_uppercase());
                        word.push_str(chars.as_str());
                        word
                    }
                    _ => part.to_string(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn canonical_model_url(
    provider: ProviderId,
    upstream_model: &str,
    effort: Option<RoutingEffort>,
) -> String {
    let slug = encode_routing_slug(&CanonicalModelRef::new(provider, upstream_model), effort);
    format!("gemini-api://{slug}")
}

fn build_injected_codex_variant_details(
    raw_id: &str,
    variant: &ThinkingVariant,
    enum_name: &str,
    display_name: &str,
    codex_compaction_window: Option<u64>,
) -> Value {
    let curated = find_curated_codex_model(raw_id);
    let max_tokens = curated.map_or(FALLBACK_CODEX_CONTEXT_WINDOW, |m| m.context_window);
    let max_output_tokens =
        curated.map_or(FALLBACK_CODEX_MAX_OUTPUT_TOKENS, |m| m.max_output_tokens);
    let model_max_compaction = curated.map_or_else(
        || compute_compaction_window(max_tokens, max_output_tokens),
        |m| m.compaction_window,
    );
    let compaction_window = codex_compaction_window
        .unwrap_or(DEFAULT_CODEX_COMPACTION_WINDOW)
        .min(model_max_compaction);

    // Explicit Codex metadata: NEVER copy Gemini upstream templates or `modelExperimentIds`.
    // Enable `supportsThoughtCirculation: true` so Antigravity circulates Codex's namespaced
    // encrypted reasoning `thoughtSignature` (`agyc:codex:v1:...`) back across multi-turn chats.
    let mut details_map = Map::new();
    details_map.insert("model".to_string(), json!(enum_name));
    details_map.insert("displayName".to_string(), json!(display_name));
    details_map.insert(
        "modelUrl".to_string(),
        json!(canonical_model_url(
            ProviderId::OpenAiCodex,
            raw_id,
            RoutingEffort::parse_wire(variant.suffix)
        )),
    );
    details_map.insert("maxTokens".to_string(), json!(max_tokens));
    details_map.insert("maxOutputTokens".to_string(), json!(max_output_tokens));
    details_map.insert(
        "supportsThinking".to_string(),
        json!(variant.supports_thinking),
    );
    if let Some(level) = variant.thinking_level {
        details_map.insert("thinkingLevel".to_string(), json!(level));
    }
    details_map.insert("supportsThoughtCirculation".to_string(), json!(true));
    details_map.insert("supportsImages".to_string(), json!(true));
    details_map.insert("supportsVideo".to_string(), json!(false));
    details_map.insert("supportsPdf".to_string(), json!(false));
    details_map.insert(
        "supportedMimeTypes".to_string(),
        codex_supported_mime_types(),
    );
    details_map.insert(
        "apiProvider".to_string(),
        json!("API_PROVIDER_GOOGLE_GEMINI"),
    );
    details_map.insert("modelProvider".to_string(), json!("MODEL_PROVIDER_GOOGLE"));
    details_map.insert(
        "toolFormatterType".to_string(),
        json!("TOOL_FORMATTER_TYPE_NONE"),
    );
    details_map.insert(
        "iconDetails".to_string(),
        model_icon_details_json(ModelIconFamily::OpenAi),
    );
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    apply_compaction_window_override(&mut details_map, None, compaction_window);
    Value::Object(details_map)
}

fn ollama_supported_mime_types(supports_vision: bool) -> Value {
    if supports_vision {
        json!({
            "text/plain": true,
            "image/png": true,
            "image/jpeg": true,
            "image/webp": true
        })
    } else {
        json!({
            "text/plain": true
        })
    }
}

fn pretty_ollama_model_name(model_id: &str) -> String {
    if let Some(curated) = find_curated_ollama_model(model_id) {
        return curated.display_name.to_string();
    }
    model_id
        .split(['-', ':'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.eq_ignore_ascii_case("gpt") {
                "GPT".to_string()
            } else {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) if first.is_ascii_alphabetic() => {
                        let mut word = String::with_capacity(part.len());
                        word.push(first.to_ascii_uppercase());
                        word.push_str(chars.as_str());
                        word
                    }
                    _ => part.to_string(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_injected_ollama_variant_details(
    raw_id: &str,
    enum_name: &str,
    variant: Option<&ThinkingVariant>,
) -> Value {
    let curated = find_curated_ollama_model(raw_id);
    let max_tokens = curated.map_or(FALLBACK_OLLAMA_CONTEXT_WINDOW, |m| m.context_window);
    let max_output_tokens =
        curated.map_or(FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS, |m| m.max_output_tokens);
    let compaction_window = curated.map_or_else(
        || compute_compaction_window(max_tokens, max_output_tokens),
        |m| m.compaction_window,
    );
    let supports_thinking = variant.map_or_else(
        || curated.is_some_and(|m| m.thinking != OllamaThinkingSupport::None),
        |v| v.supports_thinking,
    );
    let supports_images = curated.is_some_and(|m| m.supports_vision);
    let display_base = ollama_picker_display_name(&pretty_ollama_model_name(raw_id));
    let display_name = match variant {
        Some(v) => format!("{display_base} ({})", v.label_effort),
        None => display_base,
    };

    let mut details_map = Map::new();
    details_map.insert("model".to_string(), json!(enum_name));
    details_map.insert("displayName".to_string(), json!(display_name));
    details_map.insert(
        "modelUrl".to_string(),
        json!(canonical_model_url(
            ProviderId::Ollama,
            raw_id,
            variant.and_then(|v| RoutingEffort::parse_wire(v.suffix))
        )),
    );
    details_map.insert("maxTokens".to_string(), json!(max_tokens));
    details_map.insert("maxOutputTokens".to_string(), json!(max_output_tokens));
    details_map.insert("supportsThinking".to_string(), json!(supports_thinking));
    if let Some(level) = variant.and_then(|v| v.thinking_level) {
        details_map.insert("thinkingLevel".to_string(), json!(level));
    }
    if supports_thinking {
        details_map.insert("supportsThoughtCirculation".to_string(), json!(true));
    }
    details_map.insert("supportsImages".to_string(), json!(supports_images));
    details_map.insert("supportsVideo".to_string(), json!(false));
    details_map.insert("supportsPdf".to_string(), json!(false));
    details_map.insert(
        "supportedMimeTypes".to_string(),
        ollama_supported_mime_types(supports_images),
    );
    details_map.insert(
        "apiProvider".to_string(),
        json!("API_PROVIDER_GOOGLE_GEMINI"),
    );
    details_map.insert("modelProvider".to_string(), json!("MODEL_PROVIDER_GOOGLE"));
    details_map.insert(
        "toolFormatterType".to_string(),
        json!("TOOL_FORMATTER_TYPE_NONE"),
    );
    details_map.insert(
        "iconDetails".to_string(),
        model_icon_details_json(ollama_icon_family(raw_id)),
    );
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    apply_compaction_window_override(&mut details_map, None, compaction_window);
    Value::Object(details_map)
}

fn opencode_go_supported_mime_types(supports_vision: bool, supports_pdf: bool) -> Value {
    let mut mimes = Map::new();
    mimes.insert("text/plain".to_string(), json!(true));
    if supports_vision {
        mimes.insert("image/png".to_string(), json!(true));
        mimes.insert("image/jpeg".to_string(), json!(true));
        mimes.insert("image/webp".to_string(), json!(true));
    }
    if supports_pdf {
        mimes.insert("application/pdf".to_string(), json!(true));
    }
    Value::Object(mimes)
}

fn opencode_go_picker_display_base(picker_id: &str) -> String {
    let upstream = opencode_go_upstream_model(picker_id).unwrap_or(picker_id);
    let (base_upstream, _) = split_opencode_go_effort_suffix(upstream);
    format!(
        "{} ({})",
        opencode_go_display_name(base_upstream),
        companion_core::OPENCODE_GO_BACKEND_LABEL
    )
}

fn build_injected_opencode_go_details(
    picker_id: &str,
    enum_name: &str,
    variant: Option<&ThinkingVariant>,
) -> Value {
    let upstream = opencode_go_upstream_model(picker_id).unwrap_or(picker_id);
    let (base_upstream, explicit_effort) = split_opencode_go_effort_suffix(upstream);
    let model_info = find_opencode_go_model(base_upstream);
    let supports_thinking = variant.map_or_else(
        || model_info.as_ref().is_some_and(|m| m.reasoning_supported),
        |v| v.supports_thinking,
    );
    let supports_pdf = model_info.as_ref().is_some_and(|m| m.supports_pdf);
    let (max_tokens, max_output_tokens, compaction_window, supports_images) =
        opencode_go_model_limits(base_upstream);
    let display_base = opencode_go_picker_display_base(picker_id);
    let display_name = match variant {
        Some(v) => format!("{display_base} ({})", v.label_effort),
        None => display_base,
    };
    let effort = variant
        .and_then(|v| RoutingEffort::parse_wire(v.suffix))
        .or_else(|| explicit_effort.and_then(RoutingEffort::parse_wire));
    let mut details_map = Map::new();
    details_map.insert("model".to_string(), json!(enum_name));
    details_map.insert("displayName".to_string(), json!(display_name));
    details_map.insert(
        "modelUrl".to_string(),
        json!(canonical_model_url(
            ProviderId::OpenCodeGo,
            base_upstream,
            effort
        )),
    );
    details_map.insert("maxTokens".to_string(), json!(max_tokens));
    details_map.insert("maxOutputTokens".to_string(), json!(max_output_tokens));
    details_map.insert("supportsThinking".to_string(), json!(supports_thinking));
    if let Some(level) = variant.and_then(|v| v.thinking_level) {
        details_map.insert("thinkingLevel".to_string(), json!(level));
    }
    if supports_thinking {
        details_map.insert("supportsThoughtCirculation".to_string(), json!(true));
    }
    details_map.insert("supportsImages".to_string(), json!(supports_images));
    details_map.insert("supportsVideo".to_string(), json!(false));
    details_map.insert("supportsPdf".to_string(), json!(supports_pdf));
    details_map.insert(
        "supportedMimeTypes".to_string(),
        opencode_go_supported_mime_types(supports_images, supports_pdf),
    );
    details_map.insert(
        "apiProvider".to_string(),
        json!("API_PROVIDER_GOOGLE_GEMINI"),
    );
    details_map.insert("modelProvider".to_string(), json!("MODEL_PROVIDER_GOOGLE"));
    details_map.insert(
        "toolFormatterType".to_string(),
        json!("TOOL_FORMATTER_TYPE_NONE"),
    );
    details_map.insert(
        "iconDetails".to_string(),
        model_icon_details_json(opencode_go_icon_family(base_upstream)),
    );
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    apply_compaction_window_override(&mut details_map, None, compaction_window);
    Value::Object(details_map)
}

fn gemini_supported_mime_types() -> Value {
    json!({
        "text/plain": true,
        "image/png": true,
        "image/jpeg": true,
        "image/webp": true,
        "image/heic": true,
        "image/heif": true,
        "application/pdf": true,
        "video/mp4": true
    })
}

fn find_upstream_model_template<'a>(
    models: &'a Map<String, Value>,
    raw_id: &str,
    suffix: &str,
) -> Option<&'a Map<String, Value>> {
    // 1. Exact effort variant match (e.g. "gemini-4-neon-high").
    let exact_variant = format!("{raw_id}-{suffix}");
    if let Some(obj) = models.get(&exact_variant).and_then(Value::as_object) {
        return Some(obj);
    }
    // 2. Exact base model match (e.g. "gemini-4-neon").
    if let Some(obj) = models.get(raw_id).and_then(Value::as_object) {
        return Some(obj);
    }
    // 3. Another effort variant of the same base model (prefer high -> medium -> low).
    for fallback_suffix in ["high", "medium", "low", "xhigh"] {
        let candidate = format!("{raw_id}-{fallback_suffix}");
        if let Some(obj) = models.get(&candidate).and_then(Value::as_object) {
            return Some(obj);
        }
    }
    let prefix = format!("{raw_id}-");
    let mut same_family: Vec<&String> = models
        .keys()
        .filter(|k| !k.starts_with("companion/") && k.starts_with(&prefix))
        .collect();
    same_family.sort();
    for key in same_family {
        if let Some(obj) = models.get(key).and_then(Value::as_object) {
            return Some(obj);
        }
    }
    // 4. Fallback to any upstream supported Gemini 3.8+ / 4+ / 5+ model carrying experiment/compaction
    // metadata so newly discovered Gemini models still inherit the native checkpointer config.
    let mut gemini_candidates: Vec<&String> = models
        .keys()
        .filter(|k| !k.starts_with("companion/") && is_supported_gemini_model(k))
        .collect();
    gemini_candidates.sort();
    for key in &gemini_candidates {
        if let Some(obj) = models.get(*key).and_then(Value::as_object)
            && (obj.contains_key("modelExperimentIds") || obj.contains_key("modelExperiments"))
        {
            return Some(obj);
        }
    }
    for key in gemini_candidates {
        if let Some(obj) = models.get(key).and_then(Value::as_object) {
            return Some(obj);
        }
    }
    None
}

fn build_injected_variant_details(
    upstream_models_snapshot: &Map<String, Value>,
    upstream_shared_experiments: Option<&Map<String, Value>>,
    raw_id: &str,
    variant: &ThinkingVariant,
    enum_name: &str,
    display_name: &str,
) -> Value {
    // Inherit upstream model metadata (modelExperimentIds / modelExperiments /
    // ignoreExperimentNames / tokenizerType / supportsCumulativeContext /
    // supportsThoughtCirculation / maxTokens / maxOutputTokens), then override
    // the checkpointer `maxTokenLimit` with the model's derived compaction window.
    let mut details_map =
        find_upstream_model_template(upstream_models_snapshot, raw_id, variant.suffix)
            .cloned()
            .unwrap_or_default();

    for strip_key in [
        "vertexModelId",
        "tagTitle",
        "tagDescription",
        "disabled",
        "recommended",
        "deprecated",
        "isInternal",
    ] {
        details_map.remove(strip_key);
    }

    let max_tokens = match details_map
        .get("maxTokens")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
    {
        Some(v) => v,
        None => {
            details_map.insert(
                "maxTokens".to_string(),
                json!(DEFAULT_GEMINI_CONTEXT_WINDOW),
            );
            DEFAULT_GEMINI_CONTEXT_WINDOW
        }
    };
    // AI Studio `:streamGenerateContent` supports 65,536 output tokens per streaming
    // request; cap higher upstream long-decode values (e.g., 262,144) so Antigravity
    // does not reserve unused output headroom and shrink the compaction window.
    let max_output_tokens = details_map
        .get("maxOutputTokens")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .map_or(DEFAULT_GEMINI_MAX_OUTPUT_TOKENS, |v| {
            v.min(DEFAULT_GEMINI_MAX_OUTPUT_TOKENS)
        });
    details_map.insert("maxOutputTokens".to_string(), json!(max_output_tokens));
    if !details_map.contains_key("supportedMimeTypes") {
        details_map.insert(
            "supportedMimeTypes".to_string(),
            gemini_supported_mime_types(),
        );
    }

    details_map.insert("model".to_string(), json!(enum_name));
    details_map.insert("displayName".to_string(), json!(display_name));
    details_map.insert(
        "modelUrl".to_string(),
        json!(canonical_model_url(
            ProviderId::Gemini,
            raw_id,
            RoutingEffort::parse_wire(variant.suffix)
        )),
    );
    details_map.insert(
        "supportsThinking".to_string(),
        json!(variant.supports_thinking),
    );
    if let Some(level) = variant.thinking_level {
        details_map.insert("thinkingLevel".to_string(), json!(level));
    }
    details_map.insert("supportsThoughtCirculation".to_string(), json!(true));
    details_map.insert("supportsImages".to_string(), json!(true));
    details_map.insert("supportsVideo".to_string(), json!(true));
    details_map.insert("supportsPdf".to_string(), json!(true));
    details_map.insert(
        "apiProvider".to_string(),
        json!("API_PROVIDER_GOOGLE_GEMINI"),
    );
    details_map.insert("modelProvider".to_string(), json!("MODEL_PROVIDER_GOOGLE"));
    details_map.insert(
        "toolFormatterType".to_string(),
        json!("TOOL_FORMATTER_TYPE_NONE"),
    );
    let icon_details = sanitize_upstream_icon_details(details_map.get("iconDetails"))
        .unwrap_or_else(|| model_icon_details_json(ModelIconFamily::Gemini));
    details_map.insert("iconDetails".to_string(), icon_details);
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    let compaction_window = compute_compaction_window(max_tokens, max_output_tokens);
    apply_compaction_window_override(
        &mut details_map,
        upstream_shared_experiments,
        compaction_window,
    );
    Value::Object(details_map)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct UpstreamEffort {
    rank: u8,
    suffix: &'static str,
    display_name: &'static str,
}

/// Parses Antigravity's legacy trailing effort parenthetical:
/// `/^(.*?)\s*\((low|medium|high|xhigh|max)(?:\s+thinking)?\)\s*$/i`.
fn parse_upstream_effort_label(label: &str) -> Option<(&str, UpstreamEffort)> {
    let trimmed = label.trim_end();
    let without_close = trimmed.strip_suffix(')')?;
    let (prefix, inner) = without_close.rsplit_once('(')?;
    let base = prefix.trim();
    if base.is_empty() {
        return None;
    }

    let mut token = inner.trim();
    if token.len() > "thinking".len()
        && token[token.len() - "thinking".len()..].eq_ignore_ascii_case("thinking")
    {
        let before = &token[..token.len() - "thinking".len()];
        if before.chars().last().is_some_and(char::is_whitespace) {
            token = before.trim_end();
        }
    }

    let effort = match token.to_ascii_lowercase().as_str() {
        "low" => UpstreamEffort {
            rank: 0,
            suffix: "low",
            display_name: "Low",
        },
        "medium" => UpstreamEffort {
            rank: 1,
            suffix: "medium",
            display_name: "Medium",
        },
        "high" => UpstreamEffort {
            rank: 2,
            suffix: "high",
            display_name: "High",
        },
        "xhigh" => UpstreamEffort {
            rank: 3,
            suffix: "xhigh",
            display_name: "Extra",
        },
        "max" => UpstreamEffort {
            rank: 4,
            suffix: "max",
            display_name: "Max",
        },
        _ => return None,
    };

    Some((base, effort))
}

/// Synthesizes `groupedModels` for upstream built-in multi-variant families when
/// upstream omitted `groupedModels` (for example, prod/enterprise `cloudcode-pa`
/// responses prior to server-side `groupedModels` rollout).
///
/// Fails closed (returns `None`) if any multi-variant upstream label family has
/// a model ID that does not decompose cleanly as `<baseId>-<effort>`, so
/// Antigravity's legacy label parser is never disabled at the expense of
/// flattening built-in models.
fn synthesize_upstream_grouped_models(
    upstream_models: &Map<String, Value>,
) -> Option<Map<String, Value>> {
    use std::collections::{BTreeMap, BTreeSet};

    // Group parsed upstream variants by their display base label (mirroring
    // Antigravity's client-side label parser).
    let mut by_label: BTreeMap<String, Vec<(&str, UpstreamEffort)>> = BTreeMap::new();
    for (model_id, details) in upstream_models {
        if model_id.starts_with("companion/") {
            continue;
        }
        let Some(display_name) = details.get("displayName").and_then(Value::as_str) else {
            continue;
        };
        let Some((base_label, effort)) = parse_upstream_effort_label(display_name) else {
            continue;
        };
        by_label
            .entry(base_label.to_string())
            .or_default()
            .push((model_id.as_str(), effort));
    }

    let mut synthesized = Map::new();
    for (base_label, entries) in by_label {
        let distinct_efforts: BTreeSet<UpstreamEffort> =
            entries.iter().map(|(_, effort)| *effort).collect();
        if distinct_efforts.len() < 2 {
            // Single-variant upstream models render as plain rows in both
            // legacy and server-grouped modes.
            continue;
        }

        let mut by_base_id: BTreeMap<String, BTreeSet<UpstreamEffort>> = BTreeMap::new();
        for (model_id, effort) in entries {
            let suffix_with_dash = format!("-{}", effort.suffix);
            let base_id = model_id.strip_suffix(&suffix_with_dash)?;
            if base_id.is_empty() {
                return None;
            }
            by_base_id
                .entry(base_id.to_string())
                .or_default()
                .insert(effort);
        }

        // Every `<baseId>` derived from a multi-variant label family must have
        // at least 2 distinct efforts so no built-in variant is orphaned.
        if by_base_id.values().any(|efforts| efforts.len() < 2) {
            return None;
        }

        for (base_id, efforts) in by_base_id {
            let level_entries: Vec<Value> = efforts
                .into_iter()
                .map(|effort| {
                    json!({
                        "thinkingSuffix": effort.suffix,
                        "thinkingDisplayName": effort.display_name
                    })
                })
                .collect();
            synthesized.insert(
                base_id,
                json!({
                    "displayName": base_label,
                    "supportedThinkingLevels": level_entries
                }),
            );
        }
    }

    Some(synthesized)
}

fn append_injected_model_ids_to_sorts(
    root_obj: &mut Map<String, Value>,
    injected_model_ids: Vec<String>,
) {
    let sorts = root_obj
        .entry("agentModelSorts".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !sorts.is_array() {
        *sorts = Value::Array(Vec::new());
    }
    if let Some(sorts_arr) = sorts.as_array_mut() {
        if sorts_arr.is_empty() {
            sorts_arr.push(json!({
                "displayName": "Recommended",
                "groups": [{
                    "displayName": "Models",
                    "modelIds": injected_model_ids
                }]
            }));
        } else {
            // Antigravity UI reads Recommended sort's groups[0] exclusively.
            let target_idx = sorts_arr
                .iter()
                .position(|s| {
                    s.get("displayName")
                        .and_then(Value::as_str)
                        .is_some_and(|name| name.eq_ignore_ascii_case("recommended"))
                })
                .unwrap_or(0);

            if let Some(target_sort) = sorts_arr[target_idx].as_object_mut() {
                let groups = target_sort
                    .entry("groups".to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if !groups.is_array() {
                    *groups = Value::Array(Vec::new());
                }
                if let Some(groups_arr) = groups.as_array_mut() {
                    if groups_arr.is_empty() {
                        groups_arr.push(json!({
                            "displayName": "Models",
                            "modelIds": injected_model_ids
                        }));
                    } else if let Some(first_group) = groups_arr[0].as_object_mut() {
                        let model_ids = first_group
                            .entry("modelIds".to_string())
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if !model_ids.is_array() {
                            *model_ids = Value::Array(Vec::new());
                        }
                        if let Some(ids_arr) = model_ids.as_array_mut() {
                            for id in injected_model_ids {
                                ids_arr.push(Value::String(id));
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Merge proxy-backed Gemini 3/4 models into an upstream Cloud Code
/// `FetchAvailableModelsResponse` JSON payload while preserving every original
/// Google AI Pro / Workspace model, sort order, and `groupedModels` entry intact.
///
/// Key Antigravity App UI contracts satisfied here:
/// 1. `useModelGroups` renders only `Recommended` sort's `groups[0]`, so injected
///    proxy model IDs are appended directly to the end of `groups[0].modelIds`
///    immediately after all original models.
/// 2. `parseLabelSlug` collapses variants into the native secondary "Thinking effort"
///    flyout when `displayName` ends with `(Low|Medium|High|XHigh|Max)`. Using
///    `"<Model> (AI Studio) (<Effort>)"` gives base label `"<Model> (AI Studio)"` with a
///    working Low / Medium / High / Extra submenu (and likewise `(<Backend>)` for other
///    providers such as `(Codex)`).
/// 3. Each injected variant sets `modelUrl: "gemini-api://<routing_slug>"` so Antigravity's
///    `RoutingClient` routes only backend-labeled proxy models (e.g. `(AI Studio)`, `(Codex)`)
///    to `GOOGLE_GEMINI_BASE_URL` (`http://127.0.0.1:<port>`) while original Google models
///    route untouched.
pub fn merge_available_models(
    upstream_body: &[u8],
    proxy_models: &[String],
    default_model: &str,
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_multi_provider(upstream_body, proxy_models, default_model, &[], "")
}

/// Merge proxy-backed Gemini and/or OpenAI Codex models into an upstream Cloud Code
/// `FetchAvailableModelsResponse` JSON payload with collision-free placeholder slots
/// (`M334..=M350` Gemini, `M1000..=M1003` Gemini Helium, `M351..=M364` Codex).
pub fn merge_available_models_multi_provider(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_all_providers(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        &[],
        "",
    )
}

/// Merge proxy-backed Gemini, OpenAI Codex, and/or Ollama Cloud models into an upstream Cloud Code
/// `FetchAvailableModelsResponse` JSON payload with collision-free placeholder slots
/// (`M334..=M350` Gemini, `M1000..=M1003` Gemini Helium, `M351..=M364` Codex, `M365..=M395` curated
/// Ollama / `M396..=M399` dynamic Ollama, `M1100..=M1103` curated Ollama `Levels` Off).
pub fn merge_available_models_all_providers(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_with_openrouter(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        ollama_models,
        ollama_default_model,
        &[],
    )
}

/// Merge proxy-backed Gemini, OpenAI Codex, Ollama Cloud, and/or OpenRouter models into an
/// upstream Cloud Code `FetchAvailableModelsResponse` JSON payload with collision-free
/// placeholder slots (`M334..=M399` Gemini/Codex/Ollama, `M1000..=M1003` Gemini Helium, disjoint
/// `M700..=M799` OpenRouter).
#[allow(clippy::too_many_arguments)]
pub fn merge_available_models_with_openrouter(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    openrouter_models: &[String],
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_with_openrouter_and_metadata(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        ollama_models,
        ollama_default_model,
        openrouter_models,
        &HashMap::new(),
    )
}

/// Merge proxy-backed Gemini, OpenAI Codex, Ollama Cloud, and/or OpenRouter models into an
/// upstream Cloud Code `FetchAvailableModelsResponse` JSON payload, hydrating dynamic
/// non-curated OpenRouter models from cached `/api/v1/models` metadata when available.
#[allow(clippy::too_many_arguments)]
pub fn merge_available_models_with_openrouter_and_metadata(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    openrouter_models: &[String],
    openrouter_metadata: &HashMap<String, OpenRouterModelPriceRecord>,
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_with_opencode_go_and_metadata(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        ollama_models,
        ollama_default_model,
        openrouter_models,
        openrouter_metadata,
        &[],
    )
}

/// Merge every companion provider into an upstream `FetchAvailableModelsResponse`: Gemini, Codex
/// and Ollama in `M334..=M399`, Gemini Helium in `M1000..=M1003`, OpenRouter in `M700..=M799`, and
/// OpenCode Go (`ocgo-*` picker IDs) in `M800..=M899`.
#[allow(clippy::too_many_arguments)]
pub fn merge_available_models_with_opencode_go(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    openrouter_models: &[String],
    opencode_go_models: &[String],
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_with_opencode_go_and_metadata(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        ollama_models,
        ollama_default_model,
        openrouter_models,
        &HashMap::new(),
        opencode_go_models,
    )
}

/// Merge every companion provider into an upstream `FetchAvailableModelsResponse`, hydrating
/// dynamic non-curated OpenRouter models from cached `/api/v1/models` metadata when available.
#[allow(clippy::too_many_arguments)]
pub fn merge_available_models_with_opencode_go_and_metadata(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    openrouter_models: &[String],
    openrouter_metadata: &HashMap<String, OpenRouterModelPriceRecord>,
    opencode_go_models: &[String],
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_with_ollama_local(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        ollama_models,
        ollama_default_model,
        openrouter_models,
        openrouter_metadata,
        opencode_go_models,
        &[],
        &HashMap::new(),
        None,
    )
}

/// Merge every companion provider — including Gemini Helium in disjoint `M1000..=M1003` and Local
/// Ollama in disjoint `M900..=M999` — into an upstream `FetchAvailableModelsResponse`.
#[allow(clippy::too_many_arguments)]
pub fn merge_available_models_with_ollama_local(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    openrouter_models: &[String],
    openrouter_metadata: &HashMap<String, OpenRouterModelPriceRecord>,
    opencode_go_models: &[String],
    ollama_local_models: &[String],
    ollama_local_metadata: &HashMap<String, LocalOllamaModelInfo>,
    ollama_local_num_ctx: Option<u64>,
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_with_codex_compaction(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        ollama_models,
        ollama_default_model,
        openrouter_models,
        openrouter_metadata,
        opencode_go_models,
        ollama_local_models,
        ollama_local_metadata,
        ollama_local_num_ctx,
        None,
    )
}

/// Merge every companion provider into an upstream `FetchAvailableModelsResponse`, applying an
/// optional Codex compaction window ceiling (`codex_compaction_window`).
#[allow(clippy::too_many_arguments)]
pub fn merge_available_models_with_codex_compaction(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    openrouter_models: &[String],
    openrouter_metadata: &HashMap<String, OpenRouterModelPriceRecord>,
    opencode_go_models: &[String],
    ollama_local_models: &[String],
    ollama_local_metadata: &HashMap<String, LocalOllamaModelInfo>,
    ollama_local_num_ctx: Option<u64>,
    codex_compaction_window: Option<u64>,
) -> Result<Vec<u8>, serde_json::Error> {
    merge_available_models_with_custom_endpoints(
        upstream_body,
        gemini_models,
        gemini_default_model,
        codex_models,
        codex_default_model,
        ollama_models,
        ollama_default_model,
        openrouter_models,
        openrouter_metadata,
        opencode_go_models,
        ollama_local_models,
        ollama_local_metadata,
        ollama_local_num_ctx,
        codex_compaction_window,
        &[],
    )
}

/// Merge every companion provider — including Custom OpenAI-compatible endpoints in disjoint
/// `M1200..=M1299` — into an upstream `FetchAvailableModelsResponse`.
#[allow(clippy::too_many_arguments)]
pub fn merge_available_models_with_custom_endpoints(
    upstream_body: &[u8],
    gemini_models: &[String],
    gemini_default_model: &str,
    codex_models: &[String],
    codex_default_model: &str,
    ollama_models: &[String],
    ollama_default_model: &str,
    openrouter_models: &[String],
    openrouter_metadata: &HashMap<String, OpenRouterModelPriceRecord>,
    opencode_go_models: &[String],
    ollama_local_models: &[String],
    ollama_local_metadata: &HashMap<String, LocalOllamaModelInfo>,
    ollama_local_num_ctx: Option<u64>,
    codex_compaction_window: Option<u64>,
    custom_endpoints: &[CustomEndpointConfig],
) -> Result<Vec<u8>, serde_json::Error> {
    let mut root: Value = serde_json::from_slice(upstream_body)?;
    let Some(root_obj) = root.as_object_mut() else {
        return serde_json::to_vec(&root);
    };

    if !root_obj.get("models").is_some_and(Value::is_object) {
        root_obj.insert("models".to_string(), Value::Object(Map::new()));
    }
    // Preserve upstream `groupedModels` verbatim when present. When upstream
    // omits it (e.g., prod/enterprise `cloudcode-pa` before server rollout),
    // synthesize complete upstream built-in entries alongside `injected_groups`
    // so Antigravity can switch to server-grouped submenus (including `Off`/`On`
    // and `defaultThinkingSuffix`) without flattening any built-in model.
    let upstream_has_grouped_models = root_obj
        .get("groupedModels")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());

    let used_enums = root_obj
        .get("models")
        .and_then(Value::as_object)
        .map(collect_used_model_enums)
        .unwrap_or_default();
    let available_slots = available_placeholder_slots(&used_enums);
    let (selected_gemini, selected_codex, selected_ollama) =
        select_all_provider_models_for_available_slots(
            gemini_models,
            gemini_default_model,
            codex_models,
            codex_default_model,
            ollama_models,
            ollama_default_model,
            available_slots,
        );
    let selected_openrouter = select_openrouter_models(openrouter_models);
    let selected_opencode_go = select_opencode_go_models(opencode_go_models);
    let selected_ollama_local = select_ollama_local_models(ollama_local_models);
    let selected_custom = select_custom_openai_models(custom_endpoints);

    if selected_gemini.is_empty()
        && selected_codex.is_empty()
        && selected_ollama.is_empty()
        && selected_openrouter.is_empty()
        && selected_opencode_go.is_empty()
        && selected_ollama_local.is_empty()
        && selected_custom.is_empty()
    {
        return serde_json::to_vec(&root);
    }

    let mut all_selected =
        Vec::with_capacity(selected_gemini.len() + selected_codex.len() + selected_ollama.len());
    all_selected.extend(selected_gemini.iter().cloned());
    all_selected.extend(selected_codex.iter().cloned());
    all_selected.extend(selected_ollama.iter().cloned());
    let slot_map = if all_selected.is_empty() {
        std::collections::HashMap::new()
    } else {
        assign_deterministic_placeholder_enums(&all_selected, &used_enums)
    };
    let mut slot_map = slot_map;
    slot_map.extend(assign_gemini_helium_placeholder_enums(
        &selected_gemini,
        &used_enums,
    ));
    slot_map.extend(assign_ollama_off_placeholder_enums(
        &selected_ollama,
        &used_enums,
    ));
    let openrouter_slot_map = if selected_openrouter.is_empty() {
        std::collections::HashMap::new()
    } else {
        assign_openrouter_placeholder_enums(&selected_openrouter, &used_enums)
    };
    let opencode_go_slot_map = if selected_opencode_go.is_empty() {
        std::collections::HashMap::new()
    } else {
        assign_opencode_go_placeholder_enums(&selected_opencode_go, &used_enums)
    };
    let ollama_local_slot_map = if selected_ollama_local.is_empty() {
        std::collections::HashMap::new()
    } else {
        assign_ollama_local_placeholder_enums(
            &selected_ollama_local,
            ollama_local_metadata,
            &used_enums,
        )
    };
    let custom_slot_map = if selected_custom.is_empty() {
        std::collections::HashMap::new()
    } else {
        assign_custom_openai_placeholder_enums(&selected_custom, &used_enums)
    };

    let mut injected_model_ids: Vec<String> = Vec::new();
    let mut injected_details: Vec<(String, Value)> = Vec::new();
    let mut injected_groups: Vec<(String, Value)> = Vec::new();

    let upstream_models_snapshot = root_obj
        .get("models")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let upstream_shared_experiments = root_obj
        .get("sharedModelExperiments")
        .and_then(Value::as_object)
        .cloned();

    for raw_id in &selected_gemini {
        let variants = variants_for_model(raw_id);
        let base_id = format!("companion/{raw_id}");
        let display_base = format!("{} ({GEMINI_BACKEND_LABEL})", pretty_model_name(raw_id));
        let mut level_entries = Vec::with_capacity(variants.len());

        for variant in variants {
            let variant_key = format!("{raw_id}-{}", variant.suffix);
            let Some(enum_name) = slot_map.get(&variant_key) else {
                continue;
            };

            let variant_id = format!("{base_id}-{}", variant.suffix);
            let display_name = format!("{display_base} ({})", variant.label_effort);
            let details = build_injected_variant_details(
                &upstream_models_snapshot,
                upstream_shared_experiments.as_ref(),
                raw_id,
                variant,
                enum_name,
                &display_name,
            );

            injected_model_ids.push(variant_id.clone());
            injected_details.push((variant_id, details));
            level_entries.push(json!({
                "thinkingSuffix": variant.suffix,
                "thinkingDisplayName": variant.grouped_display_name
            }));
        }

        if !level_entries.is_empty() {
            injected_groups.push((
                base_id,
                json!({
                    "displayName": display_base,
                    "supportedThinkingLevels": level_entries
                }),
            ));
        }
    }

    for raw_id in &selected_codex {
        let variants = variants_for_model(raw_id);
        let base_id = format!("companion/{raw_id}");
        let display_base = format!(
            "{} ({CODEX_BACKEND_LABEL})",
            pretty_codex_model_name(raw_id)
        );
        let mut level_entries = Vec::with_capacity(variants.len());

        for variant in variants {
            let variant_key = format!("{raw_id}-{}", variant.suffix);
            let Some(enum_name) = slot_map.get(&variant_key) else {
                continue;
            };

            let variant_id = format!("{base_id}-{}", variant.suffix);
            let display_name = format!("{display_base} ({})", variant.label_effort);
            let details = build_injected_codex_variant_details(
                raw_id,
                variant,
                enum_name,
                &display_name,
                codex_compaction_window,
            );

            injected_model_ids.push(variant_id.clone());
            injected_details.push((variant_id, details));
            level_entries.push(json!({
                "thinkingSuffix": variant.suffix,
                "thinkingDisplayName": variant.grouped_display_name
            }));
        }

        if !level_entries.is_empty() {
            injected_groups.push((
                base_id,
                json!({
                    "displayName": display_base,
                    "supportedThinkingLevels": level_entries
                }),
            ));
        }
    }

    for raw_id in &selected_ollama {
        let variants = ollama_variants_for_model(raw_id);
        let base_id = format!("companion/{raw_id}");
        if variants.is_empty() {
            let Some(enum_name) = slot_map.get(raw_id) else {
                continue;
            };
            let details = build_injected_ollama_variant_details(raw_id, enum_name, None);
            injected_model_ids.push(base_id.clone());
            injected_details.push((base_id, details));
            continue;
        }

        let display_base = ollama_picker_display_name(&pretty_ollama_model_name(raw_id));
        let mut level_entries = Vec::with_capacity(variants.len());

        for variant in variants {
            let variant_key = format!("{raw_id}-{}", variant.suffix);
            let Some(enum_name) = slot_map.get(&variant_key) else {
                continue;
            };

            let variant_id = format!("{base_id}-{}", variant.suffix);
            let details = build_injected_ollama_variant_details(raw_id, enum_name, Some(variant));

            injected_model_ids.push(variant_id.clone());
            injected_details.push((variant_id, details));
            level_entries.push(json!({
                "thinkingSuffix": variant.suffix,
                "thinkingDisplayName": variant.grouped_display_name
            }));
        }

        if !level_entries.is_empty() {
            let mut group_obj = Map::new();
            group_obj.insert("displayName".to_string(), json!(display_base));
            group_obj.insert(
                "supportedThinkingLevels".to_string(),
                Value::Array(level_entries),
            );
            if let Some(default_suffix) = ollama_default_thinking_suffix(raw_id) {
                group_obj.insert("defaultThinkingSuffix".to_string(), json!(default_suffix));
            }
            injected_groups.push((base_id, Value::Object(group_obj)));
        }
    }

    for canonical_id in &selected_openrouter {
        let base_slug = openrouter_to_proxy_slug(canonical_id, None);
        let base_id = format!("companion/{base_slug}");
        let variants = openrouter_variants_for_model(canonical_id);
        if variants.is_empty() {
            let Some(enum_name) = openrouter_slot_map.get(canonical_id) else {
                continue;
            };
            let details = build_injected_openrouter_variant_details(
                canonical_id,
                enum_name,
                None,
                openrouter_metadata,
            );
            injected_model_ids.push(base_id.clone());
            injected_details.push((base_id, details));
            continue;
        }

        let display_base = openrouter_display_name(canonical_id);
        let mut level_entries = Vec::with_capacity(variants.len());

        for variant in variants {
            let slot_key = format!("{canonical_id}-{}", variant.suffix);
            let Some(enum_name) = openrouter_slot_map.get(&slot_key) else {
                break;
            };

            // Antigravity `groupedModels` resolves variants via `<base_id>-<thinkingSuffix>`,
            // while `modelUrl` carries the bijective `~e<effort>` slug for proxy routing.
            let variant_id = format!("{base_id}-{}", variant.suffix);
            let details = build_injected_openrouter_variant_details(
                canonical_id,
                enum_name,
                Some(variant),
                openrouter_metadata,
            );

            injected_model_ids.push(variant_id.clone());
            injected_details.push((variant_id, details));
            level_entries.push(json!({
                "thinkingSuffix": variant.suffix,
                "thinkingDisplayName": variant.grouped_display_name
            }));
        }

        if !level_entries.is_empty() {
            let mut group_obj = Map::new();
            group_obj.insert("displayName".to_string(), json!(display_base));
            if let Some(default_suffix) = openrouter_default_thinking_suffix(canonical_id)
                && level_entries.iter().any(|entry| {
                    entry.get("thinkingSuffix").and_then(Value::as_str) == Some(default_suffix)
                })
            {
                group_obj.insert("defaultThinkingSuffix".to_string(), json!(default_suffix));
            }
            group_obj.insert(
                "supportedThinkingLevels".to_string(),
                Value::Array(level_entries),
            );
            injected_groups.push((base_id, Value::Object(group_obj)));
        }
    }

    for picker_id in &selected_opencode_go {
        let base_id = format!("companion/{picker_id}");
        let variants = opencode_go_variants_for_model(picker_id);
        if variants.is_empty() {
            let Some(enum_name) = opencode_go_slot_map.get(picker_id) else {
                continue;
            };
            let details = build_injected_opencode_go_details(picker_id, enum_name, None);
            injected_model_ids.push(base_id.clone());
            injected_details.push((base_id, details));
            continue;
        }

        let mut level_entries = Vec::with_capacity(variants.len());
        for variant in variants {
            let slot_key = format!("{picker_id}-{}", variant.suffix);
            let Some(enum_name) = opencode_go_slot_map.get(&slot_key) else {
                break;
            };
            let variant_id = format!("{base_id}-{}", variant.suffix);
            let details = build_injected_opencode_go_details(picker_id, enum_name, Some(variant));
            injected_model_ids.push(variant_id.clone());
            injected_details.push((variant_id, details));
            level_entries.push(json!({
                "thinkingSuffix": variant.suffix,
                "thinkingDisplayName": variant.grouped_display_name
            }));
        }
        if !level_entries.is_empty() {
            let mut group_obj = Map::new();
            group_obj.insert(
                "displayName".to_string(),
                json!(opencode_go_picker_display_base(picker_id)),
            );
            if let Some(default_suffix) = opencode_go_upstream_model(picker_id)
                .and_then(companion_core::opencode_go_default_effort)
                && level_entries.iter().any(|e| {
                    e.get("thinkingSuffix").and_then(Value::as_str) == Some(default_suffix)
                })
            {
                group_obj.insert("defaultThinkingSuffix".to_string(), json!(default_suffix));
            }
            group_obj.insert(
                "supportedThinkingLevels".to_string(),
                Value::Array(level_entries),
            );
            injected_groups.push((base_id, Value::Object(group_obj)));
        }
    }

    for model_id in &selected_ollama_local {
        let base_id = ollama_local_base_id(model_id);
        let meta = ollama_local_metadata.get(model_id);
        let variants = ollama_local_variants_for_model(meta);
        if variants.is_empty() {
            let Some(enum_name) = ollama_local_slot_map.get(model_id) else {
                continue;
            };
            let details = build_injected_ollama_local_details(
                model_id,
                enum_name,
                None,
                ollama_local_metadata,
                ollama_local_num_ctx,
            );
            injected_model_ids.push(base_id.clone());
            injected_details.push((base_id, details));
            continue;
        }

        let mut level_entries = Vec::with_capacity(variants.len());
        for variant in variants {
            let slot_key = format!("{model_id}-{}", variant.suffix);
            let Some(enum_name) = ollama_local_slot_map.get(&slot_key) else {
                break;
            };
            let variant_id = format!("{base_id}-{}", variant.suffix);
            let details = build_injected_ollama_local_details(
                model_id,
                enum_name,
                Some(variant),
                ollama_local_metadata,
                ollama_local_num_ctx,
            );
            injected_model_ids.push(variant_id.clone());
            injected_details.push((variant_id, details));
            level_entries.push(json!({
                "thinkingSuffix": variant.suffix,
                "thinkingDisplayName": variant.grouped_display_name
            }));
        }
        if !level_entries.is_empty() {
            let mut group_obj = Map::new();
            group_obj.insert(
                "displayName".to_string(),
                json!(ollama_local_picker_display_name(model_id)),
            );
            if let Some(default_suffix) = ollama_local_default_thinking_suffix(meta)
                && level_entries.iter().any(|e| {
                    e.get("thinkingSuffix").and_then(Value::as_str) == Some(default_suffix)
                })
            {
                group_obj.insert("defaultThinkingSuffix".to_string(), json!(default_suffix));
            }
            group_obj.insert(
                "supportedThinkingLevels".to_string(),
                Value::Array(level_entries),
            );
            injected_groups.push((base_id, Value::Object(group_obj)));
        }
    }

    for item in &selected_custom {
        let base_id = custom_openai_base_id(&item.endpoint.id, &item.model_id);
        let variants = custom_openai_variants_for_model(item.endpoint, &item.model_id);
        if variants.is_empty() {
            let Some(enum_name) = custom_slot_map.get(&item.slot_key) else {
                continue;
            };
            let details = build_injected_custom_openai_details(
                item.endpoint,
                &item.model_id,
                enum_name,
                None,
            );
            injected_model_ids.push(base_id.clone());
            injected_details.push((base_id, details));
            continue;
        }

        let mut level_entries = Vec::with_capacity(variants.len());
        for variant in &variants {
            let slot_key = format!("{}-{}", item.slot_key, variant.suffix);
            let Some(enum_name) = custom_slot_map.get(&slot_key) else {
                break;
            };
            let variant_id = format!("{base_id}-{}", variant.suffix);
            let details = build_injected_custom_openai_details(
                item.endpoint,
                &item.model_id,
                enum_name,
                Some(variant),
            );
            injected_model_ids.push(variant_id.clone());
            injected_details.push((variant_id, details));
            level_entries.push(json!({
                "thinkingSuffix": variant.suffix,
                "thinkingDisplayName": variant.grouped_display_name
            }));
        }
        if !level_entries.is_empty() {
            let mut group_obj = Map::new();
            group_obj.insert(
                "displayName".to_string(),
                json!(custom_openai_picker_display_name(
                    item.endpoint,
                    &item.model_id
                )),
            );
            if let Some(default_suffix) = item
                .endpoint
                .model_metadata
                .get(&item.model_id)
                .and_then(|meta| meta.default_effort)
                .map(companion_core::RoutingEffort::as_str)
                && level_entries.iter().any(|e| {
                    e.get("thinkingSuffix").and_then(Value::as_str) == Some(default_suffix)
                })
            {
                group_obj.insert("defaultThinkingSuffix".to_string(), json!(default_suffix));
            }
            group_obj.insert(
                "supportedThinkingLevels".to_string(),
                Value::Array(level_entries),
            );
            injected_groups.push((base_id, Value::Object(group_obj)));
        }
    }

    if injected_model_ids.is_empty() {
        return serde_json::to_vec(&root);
    }

    if let Some(models_obj) = root_obj.get_mut("models").and_then(Value::as_object_mut) {
        for (id, details) in injected_details {
            models_obj.insert(id, details);
        }
    }

    if upstream_has_grouped_models {
        if let Some(grouped_obj) = root_obj
            .get_mut("groupedModels")
            .and_then(Value::as_object_mut)
        {
            for (base_id, group_val) in injected_groups {
                grouped_obj.insert(base_id, group_val);
            }
        }
    } else if !injected_groups.is_empty()
        && let Some(mut synthesized) = synthesize_upstream_grouped_models(&upstream_models_snapshot)
    {
        for (base_id, group_val) in injected_groups {
            synthesized.insert(base_id, group_val);
        }
        root_obj.insert("groupedModels".to_string(), Value::Object(synthesized));
    }

    append_injected_model_ids_to_sorts(root_obj, injected_model_ids);

    serde_json::to_vec(&root)
}
