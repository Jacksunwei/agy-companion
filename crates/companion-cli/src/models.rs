use std::io::Write;
use std::path::PathBuf;

use companion_core::{
    AuthStore, CURATED_GEMINI_MODELS, FileAuthStore, opencode_go_picker_model_id,
    openrouter_to_proxy_slug, validate_openrouter_model_id,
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

pub fn build_custom_models_config_with_all_providers(
    port: u16,
    default_model: &str,
    ollama_enabled_models: &[String],
    ollama_default_model: &str,
    openrouter_enabled_models: &[String],
    opencode_go_enabled_models: &[String],
) -> Result<ModelsConfigSnippet, CliError> {
    if port == 0 {
        return Err(CliError::InvalidPort(0));
    }

    let mut ordered_models: Vec<String> =
        Vec::with_capacity(CURATED_GEMINI_MODELS.len() + 1 + ollama_enabled_models.len());
    let trimmed_default = default_model.trim();
    if !trimmed_default.is_empty() {
        ordered_models.push(trimmed_default.to_string());
    }
    for curated in CURATED_GEMINI_MODELS {
        if !ordered_models.iter().any(|existing| existing == curated.id) {
            ordered_models.push(curated.id.to_string());
        }
    }

    if !ollama_enabled_models.is_empty() {
        let trimmed_ollama_default = ollama_default_model.trim();
        if !trimmed_ollama_default.is_empty()
            && ollama_enabled_models
                .iter()
                .any(|m| m.trim() == trimmed_ollama_default)
            && !ordered_models
                .iter()
                .any(|existing| existing == trimmed_ollama_default)
        {
            ordered_models.push(trimmed_ollama_default.to_string());
        }
        for model in ollama_enabled_models {
            let trimmed = model.trim();
            if !trimmed.is_empty() && !ordered_models.iter().any(|existing| existing == trimmed) {
                ordered_models.push(trimmed.to_string());
            }
        }
    }

    let mut custom_models: Vec<CustomModelEntry> = ordered_models
        .into_iter()
        .map(|model| CustomModelEntry {
            model_name: format!("gemini-api://http://127.0.0.1:{port}/models/{model}"),
            label: format!("Antigravity Companion ({model})"),
        })
        .collect();

    if !openrouter_enabled_models.is_empty() {
        let mut seen_openrouter: Vec<String> = Vec::with_capacity(openrouter_enabled_models.len());
        for model in openrouter_enabled_models {
            let trimmed = model.trim();
            if trimmed.is_empty()
                || validate_openrouter_model_id(trimmed).is_err()
                || seen_openrouter.iter().any(|existing| existing == trimmed)
            {
                continue;
            }
            seen_openrouter.push(trimmed.to_string());
            let slug = openrouter_to_proxy_slug(trimmed, None);
            custom_models.push(CustomModelEntry {
                model_name: format!("gemini-api://http://127.0.0.1:{port}/models/{slug}"),
                label: format!("Antigravity Companion ({trimmed})"),
            });
        }
    }

    // OpenCode Go models are routed by their namespaced picker ID (`ocgo-<upstream-id>`).
    let mut seen_opencode_go: Vec<String> = Vec::with_capacity(opencode_go_enabled_models.len());
    for model in opencode_go_enabled_models {
        let trimmed = model.trim();
        if trimmed.is_empty() || companion_core::validate_opencode_go_model(trimmed).is_err() {
            continue;
        }
        let picker_id = opencode_go_picker_model_id(trimmed);
        if seen_opencode_go.contains(&picker_id) {
            continue;
        }
        custom_models.push(CustomModelEntry {
            model_name: format!("gemini-api://http://127.0.0.1:{port}/models/{picker_id}"),
            label: format!("Antigravity Companion ({picker_id})"),
        });
        seen_opencode_go.push(picker_id);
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
            "Paste the following into ~/.gemini/antigravity-cli/settings.json\n\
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
    let snippet = build_custom_models_config_with_all_providers(
        port,
        &config.providers.gemini.default_model,
        ollama_enabled,
        &config.providers.ollama.default_model,
        openrouter_enabled,
        opencode_go_enabled,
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
        let snippet = build_custom_models_config(4141, "gemini-4-hydrogen")
            .expect("default port and model should succeed");
        let rendered =
            format_models_output(&snippet, 4141, true).expect("json formatting should succeed");

        let parsed: Value =
            serde_json::from_str(&rendered).expect("models --json output must be valid JSON");
        assert_eq!(parsed["modelProvider"], "gemini");

        let models = parsed["customModelsConfig"]["customModels"]
            .as_array()
            .expect("customModels must be an array");
        assert_eq!(models.len(), 5);
        assert_eq!(
            models[0]["modelName"],
            "gemini-api://http://127.0.0.1:4141/models/gemini-4-hydrogen"
        );
        assert_eq!(
            models[0]["label"],
            "Antigravity Companion (gemini-4-hydrogen)"
        );
        assert_eq!(
            models[1]["modelName"],
            "gemini-api://http://127.0.0.1:4141/models/gemini-4-carbon"
        );
        assert_eq!(
            models[1]["label"],
            "Antigravity Companion (gemini-4-carbon)"
        );
        assert_eq!(
            models[4]["modelName"],
            "gemini-api://http://127.0.0.1:4141/models/gemini-3.8-flash"
        );
        assert_eq!(
            models[4]["label"],
            "Antigravity Companion (gemini-3.8-flash)"
        );
        assert!(!rendered.contains("AIza"));

        let human =
            format_models_output(&snippet, 4141, false).expect("human formatting should succeed");
        assert!(human.contains("~/.gemini/antigravity-cli/settings.json"));
        assert!(human.contains("gemini-api://http://127.0.0.1:4141/models/gemini-4-hydrogen"));
    }

    #[test]
    fn models_includes_custom_default_model_and_deduplicates_curated_models() {
        let hydrogen = build_custom_models_config(4141, "gemini-4-hydrogen").expect("hydrogen");
        assert_eq!(hydrogen.custom_models_config.custom_models.len(), 5);
        assert_eq!(
            hydrogen.custom_models_config.custom_models[0].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini-4-hydrogen"
        );
        assert_eq!(
            hydrogen.custom_models_config.custom_models[1].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini-4-carbon"
        );

        let flash = build_custom_models_config(4141, "gemini-3.8-flash").expect("flash");
        assert_eq!(flash.custom_models_config.custom_models.len(), 5);
        assert_eq!(
            flash.custom_models_config.custom_models[0].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini-3.8-flash"
        );
        assert_eq!(
            flash.custom_models_config.custom_models[1].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini-4-carbon"
        );

        let custom = build_custom_models_config(5151, "gemini-3.9-pro").expect("custom");
        assert_eq!(custom.custom_models_config.custom_models.len(), 6);
        assert_eq!(
            custom.custom_models_config.custom_models[0].model_name,
            "gemini-api://http://127.0.0.1:5151/models/gemini-3.9-pro"
        );
        assert_eq!(
            custom.custom_models_config.custom_models[0].label,
            "Antigravity Companion (gemini-3.9-pro)"
        );
        assert_eq!(
            custom.custom_models_config.custom_models[1].model_name,
            "gemini-api://http://127.0.0.1:5151/models/gemini-4-carbon"
        );
        assert_eq!(
            custom.custom_models_config.custom_models[5].model_name,
            "gemini-api://http://127.0.0.1:5151/models/gemini-3.8-flash"
        );
    }

    #[test]
    fn models_rejects_port_zero() {
        let err = build_custom_models_config(0, "gemini-4-hydrogen")
            .expect_err("port 0 must be rejected");
        assert!(matches!(err, CliError::InvalidPort(0)));
    }

    #[test]
    fn models_appends_authenticated_ollama_colon_models_after_gemini_and_omits_when_paused() {
        let snippet = build_custom_models_config_with_providers(
            4141,
            "gemini-4-hydrogen",
            &[
                "kimi-k3.1-pro".to_string(),
                "gemma4:31b".to_string(),
                "deepseek-v4-pro:0813".to_string(),
            ],
            "gemma4:31b",
        )
        .expect("build multi-provider custom models");
        let entries = &snippet.custom_models_config.custom_models;
        assert_eq!(entries.len(), 8);
        assert_eq!(
            entries[0].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemini-4-hydrogen"
        );
        assert_eq!(
            entries[5].model_name,
            "gemini-api://http://127.0.0.1:4141/models/gemma4:31b"
        );
        assert_eq!(entries[5].label, "Antigravity Companion (gemma4:31b)");
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/kimi-k3.1-pro"
        );
        assert_eq!(
            entries[7].model_name,
            "gemini-api://http://127.0.0.1:4141/models/deepseek-v4-pro:0813"
        );

        let paused =
            build_custom_models_config_with_providers(4141, "gemini-4-hydrogen", &[], "gemma4:31b")
                .expect("paused ollama omits ollama entries");
        assert_eq!(paused.custom_models_config.custom_models.len(), 5);
    }

    #[test]
    fn models_appends_authenticated_openrouter_slugs_and_omits_when_paused() {
        let snippet = build_custom_models_config_with_all_providers(
            4141,
            "gemini-4-hydrogen",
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
        assert_eq!(entries.len(), 7);
        assert_eq!(
            entries[5].model_name,
            "gemini-api://http://127.0.0.1:4141/models/or--anthropic~sclaude-sonnet-4.6"
        );
        assert_eq!(
            entries[5].label,
            "Antigravity Companion (anthropic/claude-sonnet-4.6)"
        );
        assert_eq!(
            entries[6].model_name,
            "gemini-api://http://127.0.0.1:4141/models/or--meta-llama~sllama-4-maverick~cfree"
        );
        assert_eq!(
            entries[6].label,
            "Antigravity Companion (meta-llama/llama-4-maverick:free)"
        );

        let unconfigured = build_custom_models_config_with_all_providers(
            4141,
            "gemini-4-hydrogen",
            &[],
            "",
            &[],
            &[],
        )
        .expect("unconfigured openrouter omits openrouter entries");
        assert_eq!(unconfigured.custom_models_config.custom_models.len(), 5);
    }

    #[test]
    fn models_appends_namespaced_opencode_go_models_after_other_providers() {
        let snippet = super::build_custom_models_config_with_all_providers(
            4141,
            "gemini-4-hydrogen",
            &["glm-5.3".to_string()],
            "",
            &[],
            &[
                "deepseek-v4.1-flash".to_string(),
                "muse-spark-1.3-contributor".to_string(),
                "deepseek-v4.1-flash".to_string(),
                " ".to_string(),
            ],
        )
        .expect("build with OpenCode Go models");
        let names: Vec<&str> = snippet
            .custom_models_config
            .custom_models
            .iter()
            .map(|e| e.model_name.as_str())
            .collect();
        assert_eq!(names.len(), 8);
        assert_eq!(
            names[5],
            "gemini-api://http://127.0.0.1:4141/models/glm-5.3"
        );
        assert_eq!(
            names[6],
            "gemini-api://http://127.0.0.1:4141/models/ocgo-deepseek-v4.1-flash"
        );
        assert_eq!(
            names[7],
            "gemini-api://http://127.0.0.1:4141/models/ocgo-muse-spark-1.3-contributor"
        );
    }
}
