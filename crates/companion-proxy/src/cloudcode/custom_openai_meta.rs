use companion_core::{
    CanonicalModelRef, CustomEndpointConfig, CustomReasoningRequestFormat, RoutingEffort,
    compute_compaction_window, encode_routing_slug,
};
use serde_json::{Map, Value, json};

use super::catalog::apply_compaction_window_override;
use super::icons::{custom_openai_icon_family, model_icon_details_json};
use super::slots::ThinkingVariant;

pub(super) const FALLBACK_CUSTOM_OPENAI_CONTEXT_WINDOW: u64 = 128_000;
pub(super) const FALLBACK_CUSTOM_OPENAI_MAX_OUTPUT_TOKENS: u64 = 32_768;
pub(super) const MAX_INJECTED_CUSTOM_OUTPUT_TOKENS: u64 = 128_000;

fn custom_openai_supported_mime_types(supports_images: bool) -> Value {
    if supports_images {
        json!({
            "text/plain": true,
            "image/png": true,
            "image/jpeg": true,
            "image/webp": true,
            "image/gif": true
        })
    } else {
        json!({ "text/plain": true })
    }
}

/// Canonical `models{}` / `groupedModels{}` base key (`companion/custom--<endpoint_id>--<escaped>`)
/// so `/` and `:` in upstream model IDs never collide with upstream keys or split submenus.
pub(super) fn custom_openai_base_id(endpoint_id: &str, model_id: &str) -> String {
    let base_slug = encode_routing_slug(&CanonicalModelRef::custom(endpoint_id, model_id), None);
    format!("companion/{base_slug}")
}

pub(super) fn custom_openai_picker_display_name(
    endpoint: &CustomEndpointConfig,
    model_id: &str,
) -> String {
    let base_label = endpoint.resolve_model_display_name(model_id);
    format!("{base_label} ({})", endpoint.name.trim())
}

pub(super) fn build_injected_custom_openai_details(
    endpoint: &CustomEndpointConfig,
    model_id: &str,
    enum_name: &str,
    variant: Option<&ThinkingVariant>,
) -> Value {
    let meta = endpoint.model_metadata.get(model_id);
    let max_tokens = meta
        .and_then(|m| m.context_window)
        .filter(|&v| v > 0)
        .unwrap_or(FALLBACK_CUSTOM_OPENAI_CONTEXT_WINDOW);
    let raw_max_output = meta
        .and_then(|m| m.max_output_tokens)
        .filter(|&v| v > 0)
        .unwrap_or(FALLBACK_CUSTOM_OPENAI_MAX_OUTPUT_TOKENS);
    let max_output_tokens = raw_max_output
        .min(MAX_INJECTED_CUSTOM_OUTPUT_TOKENS)
        .min((max_tokens / 2).max(1));
    let compaction_window = compute_compaction_window(max_tokens, max_output_tokens);
    let caps = endpoint.effective_capabilities();
    let caps_supports_thinking = caps.reasoning_request_format
        != CustomReasoningRequestFormat::None
        || caps.reasoning_text_echo_field.is_some();
    let supports_thinking = variant.map_or(caps_supports_thinking, |v| v.supports_thinking);
    let supports_images = meta.and_then(|m| m.supports_images).unwrap_or(false);

    let display_base = custom_openai_picker_display_name(endpoint, model_id);
    let display_name = match variant {
        Some(v) => format!("{display_base} ({})", v.label_effort),
        None => display_base,
    };
    let effort = variant.and_then(|v| RoutingEffort::parse_wire(v.suffix));
    let url_slug = encode_routing_slug(&CanonicalModelRef::custom(&endpoint.id, model_id), effort);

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
        custom_openai_supported_mime_types(supports_images),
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
        model_icon_details_json(custom_openai_icon_family(model_id)),
    );
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    apply_compaction_window_override(&mut details_map, None, compaction_window);
    Value::Object(details_map)
}
