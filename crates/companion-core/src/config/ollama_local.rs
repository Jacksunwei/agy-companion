use serde::{Deserialize, Serialize};

use crate::models::DEFAULT_OLLAMA_LOCAL_BASE_URL;

use super::DEFAULT_TIMEOUT_SECS;

fn default_ollama_local_base_url() -> String {
    DEFAULT_OLLAMA_LOCAL_BASE_URL.to_string()
}

fn is_default_ollama_local_base_url(url: &str) -> bool {
    url == DEFAULT_OLLAMA_LOCAL_BASE_URL
}

fn default_ollama_local_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn is_default_ollama_local_timeout_secs(secs: &u64) -> bool {
    *secs == DEFAULT_TIMEOUT_SECS
}

/// Configuration for a local Ollama daemon (`http://127.0.0.1:11434` by default).
///
/// Keyless by default (no file in `auth/`). Omitted from `config.json` when still at default
/// values so existing configs stay byte-identical and older binaries remain compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OllamaLocalConfig {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enabled: bool,
    #[serde(
        default = "default_ollama_local_base_url",
        skip_serializing_if = "is_default_ollama_local_base_url"
    )]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_models: Vec<String>,
    #[serde(
        default = "default_ollama_local_timeout_secs",
        skip_serializing_if = "is_default_ollama_local_timeout_secs"
    )]
    pub timeout_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u64>,
}

impl Default for OllamaLocalConfig {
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

impl OllamaLocalConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OllamaLocalConfigPatch {
    pub enabled: Option<bool>,
    pub base_url: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
    pub num_ctx: Option<Option<u64>>,
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawOllamaLocalConfig {
    pub(super) enabled: bool,
    pub(super) base_url: String,
    pub(super) enabled_models: Vec<String>,
    pub(super) timeout_secs: u64,
    pub(super) num_ctx: Option<u64>,
}

impl Default for RawOllamaLocalConfig {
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
