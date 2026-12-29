use std::io::Write;
use std::path::PathBuf;

use companion_core::{
    AuthStore, CURATED_GEMINI_MODELS, CanonicalModelRef, CustomEndpointConfig, FileAuthStore,
    ProviderId, encode_routing_slug, normalize_ollama_config_model_id,
    normalize_openrouter_config_model_id, try_encode_routing_slug, validate_custom_endpoint_id,
    validate_custom_model_id, validate_ollama_local_model_id, validate_opencode_go_model,
    validate_openrouter_config_model_id,
};
use serde::{Deserialize, Serialize};

use crate::{CliError, load_config_checked, resolve_cli_config_path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomModelEntry {
    pub model_name: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomModelsConfig {
    pub custom_models: Vec<CustomModelEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsConfigSnippet {
    pub model_provider: String,
    pub custom_models_config: CustomModelsConfig,
}

pub fn build_custom_models_config(
    port: u16,
    default_model: &str,
) -> Result<ModelsConfigSnippet, CliError> {
    build_custom_models_config_with_providers(port, default_model, &[], "")
}

pub fn build_custom_models_config_with_providers(
    port: u16,
    default_model: &str,
    ollama_enabled_models: &[String],
    ollama_default_model: &str,
) -> Result<ModelsConfigSnippet, CliError> {
    build_custom_models_config_with_all_providers(
        port,
        default_model,
        ollama_enabled_models,
        ollama_default_model,
        &[],
        &[],
    )
}

fn push_unique_model(
    ordered_models: &mut Vec<(ProviderId, String)>,
    provider: ProviderId,
    model: &str,
) {
    if !ordered_models
        .iter()
        .any(|(existing_provider, existing_model)| {
            *existing_provider == provider && existing_model == model
        })
    {
        ordered_models.push((provider, model.to_string()));
    }
}

pub fn build_custom_models_config_with_all_providers(
    port: u16,
    default_model: &str,
    ollama_enabled_models: &[String],
    ollama_default_model: &str,
    openrouter_enabled_models: &[String],
    opencode_go_enabled_models: &[String],
) -> Result<ModelsConfigSnippet, CliError> {
    build_custom_models_config_with_all_providers_and_local(
        port,
        default_model,
        ollama_enabled_models,
        ollama_default_model,
        &[],
        openrouter_enabled_models,
        opencode_go_enabled_models,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_custom_models_config_with_all_providers_and_local(
    port: u16,
    default_model: &str,
    ollama_enabled_models: &[String],
    ollama_default_model: &str,
    ollama_local_enabled_models: &[String],
    openrouter_enabled_models: &[String],
    opencode_go_enabled_models: &[String],
) -> Result<ModelsConfigSnippet, CliError> {
    build_custom_models_config_with_custom_endpoints(
        port,
        default_model,
        ollama_enabled_models,
        ollama_default_model,
        ollama_local_enabled_models,
        openrouter_enabled_models,
        opencode_go_enabled_models,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_custom_models_config_with_custom_endpoints(
    port: u16,
    default_model: &str,
    ollama_enabled_models: &[String],
    ollama_default_model: &str,
    ollama_local_enabled_models: &[String],
    openrouter_enabled_models: &[String],
    opencode_go_enabled_models: &[String],
    custom_endpoints: &[CustomEndpointConfig],
) -> Result<ModelsConfigSnippet, CliError> {
    if port == 0 {
        return Err(CliError::InvalidPort(0));
    }

    let mut ordered_models: Vec<(ProviderId, String)> = Vec::with_capacity(
        CURATED_GEMINI_MODELS.len()
            + 1
            + ollama_enabled_models.len()
            + ollama_local_enabled_models.len()
            + openrouter_enabled_models.len()
            + opencode_go_enabled_models.len(),
    );
    let trimmed_default = default_model.trim();
    if !trimmed_default.is_empty() {
        push_unique_model(&mut ordered_models, ProviderId::Gemini, trimmed_default);
    }
    for curated in CURATED_GEMINI_MODELS {
        push_unique_model(&mut ordered_models, ProviderId::Gemini, curated.id);
    }

    if !ollama_enabled_models.is_empty() {
        let norm_ollama_default = normalize_ollama_config_model_id(ollama_default_model);
        if !norm_ollama_default.is_empty()
            && ollama_enabled_models
                .iter()
                .any(|m| normalize_ollama_config_model_id(m) == norm_ollama_default)
        {
            push_unique_model(
                &mut ordered_models,
                ProviderId::Ollama,
                norm_ollama_default.as_ref(),
            );
        }
        for model in ollama_enabled_models {
            let norm = normalize_ollama_config_model_id(model);
            if !norm.is_empty() {
                push_unique_model(&mut ordered_models, ProviderId::Ollama, norm.as_ref());
            }
        }
    }

    for model in ollama_local_enabled_models {
        let trimmed = model.trim();
        if !trimmed.is_empty() && validate_ollama_local_model_id(trimmed).is_ok() {
            push_unique_model(&mut ordered_models, ProviderId::OllamaLocal, trimmed);
        }
    }

    for model in openrouter_enabled_models {
        let norm = normalize_openrouter_config_model_id(model);
        if !norm.is_empty() && validate_openrouter_config_model_id(norm.as_ref()).is_ok() {
            push_unique_model(&mut ordered_models, ProviderId::OpenRouter, norm.as_ref());
        }
    }

    for model in opencode_go_enabled_models {
        let trimmed = model.trim();
        if !trimmed.is_empty() && validate_opencode_go_model(trimmed).is_ok() {
            push_unique_model(&mut ordered_models, ProviderId::OpenCodeGo, trimmed);
        }
    }

    let mut custom_models: Vec<CustomModelEntry> = ordered_models
        .into_iter()
        .map(|(provider, upstream_model)| {
            let label = format!("Antigravity Companion ({upstream_model})");
            let slug =
                encode_routing_slug(&CanonicalModelRef::new(provider, &upstream_model), None);
            CustomModelEntry {
                model_name: format!("gemini-api://http://127.0.0.1:{port}/models/{slug}"),
                label,
            }
        })
        .collect();

    let mut seen_custom: Vec<(String, String)> = Vec::new();
    for endpoint in custom_endpoints {
        if !endpoint.enabled || validate_custom_endpoint_id(&endpoint.id).is_err() {
            continue;
        }
        let ep_name = endpoint.name.trim();
        for raw_model in &endpoint.enabled_models {
            let Ok(clean_model) = validate_custom_model_id(raw_model) else {
                continue;
            };
            if seen_custom
                .iter()
                .any(|(eid, mid)| eid == &endpoint.id && mid == &clean_model)
            {
                continue;
            }
            let Ok(slug) = try_encode_routing_slug(
                &CanonicalModelRef::custom(&endpoint.id, &clean_model),
                None,
            ) else {
                continue;
            };
            seen_custom.push((endpoint.id.clone(), clean_model.clone()));
            let base_label = endpoint.resolve_model_display_name(&clean_model);
            let label = if ep_name.is_empty() {
                base_label
            } else {
                format!("{base_label} ({ep_name})")
            };
            custom_models.push(CustomModelEntry {
                model_name: format!("gemini-api://http://127.0.0.1:{port}/models/{slug}"),
                label,
            });
        }
    }

    Ok(ModelsConfigSnippet {
        model_provider: "gemini".to_string(),
        custom_models_config: CustomModelsConfig { custom_models },
    })
}

pub fn format_models_output(
    snippet: &ModelsConfigSnippet,
    port: u16,
    json_only: bool,
) -> Result<String, CliError> {
    let pretty = serde_json::to_string_pretty(snippet)
        .map_err(|err| CliError::Serialization(err.to_string()))?;
    if json_only {
        Ok(format!("{pretty}\n"))
    } else {
        Ok(format!(
            "Tip: Run `agyc` or `agyc --hub` to use Hybrid Mode without editing settings.json.\n\
             Or paste the following into ~/.gemini/antigravity-cli/settings.json\n\
             (local proxy endpoint: http://127.0.0.1:{port}):\n\n\
             {pretty}\n"
        ))
    }
}

pub fn run_models(
    json_only: bool,
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    out: &mut impl Write,
) -> Result<(), CliError> {
    if port_override == Some(0) {
        return Err(CliError::InvalidPort(0));
    }

    let config_path = resolve_cli_config_path(config_override.as_deref())?;
    let config = load_config_checked(&config_path)?;
    let port = port_override.unwrap_or(config.proxy.port.get());
    let auth_store = FileAuthStore::for_config_path(&config_path)?;
    let ollama_authenticated = auth_store.load_ollama()?.is_some();
    let ollama_enabled: &[String] = if ollama_authenticated {
        &config.providers.ollama.enabled_models
    } else {
        &[]
    };
    let ollama_local_enabled: &[String] = if config.providers.ollama_local.enabled {
        &config.providers.ollama_local.enabled_models
    } else {
        &[]
    };
    let openrouter_authenticated = auth_store.load_openrouter()?.is_some();
    let openrouter_enabled: &[String] = if openrouter_authenticated {
        &config.providers.openrouter.enabled_models
    } else {
        &[]
    };
    let opencode_go_enabled: &[String] = if auth_store.load_opencode_go()?.is_some() {
        &config.providers.opencode_go.enabled_models
    } else {
        &[]
    };
    let snippet = build_custom_models_config_with_custom_endpoints(
        port,
        &config.providers.gemini.default_model,
        ollama_enabled,
        &config.providers.ollama.default_model,
        ollama_local_enabled,
        openrouter_enabled,
        opencode_go_enabled,
        &config.providers.custom_endpoints,
    )?;
    let formatted = format_models_output(&snippet, port, json_only)?;

    out.write_all(formatted.as_bytes())?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::{
        build_custom_models_config, build_custom_models_config_with_all_providers,
        build_custom_models_config_with_providers, format_models_output,
    };
    use crate::CliError;

    #[test]
    fn models_command_emits_valid_custom_models_config_json() {
        let snippet = build_custom_models_config(4141, "gemini-helium")
            .expect("default port and model should succeed");
        let rendered =
            format_models_output(&snippet, 4141, true).expect("json formatting should succeed");

        let parsed: Value =
            serde_json::from_str(&rendered).expect("models --json output must be valid JSON");
        assert_eq!(parsed["modelProvider"], "gemini");

        let models = parsed["customModelsConfig"]["customModels"]
            .as_array()
            .expect("customModels must be an array");
        assert_eq!(models.len(), 6);
        assert_eq!(
            models[0]["modelName"],
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-helium"
        );
        assert_eq!(models[0]["label"], "Antigravity Companion (gemini-helium)");
        assert_eq!(
            models[1]["modelName"],
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-4-carbon"
        );
        assert_eq!(
            models[1]["label"],
            "Antigravity Companion (gemini-4-carbon)"
        );
        assert_eq!(
            models[3]["modelName"],
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-4-hydrogen"
        );
        assert_eq!(
            models[5]["modelName"],
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-3.8-flash"
        );
        assert_eq!(
            models[5]["label"],
            "Antigravity Companion (gemini-3.8-flash)"
        );
        assert!(!rendered.contains("AIza"));

        let human =
            format_models_output(&snippet, 4141, false).expect("human formatting should succeed");
        assert!(human.contains("agyc --hub"));
        assert!(human.contains("~/.gemini/antigravity-cli/settings.json"));
        assert!(human.contains("gemini-api://http://127.0.0.1:4141/models/gemini--gemini-helium"));
    }

    #[test]
    fn models_includes_custom_default_model_and_deduplicates_curated_models() {
        let helium = build_custom_models_config(4141, "gemini-helium").expect("helium");
        assert_eq!(helium.custom_models_config.custom_models.len(), 6);
        assert_eq!(
            helium.custom_models_config.custom_models[0].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-helium"
        );
        assert_eq!(
            helium.custom_models_config.custom_models[1].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-4-carbon"
        );

        // Hydrogen is an optional curated model; configuring it as default prepends it.
        let hydrogen = build_custom_models_config(4141, "gemini-4-hydrogen").expect("hydrogen");
        assert_eq!(hydrogen.custom_models_config.custom_models.len(), 6);
        assert_eq!(
            hydrogen.custom_models_config.custom_models[0].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-4-hydrogen"
        );

        let flash = build_custom_models_config(4141, "gemini-3.8-flash").expect("flash");
        assert_eq!(flash.custom_models_config.custom_models.len(), 6);
        assert_eq!(
            flash.custom_models_config.custom_models[0].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-3.8-flash"
        );
        assert_eq!(
            flash.custom_models_config.custom_models[1].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini--gemini-4-carbon"
        );

        let custom = build_custom_models_config(5151, "gemini-3.9-pro").expect("custom");
        assert_eq!(custom.custom_models_config.custom_models.len(), 7);
        assert_eq!(
            custom.custom_models_config.custom_models[0].model_name,
            "gemini-api://http://127.0.0.1:5151/models/gemini--gemini-3.9-pro"
        );
        assert_eq!(
            custom.custom_models_config.custom_models[0].label,
            "Antigravity Companion (gemini-3.9-pro)"
        );
        assert_eq!(
            custom.custom_models_config.custom_models[1].model_name,
            "gemini-api://http://127.0.0.1:5151/models/gemini--gemini-4-carbon"
        );
        assert_eq!(
            custom.custom_models_config.custom_models[6].model_name,
            "gemini-api://http://127.0.0.1:5151/models/gemini--gemini-3.8-flash"
        );
    }

    #[test]
    fn models_rejects_port_zero() {
        let err =
            build_custom_models_config(0, "gemini-helium").expect_err("port 0 must be rejected");
        assert!(matches!(err, CliError::InvalidPort(0)));
    }

    #[test]
    fn models_appends_authenticated_ollama_colon_models_after_gemini_and_omits_when_paused() {
        let snippet = build_custom_models_config_with_providers(
            4141,
            "gemini-helium",
            &[
                "kimi-k3.1-pro".to_string(),
                "gemma4:31b".to_string(),
                "deepseek-v4-pro:0813".to_string(),
            ],
            "gemma4:31b",
        )
        .expect("build multi-provider custom models");
        let entries = &snippet.custom_models_config.custom_models;
        assert_eq!(entries.len(), 9);
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ollama--gemma4~c31b"
        );
        assert_eq!(entries[6].label, "Antigravity Companion (gemma4:31b)");
        assert_eq!(
            entries[7].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ollama--kimi-k3.1-pro"
        );
        assert_eq!(
            entries[8].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ollama--deepseek-v4-pro~c0813"
        );

        let paused =
            build_custom_models_config_with_providers(4141, "gemini-helium", &[], "gemma4:31b")
                .expect("paused ollama omits ollama entries");
        assert_eq!(paused.custom_models_config.custom_models.len(), 6);
    }

    #[test]
    fn models_appends_authenticated_openrouter_slugs_and_omits_when_paused() {
        let snippet = build_custom_models_config_with_all_providers(
            4141,
            "gemini-helium",
            &[],
            "",
            &[
                "anthropic/claude-sonnet-4.6".to_string(),
                "meta-llama/llama-4-maverick:free".to_string(),
                "anthropic/claude-sonnet-4.6".to_string(),
            ],
            &[],
        )
        .expect("build openrouter custom models");
        let entries = &snippet.custom_models_config.custom_models;
        assert_eq!(entries.len(), 8);
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/or--anthropic~sclaude-sonnet-4.6"
        );
        assert_eq!(
            entries[6].label,
            "Antigravity Companion (anthropic/claude-sonnet-4.6)"
        );
        assert_eq!(
            entries[7].model_name,
            "gemini-api://http://127.0.0.1:4141/models/or--meta-llama~sllama-4-maverick~cfree"
        );
        assert_eq!(
            entries[7].label,
            "Antigravity Companion (meta-llama/llama-4-maverick:free)"
        );

        let unconfigured =
            build_custom_models_config_with_all_providers(4141, "gemini-helium", &[], "", &[], &[])
                .expect("unconfigured openrouter omits openrouter entries");
        assert_eq!(unconfigured.custom_models_config.custom_models.len(), 6);
    }

    #[test]
    fn models_appends_canonical_opencode_go_models_after_other_providers() {
        let snippet = super::build_custom_models_config_with_all_providers(
            4141,
            "gemini-helium",
            &["glm-5.3".to_string()],
            "",
            &[],
            &[
                "deepseek-v4.1-flash".to_string(),
                "glm-5.3".to_string(),
                "grok-4.7".to_string(),
                "deepseek-v4.1-flash".to_string(),
                " ".to_string(),
            ],
        )
        .expect("build with OpenCode Go models");
        let entries = &snippet.custom_models_config.custom_models;
        assert_eq!(entries.len(), 10);
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ollama--glm-5.3"
        );
        assert_eq!(entries[6].label, "Antigravity Companion (glm-5.3)");
        assert_eq!(
            entries[7].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ocgo--deepseek-v4.1-flash"
        );
        assert_eq!(
            entries[7].label,
            "Antigravity Companion (deepseek-v4.1-flash)"
        );
        assert_eq!(
            entries[8].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ocgo--glm-5.3"
        );
        assert_eq!(entries[8].label, "Antigravity Companion (glm-5.3)");
        assert_eq!(
            entries[9].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ocgo--grok-4.7"
        );
        assert_eq!(entries[9].label, "Antigravity Companion (grok-4.7)");
    }

    #[test]
    fn models_emits_canonical_deepseek_v4_1_flash_for_ollama_and_openrouter_and_dedups_legacy() {
        let snippet = build_custom_models_config_with_all_providers(
            4141,
            "gemini-helium",
            &[
                "deepseek-v4.1-flash:1017".to_string(),
                "deepseek-v4.1-flash:1214".to_string(),
            ],
            "deepseek-v4.1-flash:1214",
            &[
                "deepseek-v4.1-flash".to_string(),
                "deepseek/deepseek-v4.1-flash-1214".to_string(),
                "deepseek/deepseek-v4.1-flash:tee".to_string(),
                "invalid-bare-slug".to_string(),
            ],
            &[],
        )
        .expect("canonical deepseek models should build");
        let entries = &snippet.custom_models_config.custom_models;
        assert_eq!(entries.len(), 9);
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/ollama--deepseek-v4.1-flash"
        );
        assert_eq!(
            entries[6].label,
            "Antigravity Companion (deepseek-v4.1-flash)"
        );
        assert_eq!(
            entries[7].model_name,
            "gemini-api://http://127.0.0.1:4141/models/or--deepseek-v4.1-flash"
        );
        assert_eq!(
            entries[7].label,
            "Antigravity Companion (deepseek-v4.1-flash)"
        );
        assert_eq!(
            entries[8].model_name,
            "gemini-api://http://127.0.0.1:4141/models/or--deepseek~sdeepseek-v4.1-flash~ctee"
        );
    }

    #[test]
    fn models_appends_canonical_ollama_local_models_including_hf_tags() {
        let snippet = super::build_custom_models_config_with_all_providers_and_local(
            4141,
            "gemini-helium",
            &[],
            "",
            &[
                "qwen3:32b".to_string(),
                "hf.co/bartowski/Llama-3.3:Q4_K_M".to_string(),
                "qwen3:32b".to_string(),
            ],
            &[],
            &[],
        )
        .expect("build with Local Ollama models");
        let entries = &snippet.custom_models_config.custom_models;
        assert_eq!(entries.len(), 8);
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/olocal--qwen3~c32b"
        );
        assert_eq!(entries[6].label, "Antigravity Companion (qwen3:32b)");
        assert_eq!(
            entries[7].model_name,
            "gemini-api://http://127.0.0.1:4141/models/olocal--hf.co~sbartowski~sLlama-3.3~cQ4_K_M"
        );
    }

    #[test]
    fn models_appends_enabled_custom_endpoints_and_runs_json_command() {
        use companion_core::{Config, CustomEndpointConfig, CustomManualModelConfig};

        let endpoints = vec![
            CustomEndpointConfig {
                id: "deepseek".to_string(),
                name: "DeepSeek".to_string(),
                base_url: "https://api.deepseek.com/v1".to_string(),
                enabled: true,
                preset: Some("deepseek".to_string()),
                enabled_models: vec![
                    "deepseek-reasoner".to_string(),
                    "deepseek-chat".to_string(),
                    "deepseek-reasoner".to_string(),
                ],
                manual_models: vec![CustomManualModelConfig {
                    id: "deepseek-reasoner".to_string(),
                    display_name: Some("DeepSeek R1".to_string()),
                }],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
            },
            CustomEndpointConfig {
                id: "my-vllm".to_string(),
                name: "Local vLLM".to_string(),
                base_url: "http://127.0.0.1:4000/v1".to_string(),
                enabled: true,
                preset: None,
                enabled_models: vec!["meta-llama/Llama-3.3:70b".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
            },
            CustomEndpointConfig {
                id: "disabled-gw".to_string(),
                name: "Disabled".to_string(),
                base_url: "https://disabled.example/v1".to_string(),
                enabled: false,
                preset: None,
                enabled_models: vec!["hidden-model".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
            },
        ];

        let snippet = super::build_custom_models_config_with_custom_endpoints(
            4141,
            "gemini-helium",
            &[],
            "",
            &[],
            &[],
            &[],
            &endpoints,
        )
        .expect("build with custom endpoints");
        let entries = &snippet.custom_models_config.custom_models;
        assert_eq!(entries.len(), 9);
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/custom--deepseek--deepseek-reasoner"
        );
        assert_eq!(entries[6].label, "DeepSeek R1 (DeepSeek)");
        assert_eq!(
            entries[7].model_name,
            "gemini-api://http://127.0.0.1:4141/models/custom--deepseek--deepseek-chat"
        );
        assert_eq!(entries[7].label, "deepseek-chat (DeepSeek)");
        assert_eq!(
            entries[8].model_name,
            "gemini-api://http://127.0.0.1:4141/models/custom--my-vllm--meta-llama~sLlama-3.3~c70b"
        );
        assert_eq!(entries[8].label, "meta-llama/Llama-3.3:70b (Local vLLM)");

        let tmp = tempfile::TempDir::new().expect("tmp");
        let cfg_path = tmp.path().join("config.json");
        let mut cfg = Config::default();
        let mut valid_endpoints = endpoints;
        valid_endpoints[0].enabled_models.pop();
        cfg.providers.custom_endpoints = valid_endpoints;
        cfg.save_secure(&cfg_path).expect("save config");
        let mut out = Vec::new();
        super::run_models(true, Some(5252), Some(cfg_path), &mut out).expect("run_models");
        let parsed: Value = serde_json::from_slice(&out).expect("json");
        let list = parsed["customModelsConfig"]["customModels"]
            .as_array()
            .expect("array");
        assert!(list.iter().any(|m| {
            m["modelName"]
                == "gemini-api://http://127.0.0.1:5252/models/custom--deepseek--deepseek-reasoner"
                && m["label"] == "DeepSeek R1 (DeepSeek)"
        }));
    }
}
