use std::collections::HashMap;

use companion_core::{
    CanonicalModelRef, FALLBACK_OLLAMA_CONTEXT_WINDOW, FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS,
    LocalOllamaModelInfo, ProviderId, RoutingEffort, compute_compaction_window,
    encode_routing_slug, ollama_local_picker_display_name,
};
use serde_json::{Map, Value, json};

use super::catalog::apply_compaction_window_override;
use super::icons::{model_icon_details_json, ollama_icon_family};
use super::slots::ThinkingVariant;

fn ollama_local_supported_mime_types(supports_vision: bool) -> Value {
    if supports_vision {
        json!({
            "text/plain": true,
            "image/png": true,
            "image/jpeg": true,
            "image/webp": true
        })
    } else {
        json!({ "text/plain": true })
    }
}

fn cap_local_output_tokens(max_tokens: u64) -> u64 {
    FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS.min((max_tokens / 2).max(1))
}

/// Canonical `models{}` / `groupedModels{}` base key (`companion/olocal--<escaped>`) so `/` and
/// `:` in local or Hugging Face model tags never collide with upstream keys or split submenus.
pub(super) fn ollama_local_base_id(model_id: &str) -> String {
    let base_slug = encode_routing_slug(
        &CanonicalModelRef {
            provider: ProviderId::OllamaLocal,
            upstream_model: model_id.to_string(),
        },
        None,
    );
    format!("companion/{base_slug}")
}

/// Resolves an icon family for a local Ollama tag (inspecting the final path segment for
/// Hugging Face / namespaced models such as `hf.co/bartowski/Qwen3-32B-GGUF:Q4_K_M`).
fn ollama_local_icon_family(
    model_id: &str,
    meta: Option<&LocalOllamaModelInfo>,
) -> super::icons::ModelIconFamily {
    let leaf = model_id.rsplit('/').next().unwrap_or(model_id);
    let from_name = ollama_icon_family(leaf);
    if from_name != super::icons::ModelIconFamily::Ollama {
        return from_name;
    }
    if let Some(family) = meta.and_then(|m| m.family.as_deref()) {
        return ollama_icon_family(family);
    }
    from_name
}

pub(super) fn build_injected_ollama_local_details(
    model_id: &str,
    enum_name: &str,
    variant: Option<&ThinkingVariant>,
    local_metadata: &HashMap<String, LocalOllamaModelInfo>,
    num_ctx_override: Option<u64>,
) -> Value {
    let meta = local_metadata.get(model_id);
    let max_tokens = num_ctx_override
        .or_else(|| meta.and_then(|m| m.context_window).filter(|&v| v > 0))
        .unwrap_or(FALLBACK_OLLAMA_CONTEXT_WINDOW);
    let max_output_tokens = cap_local_output_tokens(max_tokens);
    let compaction_window = compute_compaction_window(max_tokens, max_output_tokens);
    let supports_images = meta.is_some_and(|m| m.supports_vision);
    let supports_thinking = variant.map_or_else(
        || meta.is_some_and(|m| m.supports_thinking),
        |v| v.supports_thinking,
    );

    let display_base = ollama_local_picker_display_name(model_id);
    let display_name = match variant {
        Some(v) => format!("{display_base} ({})", v.label_effort),
        None => display_base,
    };
    let effort = variant.and_then(|v| RoutingEffort::parse_wire(v.suffix));
    let url_slug = encode_routing_slug(
        &CanonicalModelRef {
            provider: ProviderId::OllamaLocal,
            upstream_model: model_id.to_string(),
        },
        effort,
    );

    let mut details_map = Map::new();
    details_map.insert("model".to_string(), json!(enum_name));
    details_map.insert("displayName".to_string(), json!(display_name));
    details_map.insert(
        "modelUrl".to_string(),
        json!(format!("gemini-api://{url_slug}")),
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
        ollama_local_supported_mime_types(supports_images),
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
        model_icon_details_json(ollama_local_icon_family(model_id, meta)),
    );
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    apply_compaction_window_override(&mut details_map, None, compaction_window);
    Value::Object(details_map)
}
