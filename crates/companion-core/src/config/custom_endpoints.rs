use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::CoreError;
use crate::custom_endpoints::{
    ChatCompletionCapabilities, DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS, MAX_CUSTOM_ENDPOINT_NAME_LEN,
    MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS, MAX_CUSTOM_ENDPOINTS, MAX_CUSTOM_MODELS_PER_ENDPOINT,
    find_custom_endpoint_preset, validate_custom_endpoint_id, validate_custom_endpoint_model_slug,
    validate_custom_model_id,
};
use crate::usage::{MAX_MODEL_DISPLAY_NAME_LEN, sanitize_model_display_name};
use crate::validation::{validate_trimmed_ascii_field, validate_upstream_url};

fn default_true() -> bool {
    true
}

fn default_custom_endpoint_timeout_secs() -> u64 {
    DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS
}

fn is_default_custom_endpoint_timeout_secs(secs: &u64) -> bool {
    *secs == DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomManualModelConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEndpointConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_models: Vec<CustomManualModelConfig>,
    #[serde(
        default = "default_custom_endpoint_timeout_secs",
        skip_serializing_if = "is_default_custom_endpoint_timeout_secs"
    )]
    pub timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ChatCompletionCapabilities>,
}

impl CustomEndpointConfig {
    /// Resolves effective capabilities: explicit override -> built-in preset -> generic defaults.
    /// Unknown `preset` strings resolve cleanly to generic defaults for downgrade resilience.
    pub fn effective_capabilities(&self) -> ChatCompletionCapabilities {
        if let Some(caps) = self.capabilities {
            return caps;
        }
        if let Some(preset_id) = self.preset.as_deref()
            && let Some(preset) = find_custom_endpoint_preset(preset_id)
        {
            return preset.default_capabilities;
        }
        ChatCompletionCapabilities::generic_defaults()
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        validate_custom_endpoint_id(&self.id)?;

        if self.name.chars().any(char::is_control) {
            return Err(CoreError::InvalidField {
                field: "custom_endpoints.name".to_string(),
                reason: "must not contain control characters".to_string(),
            });
        }
        let trimmed_name = self.name.trim();
        if trimmed_name.is_empty() || trimmed_name.chars().count() > MAX_CUSTOM_ENDPOINT_NAME_LEN {
            return Err(CoreError::InvalidField {
                field: "custom_endpoints.name".to_string(),
                reason: format!("must be between 1 and {MAX_CUSTOM_ENDPOINT_NAME_LEN} characters"),
            });
        }

        validate_upstream_url(&self.base_url)?;

        if self.timeout_secs == 0 {
            return Err(CoreError::InvalidTimeout);
        }
        if self.timeout_secs > MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS {
            return Err(CoreError::InvalidField {
                field: "custom_endpoints.timeout_secs".to_string(),
                reason: format!("must be between 1 and {MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS} seconds"),
            });
        }

        if self.enabled_models.len() > MAX_CUSTOM_MODELS_PER_ENDPOINT {
            return Err(CoreError::InvalidModel {
                reason: format!(
                    "custom endpoint '{}' enabled_models exceeds maximum of {MAX_CUSTOM_MODELS_PER_ENDPOINT} models",
                    self.id
                ),
            });
        }
        let mut seen_enabled = HashSet::with_capacity(self.enabled_models.len());
        for model in &self.enabled_models {
            let clean = validate_custom_model_id(model)?;
            if clean != *model {
                return Err(CoreError::InvalidModel {
                    reason: "custom enabled_models entry must not have leading or trailing spaces"
                        .to_string(),
                });
            }
            validate_custom_endpoint_model_slug(&self.id, &clean)?;
            if !seen_enabled.insert(clean) {
                return Err(CoreError::InvalidModel {
                    reason: format!(
                        "custom endpoint '{}' contains duplicate model '{}' in enabled_models",
                        self.id, model
                    ),
                });
            }
        }

        if self.manual_models.len() > MAX_CUSTOM_MODELS_PER_ENDPOINT {
            return Err(CoreError::InvalidModel {
                reason: format!(
                    "custom endpoint '{}' manual_models exceeds maximum of {MAX_CUSTOM_MODELS_PER_ENDPOINT} models",
                    self.id
                ),
            });
        }
        let mut seen_manual = HashSet::with_capacity(self.manual_models.len());
        for manual in &self.manual_models {
            let clean = validate_custom_model_id(&manual.id)?;
            if clean != manual.id {
                return Err(CoreError::InvalidModel {
                    reason: "custom manual_models id must not have leading or trailing spaces"
                        .to_string(),
                });
            }
            validate_custom_endpoint_model_slug(&self.id, &clean)?;
            if !seen_manual.insert(clean) {
                return Err(CoreError::InvalidModel {
                    reason: format!(
                        "custom endpoint '{}' contains duplicate model '{}' in manual_models",
                        self.id, manual.id
                    ),
                });
            }
            if let Some(ref display_name) = manual.display_name
                && (display_name.chars().any(char::is_control)
                    || display_name.chars().count() > MAX_MODEL_DISPLAY_NAME_LEN)
            {
                return Err(CoreError::InvalidField {
                    field: "custom_endpoints.manual_models.display_name".to_string(),
                    reason: format!(
                        "must not contain control characters or exceed {MAX_MODEL_DISPLAY_NAME_LEN} characters"
                    ),
                });
            }
        }

        Ok(())
    }
}

