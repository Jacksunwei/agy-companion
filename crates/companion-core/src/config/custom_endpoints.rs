use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::CoreError;
use crate::custom_endpoints::{
    ChatCompletionCapabilities, DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS,
    DEFAULT_CUSTOM_SESSION_ID_HEADER, MAX_CUSTOM_ENDPOINT_NAME_LEN,
    MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS, MAX_CUSTOM_ENDPOINTS, MAX_CUSTOM_MODELS_PER_ENDPOINT,
    find_custom_endpoint_preset, is_reserved_custom_endpoint_name, validate_custom_endpoint_id,
    validate_custom_endpoint_model_slug, validate_custom_model_id,
    validate_custom_session_id_header,
};
use crate::models::RoutingEffort;
use crate::usage::{MAX_MODEL_DISPLAY_NAME_LEN, sanitize_model_display_name};
use crate::validation::{validate_trimmed_ascii_field, validate_upstream_url};

const MAX_CUSTOM_EFFORT_LEVELS: usize = 8;

fn default_true() -> bool {
    true
}

fn default_custom_endpoint_timeout_secs() -> u64 {
    DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS
}

fn is_default_custom_endpoint_timeout_secs(secs: &u64) -> bool {
    *secs == DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS
}

fn default_custom_session_id_header() -> String {
    DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string()
}

fn is_default_custom_session_id_header(header: &String) -> bool {
    header == DEFAULT_CUSTOM_SESSION_ID_HEADER
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomManualModelConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomModelMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_images: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<RoutingEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<RoutingEffort>,
}

impl CustomModelMetadata {
    pub fn is_empty(&self) -> bool {
        self.display_name.is_none()
            && self.context_window.is_none()
            && self.max_output_tokens.is_none()
            && self.supports_images.is_none()
            && self.effort_levels.is_empty()
            && self.default_effort.is_none()
    }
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
    /// Discovered per-model metadata keyed by model ID (verbatim display name, context window,
    /// max output tokens, image support, and reported reasoning effort levels). Empty maps are
    /// omitted from `config.json`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_metadata: BTreeMap<String, CustomModelMetadata>,
    #[serde(
        default = "default_custom_endpoint_timeout_secs",
        skip_serializing_if = "is_default_custom_endpoint_timeout_secs"
    )]
    pub timeout_secs: u64,
    /// HTTP header carrying the per-conversation session ID for gateway cache stickiness.
    /// Defaults to `"x-session-id"` (omitted from `config.json`); `""` disables it explicitly.
    #[serde(
        default = "default_custom_session_id_header",
        skip_serializing_if = "is_default_custom_session_id_header"
    )]
    pub session_id_header: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ChatCompletionCapabilities>,
}

impl CustomEndpointConfig {
    /// Resolves the display label for `model_id` without mangling:
    /// `manual_models[].display_name` -> `model_metadata[model_id].display_name` -> `model_id`.
    pub fn resolve_model_display_name(&self, model_id: &str) -> String {
        self.manual_models
            .iter()
            .find(|m| m.id == model_id)
            .and_then(|m| m.display_name.as_deref())
            .and_then(sanitize_model_display_name)
            .or_else(|| {
                self.model_metadata
                    .get(model_id)
                    .and_then(|meta| meta.display_name.as_deref())
                    .and_then(sanitize_model_display_name)
            })
            .or_else(|| sanitize_model_display_name(model_id))
            .unwrap_or_else(|| model_id.to_string())
    }

