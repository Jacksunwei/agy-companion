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
pub const DEFAULT_CUSTOM_SESSION_ID_HEADER: &str = "x-session-id";
pub const MAX_CUSTOM_SESSION_ID_HEADER_LEN: usize = 64;
pub const CUSTOM_ENDPOINT_AUTH_PREFIX: &str = "custom-";
pub const CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION: u32 = 1;

/// Returns the flat auth filename (`custom-<endpoint_id>.json`) inside `auth/`.
pub fn custom_endpoint_auth_filename(endpoint_id: &str) -> Result<String, CoreError> {
    let clean = validate_custom_endpoint_id(endpoint_id)?;
    Ok(format!("{CUSTOM_ENDPOINT_AUTH_PREFIX}{clean}.json"))
}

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

/// Built-in provider display names reserved so Antigravity Model Picker `(<Name>)` suffixes
/// never collide with first-party providers.
pub const RESERVED_CUSTOM_ENDPOINT_NAMES: &[&str] = &[
    "AI Studio",
    "Codex",
    "Ollama",
    "Ollama Local",
    "OpenRouter",
    "OpenCode Go",
];

pub fn is_reserved_custom_endpoint_name(raw: &str) -> bool {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    RESERVED_CUSTOM_ENDPOINT_NAMES
        .iter()
        .any(|reserved| collapsed.eq_ignore_ascii_case(reserved))
}

/// Derives a canonical endpoint ID slug from `name` (lowercase ASCII `[a-z0-9-]`, runs of
/// non-alphanumeric chars collapsed to a single `-`, trimmed, max `MAX_CUSTOM_ENDPOINT_ID_LEN`).
///
/// Rejects names with no ASCII alphanumeric characters and never appends `-2`/`-3` suffixes.
pub fn derive_custom_endpoint_id(name: &str) -> Result<String, CoreError> {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in name.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.len() > MAX_CUSTOM_ENDPOINT_ID_LEN {
        slug.truncate(MAX_CUSTOM_ENDPOINT_ID_LEN);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    if slug.is_empty() {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.name".to_string(),
            reason: "must contain at least one ASCII letter or digit".to_string(),
        });
    }
    validate_custom_endpoint_id(&slug)
}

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

const FORBIDDEN_SESSION_ID_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "cookie",
    "set-cookie",
    "x-goog-api-key",
    "x-api-key",
    "accept-encoding",
    "te",
    "trailer",
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
];

/// Validates a custom endpoint session ID HTTP header name.
/// Empty (after trimming) disables emitting a session header (`Ok("")`).
/// Otherwise returns the lowercased ASCII `[a-z0-9-]` name (`1..=64`), rejecting security and
/// hop-by-hop headers.
pub fn validate_custom_session_id_header(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.session_id_header".to_string(),
            reason: "must not contain control characters".to_string(),
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > MAX_CUSTOM_SESSION_ID_HEADER_LEN {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.session_id_header".to_string(),
            reason: format!("must not exceed {MAX_CUSTOM_SESSION_ID_HEADER_LEN} characters"),
        });
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.session_id_header".to_string(),
            reason: "must contain only ASCII letters, digits, and '-'".to_string(),
        });
    }
    let lower = trimmed.to_ascii_lowercase();
    if FORBIDDEN_SESSION_ID_HEADERS.contains(&lower.as_str()) {
        return Err(CoreError::InvalidField {
            field: "custom_endpoints.session_id_header".to_string(),
            reason: format!("header '{lower}' is forbidden"),
        });
    }
    Ok(lower)
}

#[cfg(test)]
mod tests;