pub(super) fn validate_custom_endpoints(
    endpoints: &[CustomEndpointConfig],
) -> Result<(), CoreError> {
    if endpoints.len() > MAX_CUSTOM_ENDPOINTS {
        return Err(CoreError::InvalidField {
            field: "providers.custom_endpoints".to_string(),
            reason: format!("exceeds maximum of {MAX_CUSTOM_ENDPOINTS} endpoints"),
        });
    }
    let mut seen_ids = HashSet::with_capacity(endpoints.len());
    for endpoint in endpoints {
        endpoint.validate()?;
        if !seen_ids.insert(endpoint.id.as_str()) {
            return Err(CoreError::InvalidField {
                field: "providers.custom_endpoints".to_string(),
                reason: format!("duplicate custom endpoint id '{}'", endpoint.id),
            });
        }
    }
    Ok(())
}

pub(super) fn normalize_custom_endpoints(
    endpoints: Vec<CustomEndpointConfig>,
) -> Result<Vec<CustomEndpointConfig>, CoreError> {
    let mut normalized = Vec::with_capacity(endpoints.len());
    for mut ep in endpoints {
        ep.id = validate_custom_endpoint_id(ep.id.trim())?;
        if ep.name.chars().any(char::is_control) {
            return Err(CoreError::InvalidField {
                field: "custom_endpoints.name".to_string(),
                reason: "must not contain control characters".to_string(),
            });
        }
        ep.name = ep.name.trim().to_string();
        ep.base_url = validate_trimmed_ascii_field(&ep.base_url, "custom_endpoints.base_url")?;
        ep.preset = ep
            .preset
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());

        let mut clean_enabled = Vec::with_capacity(ep.enabled_models.len());
        for raw_model in ep.enabled_models {
            clean_enabled.push(validate_custom_model_id(&raw_model)?);
        }
        ep.enabled_models = clean_enabled;

        let mut clean_manual = Vec::with_capacity(ep.manual_models.len());
        for manual in ep.manual_models {
            let clean_id = validate_custom_model_id(&manual.id)?;
            let display_name = manual
                .display_name
                .as_deref()
                .and_then(sanitize_model_display_name);
            clean_manual.push(CustomManualModelConfig {
                id: clean_id,
                display_name,
            });
        }
        ep.manual_models = clean_manual;

        normalized.push(ep);
    }
    validate_custom_endpoints(&normalized)?;
    Ok(normalized)
}
