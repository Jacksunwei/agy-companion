use std::collections::HashSet;

use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use companion_core::{
    FALLBACK_OLLAMA_CONTEXT_WINDOW, FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS,
    FALLBACK_OPENROUTER_CONTEXT_WINDOW, FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS, HealthResponse,
    OllamaThinkingSupport, find_curated_ollama_model, find_curated_openrouter_model,
    is_ollama_model, normalize_ollama_config_model_id, normalize_openrouter_config_model_id,
    openrouter_display_name, openrouter_to_proxy_slug, validate_openrouter_config_model_id,
};
use companion_providers::{GeminiModelInfo, curated_gemini_models, filter_and_order_models};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;

use crate::ProxyState;

use super::json_error_response;
use super::middleware::validate_inbound_api_key;

#[derive(Debug, Default, Deserialize)]
pub(super) struct StatsQuery {
    #[serde(default)]
    pub(super) conversation_id: Option<String>,
}

pub(super) async fn health_handler(State(state): State<ProxyState>) -> Json<HealthResponse> {
    Json(
        HealthResponse::ok(state.health_version())
            .with_optional_role(state.role().map(str::to_string)),
    )
}

pub(super) async fn stats_handler(
    State(state): State<ProxyState>,
    Query(query): Query<StatsQuery>,
) -> impl IntoResponse {
    let active = state.active_provider().await;
    let proxy_rss_bytes = state.sample_rss_bytes().await;
    Json(state.stats().snapshot_for_session(
        query.conversation_id.as_deref(),
        active.cloudcode.mode_label(),
        active.cloudcode.resolved_upstream_url(),
        proxy_rss_bytes,
    ))
}

pub(super) async fn list_models_handler(
    State(state): State<ProxyState>,
    headers: HeaderMap,
) -> Response {
    let active = state.active_provider().await;
    let api_key_override = match validate_inbound_api_key(&headers, active.has_configured_api_key) {
        Ok(key) => key,
        Err(msg) => return json_error_response(StatusCode::BAD_REQUEST, msg),
    };

    let mut catalog = match active.provider.list_models(api_key_override).await {
        Ok(list) => {
            let ordered = filter_and_order_models(list.models, Some(&active.default_model));
            if ordered.models.is_empty() {
                curated_gemini_models(Some(&active.default_model))
            } else {
                ordered
            }
        }
        Err(err) => {
            tracing::debug!(
                error = %err,
                "upstream model discovery unavailable; serving curated Gemini 4/3 catalog"
            );
            curated_gemini_models(Some(&active.default_model))
        }
    };

    if active.ollama_authenticated && !active.ollama_enabled_models.is_empty() {
        let mut seen: HashSet<String> = catalog.models.iter().map(|m| m.name.clone()).collect();
        let mut ordered_ollama: Vec<String> =
            Vec::with_capacity(active.ollama_enabled_models.len());
        let norm_default = normalize_ollama_config_model_id(&active.ollama_default_model);
        if !norm_default.is_empty()
            && active
                .ollama_enabled_models
                .iter()
                .any(|m| normalize_ollama_config_model_id(m) == norm_default)
        {
            ordered_ollama.push(norm_default.into_owned());
        }
        for model in &active.ollama_enabled_models {
            let norm = normalize_ollama_config_model_id(model);
            if !norm.is_empty()
                && !ordered_ollama
                    .iter()
                    .any(|existing| existing == norm.as_ref())
            {
                ordered_ollama.push(norm.into_owned());
            }
        }
        for id in ordered_ollama {
            if !is_ollama_model(&id) {
                continue;
            }
            let name = format!("models/{id}");
            if !seen.insert(name.clone()) {
                continue;
            }
            let info = if let Some(curated) = find_curated_ollama_model(&id) {
                GeminiModelInfo {
                    name,
                    display_name: Some(curated.display_name.to_string()),
                    description: None,
                    input_token_limit: Some(curated.context_window),
                    output_token_limit: Some(curated.max_output_tokens),
                    supported_generation_methods: vec!["generateContent".to_string()],
                    thinking: Some(curated.thinking != OllamaThinkingSupport::None),
                }
            } else {
                GeminiModelInfo {
                    name,
                    display_name: Some(id.to_string()),
                    description: None,
                    input_token_limit: Some(FALLBACK_OLLAMA_CONTEXT_WINDOW),
                    output_token_limit: Some(FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS),
                    supported_generation_methods: vec!["generateContent".to_string()],
                    thinking: Some(false),
                }
            };
            catalog.models.push(info);
        }
    }

    if active.openrouter_authenticated && !active.openrouter_enabled_models.is_empty() {
        let mut seen: HashSet<String> = catalog.models.iter().map(|m| m.name.clone()).collect();
        for raw_id in &active.openrouter_enabled_models {
            let norm = normalize_openrouter_config_model_id(raw_id);
            if validate_openrouter_config_model_id(&norm).is_err() {
                continue;
            }
            let slug = openrouter_to_proxy_slug(&norm, None);
            let name = format!("models/{slug}");
            if !seen.insert(name.clone()) {
                continue;
            }
            let info = if let Some(curated) = find_curated_openrouter_model(&norm) {
                GeminiModelInfo {
                    name,
                    display_name: Some(curated.display_name.to_string()),
                    description: None,
                    input_token_limit: Some(curated.context_window),
                    output_token_limit: Some(curated.max_output_tokens),
                    supported_generation_methods: vec!["generateContent".to_string()],
                    thinking: Some(curated.default_reasoning),
                }
            } else {
                GeminiModelInfo {
                    name,
                    display_name: Some(openrouter_display_name(&norm)),
                    description: None,
                    input_token_limit: Some(FALLBACK_OPENROUTER_CONTEXT_WINDOW),
                    output_token_limit: Some(FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS),
                    supported_generation_methods: vec!["generateContent".to_string()],
                    thinking: Some(false),
                }
            };
            catalog.models.push(info);
        }
    }

    if let Some(provider) = active.opencode_go_provider.as_ref()
        && !active.opencode_go_enabled_models.is_empty()
        && provider.is_authenticated().await
    {
        let available: Vec<String> = active
            .opencode_go_enabled_models
            .iter()
            .filter(|id| companion_core::opencode_go_model_available(id))
            .cloned()
            .collect();
        if !available.is_empty() {
            let mut seen: HashSet<String> = catalog.models.iter().map(|m| m.name.clone()).collect();
            for info in companion_providers::opencode_go_models_list(&available).models {
                if seen.insert(info.name.clone()) {
                    catalog.models.push(info);
                }
            }
        }
    }

    Json(catalog).into_response()
}
