use serde::{Deserialize, Serialize};

use crate::config::CoreError;
use crate::models::{CanonicalModelRef, MAX_ROUTING_SLUG_LEN, try_encode_routing_slug};
use crate::validation::is_printable_ascii_with_space;

pub const MAX_CUSTOM_ENDPOINTS: usize = 16;
pub const MAX_CUSTOM_ENDPOINT_ID_LEN: usize = 32;
pub const MAX_CUSTOM_ENDPOINT_NAME_LEN: usize = 64;
pub const MAX_CUSTOM_MODEL_ID_LEN: usize = 128;
pub const MAX_CUSTOM_MODELS_PER_ENDPOINT: usize = 128;
pub const DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS: u64 = 600;
pub const MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS: u64 = 3600;
pub const CUSTOM_ENDPOINTS_AUTH_FILENAME: &str = "custom-endpoints.json";
pub const CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION: u32 = 1;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomMaxTokensField {
    #[default]
    MaxTokens,
    MaxCompletionTokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomReasoningRequestFormat {
    #[default]
    None,
    OpenAiEffort,
    OpenRouterObject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustomReasoningEchoField {
    ReasoningContent,
    Reasoning,
}

impl CustomReasoningEchoField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReasoningContent => "reasoning_content",
            Self::Reasoning => "reasoning",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatCompletionCapabilities {
    /// When set (e.g. `Some(ReasoningContent)`), echoes non-signature Gemini `thought: true`
    /// text back on assistant messages (required by DeepSeek Reasoner multi-turn tool calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_text_echo_field: Option<CustomReasoningEchoField>,
    #[serde(default)]
    pub reasoning_request_format: CustomReasoningRequestFormat,
    #[serde(default)]
    pub max_tokens_field: CustomMaxTokensField,
    #[serde(default = "default_true")]
    pub send_stream_options_include_usage: bool,
    #[serde(default)]
    pub repair_stringified_tool_args: bool,
}

impl Default for ChatCompletionCapabilities {
    fn default() -> Self {
        Self {
            reasoning_text_echo_field: None,
            reasoning_request_format: CustomReasoningRequestFormat::None,
            max_tokens_field: CustomMaxTokensField::MaxTokens,
            send_stream_options_include_usage: true,
            repair_stringified_tool_args: false,
        }
    }
}

impl ChatCompletionCapabilities {
    /// Default capabilities for a generic `Custom` endpoint (`preset: None`, `capabilities: None`).
    pub const fn generic_defaults() -> Self {
        Self {
            reasoning_text_echo_field: None,
            reasoning_request_format: CustomReasoningRequestFormat::OpenAiEffort,
            max_tokens_field: CustomMaxTokensField::MaxTokens,
            send_stream_options_include_usage: true,
            repair_stringified_tool_args: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomEndpointPresetInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub default_base_url: &'static str,
    pub key_portal_url: Option<&'static str>,
    pub key_portal_display: Option<&'static str>,
    pub default_capabilities: ChatCompletionCapabilities,
}

pub const BUILTIN_CUSTOM_ENDPOINT_PRESETS: &[CustomEndpointPresetInfo] =
    &[CustomEndpointPresetInfo {
        id: "deepseek",
        name: "DeepSeek",
        default_base_url: "https://api.deepseek.com/v1",
        key_portal_url: Some("https://platform.deepseek.com/api_keys"),
        key_portal_display: Some("platform.deepseek.com/api_keys"),
        default_capabilities: ChatCompletionCapabilities {
            reasoning_text_echo_field: Some(CustomReasoningEchoField::ReasoningContent),
            reasoning_request_format: CustomReasoningRequestFormat::OpenAiEffort,
            max_tokens_field: CustomMaxTokensField::MaxTokens,
            send_stream_options_include_usage: true,
            repair_stringified_tool_args: true,
        },
    }];

pub fn find_custom_endpoint_preset(id: &str) -> Option<&'static CustomEndpointPresetInfo> {
    BUILTIN_CUSTOM_ENDPOINT_PRESETS
        .iter()
        .find(|preset| preset.id == id)
}

/// Validates a custom endpoint ID (`[a-z0-9-]`, length `1..=32`, starts/ends alphanumeric, no `--`).
///
/// Guaranteeing zero `"--"` and zero `"~"` makes `custom--<endpoint_id>--<escaped_upstream>[~e<effort>]`
/// unambiguous and bijective even when `<upstream_model>` contains `--` or `~`.
pub fn validate_custom_endpoint_id(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty() || raw.len() > MAX_CUSTOM_ENDPOINT_ID_LEN {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.id".to_string(),
            reason: format!("must be between 1 and {MAX_CUSTOM_ENDPOINT_ID_LEN} characters"),
        });
    }
    let bytes = raw.as_bytes();
    if !bytes
        .iter()
        .all(|b| matches!(*b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.id".to_string(),
            reason: "must contain only lowercase ASCII letters, digits, or '-'".to_string(),
        });
    }
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.id".to_string(),
            reason: "must start and end with a lowercase ASCII letter or digit".to_string(),
        });
    }
    if raw.contains("--") {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.id".to_string(),
            reason: "must not contain '--'".to_string(),
        });
    }
    Ok(raw.to_string())
}

/// Validates custom model ID syntax without calling routing slug encoding (preventing recursion
/// inside `validate_routing_upstream`).
pub(crate) fn validate_custom_model_syntax(raw: &str) -> Result<String, CoreError> {
    if !is_printable_ascii_with_space(raw.as_bytes()) {
        return Err(CoreError::InvalidModel {
            reason: "custom model ID must contain only printable ASCII characters".to_string(),
        });
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() || trimmed.len() > MAX_CUSTOM_MODEL_ID_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "custom model ID must be between 1 and {MAX_CUSTOM_MODEL_ID_LEN} characters"
            ),
        });
    }
    if !trimmed.bytes().all(|b| (0x21..=0x7E).contains(&b))
        || trimmed == "."
        || trimmed.contains("..")
        || trimmed.contains(['\\', '?', '#', '%', ';'])
    {
        return Err(CoreError::InvalidModel {
            reason:
                "custom model ID must be printable non-whitespace ASCII free of '..', '\\', '?', '#', '%', and ';'"
                    .to_string(),
        });
    }
    Ok(trimmed.to_string())
}

/// Validates a custom endpoint model ID (trimmed non-empty, `1..=128`, printable non-whitespace
/// ASCII free of `..`/`\`/`?`/`#`/`%`/`;`, and encodable within [`MAX_ROUTING_SLUG_LEN`]).
pub fn validate_custom_model_id(raw: &str) -> Result<String, CoreError> {
    let trimmed = validate_custom_model_syntax(raw)?;
    try_encode_routing_slug(&CanonicalModelRef::custom("a", &trimmed), None).map_err(|err| {
        CoreError::InvalidModel {
            reason: err.to_string(),
        }
    })?;
    Ok(trimmed)
}

/// Verifies that `custom--<endpoint_id>--<escaped_model>` fits within [`MAX_ROUTING_SLUG_LEN`].
pub fn validate_custom_endpoint_model_slug(
    endpoint_id: &str,
    model_id: &str,
) -> Result<(), CoreError> {
    try_encode_routing_slug(&CanonicalModelRef::custom(endpoint_id, model_id), None).map_err(
        |err| CoreError::InvalidModel {
            reason: format!(
                "custom model routing slug exceeds {MAX_ROUTING_SLUG_LEN} bytes: {err}"
            ),
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
