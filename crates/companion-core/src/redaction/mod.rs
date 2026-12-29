use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{
    CloudCodeConfig, CustomManualModelConfig, CustomModelMetadata, DEFAULT_CODEX_BASE_URL,
    DEFAULT_OLLAMA_BASE_URL, DEFAULT_OPENROUTER_BASE_URL, DEFAULT_TIMEOUT_SECS, ProxyConfig,
};
use crate::custom_endpoints::ChatCompletionCapabilities;
use crate::models::{
    DEFAULT_CODEX_MODEL, DEFAULT_OLLAMA_LOCAL_BASE_URL, DEFAULT_OLLAMA_MODEL,
    default_enabled_codex_models, default_enabled_gemini_models, default_enabled_ollama_models,
    default_enabled_openrouter_models,
};
use crate::validation::is_placeholder_api_key;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedGeminiConfig {
    pub base_url: String,
    pub default_model: String,
    #[serde(default = "default_enabled_gemini_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
    pub api_key_configured: bool,
    pub api_key_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedCodexConfig {
    pub base_url: String,
    pub default_model: String,
    #[serde(default = "default_enabled_codex_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
    pub authenticated: bool,
    pub account_hint: Option<String>,
    pub plan_type: Option<String>,
    pub expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_window: Option<u64>,
}

impl Default for RedactedCodexConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_CODEX_BASE_URL.to_string(),
            default_model: DEFAULT_CODEX_MODEL.to_string(),
            enabled_models: default_enabled_codex_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            authenticated: false,
            account_hint: None,
            plan_type: None,
            expires_at_ms: None,
            compaction_window: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedOllamaConfig {
    pub base_url: String,
    pub default_model: String,
    #[serde(default = "default_enabled_ollama_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
    pub api_key_configured: bool,
    pub api_key_hint: Option<String>,
}

impl Default for RedactedOllamaConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            default_model: DEFAULT_OLLAMA_MODEL.to_string(),
            enabled_models: default_enabled_ollama_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            api_key_configured: false,
            api_key_hint: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedOpenRouterConfig {
    pub base_url: String,
    pub api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_hint: Option<String>,
    #[serde(default = "default_enabled_openrouter_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zdr_only: bool,
}

impl Default for RedactedOpenRouterConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OPENROUTER_BASE_URL.to_string(),
            api_key_configured: false,
            api_key_hint: None,
            enabled_models: default_enabled_openrouter_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            zdr_only: false,
        }
    }
}

impl RedactedOpenRouterConfig {
    pub fn is_default(&self) -> bool {
        !self.api_key_configured
            && self.api_key_hint.is_none()
            && self.base_url == DEFAULT_OPENROUTER_BASE_URL
            && self.enabled_models == default_enabled_openrouter_models()
            && self.timeout_secs == DEFAULT_TIMEOUT_SECS
            && !self.zdr_only
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedOpenCodeGoConfig {
    pub base_url: String,
    #[serde(default = "crate::opencode_go::default_enabled_opencode_go_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
}

impl Default for RedactedOpenCodeGoConfig {
    fn default() -> Self {
        Self {
            base_url: crate::opencode_go::DEFAULT_OPENCODE_GO_BASE_URL.to_string(),
            enabled_models: crate::opencode_go::default_enabled_opencode_go_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedOllamaLocalConfig {
    pub enabled: bool,
    pub base_url: String,
    #[serde(default)]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u64>,
}

impl Default for RedactedOllamaLocalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: DEFAULT_OLLAMA_LOCAL_BASE_URL.to_string(),
            enabled_models: Vec::new(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            num_ctx: None,
        }
    }
}

impl RedactedOllamaLocalConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn default_custom_session_id_header() -> String {
    crate::custom_endpoints::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedCustomEndpointConfig {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_models: Vec<CustomManualModelConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_metadata: BTreeMap<String, CustomModelMetadata>,
    pub timeout_secs: u64,
    #[serde(default = "default_custom_session_id_header")]
    pub session_id_header: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<ChatCompletionCapabilities>,
    pub api_key_configured: bool,
    pub api_key_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedProvidersConfig {
    pub gemini: RedactedGeminiConfig,
    #[serde(default)]
    pub codex: RedactedCodexConfig,
    #[serde(default)]
    pub ollama: RedactedOllamaConfig,
    #[serde(default, skip_serializing_if = "RedactedOllamaLocalConfig::is_default")]
    pub ollama_local: RedactedOllamaLocalConfig,
    #[serde(default, skip_serializing_if = "RedactedOpenRouterConfig::is_default")]
    pub openrouter: RedactedOpenRouterConfig,
    #[serde(default)]
    pub opencode_go: RedactedOpenCodeGoConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_endpoints: Vec<RedactedCustomEndpointConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedConfig {
    pub schema_version: u32,
    pub proxy: ProxyConfig,
    pub cloudcode: CloudCodeConfig,
    pub providers: RedactedProvidersConfig,
    #[serde(default)]
    pub launcher_auto_start: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_for_updates: Option<bool>,
}

pub fn mask_api_key(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() >= 12 {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{prefix}...{suffix}")
    } else {
        "****".to_string()
    }
}

pub fn api_key_hint(key: Option<&str>) -> Option<String> {
    key.map(str::trim)
        .filter(|trimmed| !trimmed.is_empty() && !is_placeholder_api_key(trimmed))
        .map(mask_api_key)
}

/// Masks a ChatGPT account ID to a short non-identifying suffix (`...wxyz` for `len >= 8`,
/// `"****"` for shorter non-empty IDs, `""` for blank input).
pub fn mask_account_id(account_id: &str) -> String {
    let chars: Vec<char> = account_id.trim().chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() >= 8 {
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("...{suffix}")
    } else {
        "****".to_string()
    }
}

#[cfg(test)]
mod tests;
