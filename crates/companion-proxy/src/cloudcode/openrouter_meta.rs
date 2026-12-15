use std::collections::HashMap;

use companion_core::{
    FALLBACK_OPENROUTER_CONTEXT_WINDOW, FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS,
    MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS, OpenRouterModelPriceRecord, compute_compaction_window,
    find_curated_openrouter_model, openrouter_display_name, openrouter_to_proxy_slug,
    resolve_openrouter_upstream_model,
};
use serde_json::{Map, Value, json};

use super::catalog::apply_compaction_window_override;
use super::icons::{model_icon_details_json, openrouter_icon_family};
use super::slots::{ThinkingVariant, openrouter_effort_for_suffix};

fn openrouter_supported_mime_types(supports_vision: bool) -> Value {
    if supports_vision {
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

/// Computes compaction-safe capped `maxOutputTokens` so models advertising huge raw output limits
/// (e.g., `~944k` or `128k` on a `131,072`-context model) cannot collapse Antigravity's compaction
/// window.
fn cap_injected_openrouter_output_tokens(raw_max_out: u64, max_tokens: u64) -> u64 {
    raw_max_out
        .min(MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS)
        .min((max_tokens / 2).max(1))
}

pub(super) fn build_injected_openrouter_variant_details(
    canonical_id: &str,
    enum_name: &str,
    variant: Option<&ThinkingVariant>,
    openrouter_metadata: &HashMap<String, OpenRouterModelPriceRecord>,
) -> Value {
    let (max_tokens, max_output_tokens, compaction_window, supports_images, supports_thinking) =
        if let Some(curated) = find_curated_openrouter_model(canonical_id) {
            let max_tokens = curated.context_window;
            let max_output_tokens =
                cap_injected_openrouter_output_tokens(curated.max_output_tokens, max_tokens);
            let compaction_window = if max_output_tokens == curated.max_output_tokens {
                curated.compaction_window
            } else {
                compute_compaction_window(max_tokens, max_output_tokens)
            };
            let supports_thinking =
                variant.map_or(curated.default_reasoning, |v| v.supports_thinking);
            (
                max_tokens,
                max_output_tokens,
                compaction_window,
                curated.supports_vision,
                supports_thinking,
            )
        } else if let Some(meta) =
            openrouter_metadata.get(resolve_openrouter_upstream_model(canonical_id).as_ref())
        {
            let max_tokens = meta
                .context_length
                .filter(|&v| v > 0)
                .unwrap_or(FALLBACK_OPENROUTER_CONTEXT_WINDOW);
            let raw_max_out = meta
                .max_output_tokens
                .filter(|&v| v > 0)
                .unwrap_or(FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS);
            let max_output_tokens = cap_injected_openrouter_output_tokens(raw_max_out, max_tokens);
            let compaction_window = compute_compaction_window(max_tokens, max_output_tokens);
            let supports_thinking =
                variant.map_or(meta.supports_reasoning, |v| v.supports_thinking);
            (
                max_tokens,
                max_output_tokens,
                compaction_window,
                meta.supports_vision,
                supports_thinking,
            )
        } else {
            let max_tokens = FALLBACK_OPENROUTER_CONTEXT_WINDOW;
            let max_output_tokens = cap_injected_openrouter_output_tokens(
                FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS,
                max_tokens,
            );
            let compaction_window = compute_compaction_window(max_tokens, max_output_tokens);
            let supports_thinking = variant.is_some_and(|v| v.supports_thinking);
            (
                max_tokens,
                max_output_tokens,
                compaction_window,
                false,
                supports_thinking,
            )
        };

    let display_base = openrouter_display_name(canonical_id);
    let display_name = match variant {
        Some(v) => format!("{display_base} ({})", v.label_effort),
        None => display_base,
    };
    let effort = variant.and_then(|v| openrouter_effort_for_suffix(v.suffix));
    let url_slug = openrouter_to_proxy_slug(canonical_id, effort);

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
        openrouter_supported_mime_types(supports_images),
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
        model_icon_details_json(openrouter_icon_family(canonical_id)),
    );
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    apply_compaction_window_override(&mut details_map, None, compaction_window);
    Value::Object(details_map)
}