    /// Resolves the session ID HTTP header name to send (`None` when explicitly disabled).
    pub fn effective_session_id_header(&self) -> Option<&str> {
        let trimmed = self.session_id_header.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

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
        if is_reserved_custom_endpoint_name(trimmed_name) {
            return Err(CoreError::InvalidField {
                field: "custom_endpoints.name".to_string(),
                reason: "cannot use a reserved built-in provider name".to_string(),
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

        let clean_session_header = validate_custom_session_id_header(&self.session_id_header)?;
        if clean_session_header != self.session_id_header {
            return Err(CoreError::InvalidField {
                field: "custom_endpoints.session_id_header".to_string(),
                reason: "must be trimmed lowercase ASCII".to_string(),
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

        if self.model_metadata.len() > MAX_CUSTOM_MODELS_PER_ENDPOINT {
            return Err(CoreError::InvalidModel {
                reason: format!(
                    "custom endpoint '{}' model_metadata exceeds maximum of {MAX_CUSTOM_MODELS_PER_ENDPOINT} entries",
                    self.id
                ),
            });
        }
        for (model_id, meta) in &self.model_metadata {
            let clean = validate_custom_model_id(model_id)?;
            if clean != *model_id {
                return Err(CoreError::InvalidModel {
                    reason: "custom model_metadata key must not have leading or trailing spaces"
                        .to_string(),
                });
            }
            if let Some(ref display_name) = meta.display_name
                && (display_name.trim().is_empty()
                    || display_name.chars().any(char::is_control)
                    || display_name.chars().count() > MAX_MODEL_DISPLAY_NAME_LEN)
            {
                return Err(CoreError::InvalidField {
                    field: "custom_endpoints.model_metadata.display_name".to_string(),
                    reason: format!(
                        "must be non-empty, contain no control characters, and not exceed {MAX_MODEL_DISPLAY_NAME_LEN} characters"
                    ),
                });
            }
            if meta.context_window == Some(0) {
                return Err(CoreError::InvalidField {
                    field: "custom_endpoints.model_metadata.context_window".to_string(),
                    reason: "must be greater than zero".to_string(),
                });
            }
            if meta.max_output_tokens == Some(0) {
                return Err(CoreError::InvalidField {
                    field: "custom_endpoints.model_metadata.max_output_tokens".to_string(),
                    reason: "must be greater than zero".to_string(),
                });
            }
            if meta.effort_levels.len() > MAX_CUSTOM_EFFORT_LEVELS {
                return Err(CoreError::InvalidField {
                    field: "custom_endpoints.model_metadata.effort_levels".to_string(),
                    reason: format!("exceeds maximum of {MAX_CUSTOM_EFFORT_LEVELS} levels"),
                });
            }
            let mut seen_efforts = HashSet::with_capacity(meta.effort_levels.len());
            for effort in &meta.effort_levels {
                if !seen_efforts.insert(*effort) {
                    return Err(CoreError::InvalidField {
                        field: "custom_endpoints.model_metadata.effort_levels".to_string(),
                        reason: format!("contains duplicate effort level '{}'", effort.as_str()),
                    });
                }
            }
            if let Some(default_effort) = meta.default_effort
                && !meta.effort_levels.contains(&default_effort)
            {
                return Err(CoreError::InvalidField {
                    field: "custom_endpoints.model_metadata.default_effort".to_string(),
                    reason: format!(
                        "default effort '{}' must appear in effort_levels",
                        default_effort.as_str()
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
    let mut seen_names = HashSet::with_capacity(endpoints.len());
    for endpoint in endpoints {
        endpoint.validate()?;
        if !seen_ids.insert(endpoint.id.as_str()) {
            return Err(CoreError::InvalidField {
                field: "providers.custom_endpoints".to_string(),
                reason: format!("duplicate custom endpoint id '{}'", endpoint.id),
            });
        }
        let name_key = endpoint.name.trim().to_ascii_lowercase();
        if !seen_names.insert(name_key) {
            return Err(CoreError::InvalidField {
                field: "providers.custom_endpoints".to_string(),
                reason: format!("duplicate custom endpoint name '{}'", endpoint.name),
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
        ep.session_id_header = validate_custom_session_id_header(&ep.session_id_header)?;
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

        let mut clean_metadata = BTreeMap::new();
        for (raw_id, raw_meta) in ep.model_metadata {
            let clean_id = validate_custom_model_id(&raw_id)?;
            let display_name = raw_meta
                .display_name
                .as_deref()
                .and_then(sanitize_model_display_name);
            let context_window = raw_meta.context_window.filter(|&v| v > 0);
            let max_output_tokens = raw_meta.max_output_tokens.filter(|&v| v > 0);
            let mut effort_levels = Vec::with_capacity(raw_meta.effort_levels.len());
            for effort in raw_meta.effort_levels {
                if !effort_levels.contains(&effort) {
                    effort_levels.push(effort);
                }
            }
            let default_effort = raw_meta
                .default_effort
                .filter(|d| !effort_levels.is_empty() && effort_levels.contains(d));
            let meta = CustomModelMetadata {
                display_name,
                context_window,
                max_output_tokens,
                supports_images: raw_meta.supports_images,
                effort_levels,
                default_effort,
            };
            if !meta.is_empty() {
                clean_metadata.insert(clean_id, meta);
            }
        }
        ep.model_metadata = clean_metadata;

        normalized.push(ep);
    }
    validate_custom_endpoints(&normalized)?;
    Ok(normalized)
}
