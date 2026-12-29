use std::path::PathBuf;

use serde::Deserialize;

use crate::models::{
    DEFAULT_CODEX_MODEL, DEFAULT_GEMINI_MODEL, DEFAULT_OLLAMA_MODEL, default_enabled_codex_models,
    default_enabled_gemini_models, default_enabled_ollama_models,
    default_enabled_openrouter_models,
};

use super::ollama_local::RawOllamaLocalConfig;
use super::{
    CURRENT_SCHEMA_VERSION, CustomEndpointConfig, DEFAULT_CLOUDCODE_UPSTREAM_URL,
    DEFAULT_CODEX_BASE_URL, DEFAULT_GEMINI_BASE_URL, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT,
    DEFAULT_OLLAMA_BASE_URL, DEFAULT_OPENROUTER_BASE_URL, DEFAULT_TIMEOUT_SECS, OpenCodeGoConfig,
};

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawProxyConfig {
    pub(super) host: String,
    pub(super) port: u16,
}

impl Default for RawProxyConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_LISTEN_HOST.to_string(),
            port: DEFAULT_LISTEN_PORT,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawCloudCodeConfig {
    pub(super) upstream: String,
}

impl Default for RawCloudCodeConfig {
    fn default() -> Self {
        Self {
            upstream: DEFAULT_CLOUDCODE_UPSTREAM_URL.to_string(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawGeminiConfig {
    pub(super) base_url: String,
    pub(super) default_model: String,
    pub(super) enabled_models: Vec<String>,
    pub(super) timeout_secs: u64,
}

impl Default for RawGeminiConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            default_model: DEFAULT_GEMINI_MODEL.to_string(),
            enabled_models: default_enabled_gemini_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawCodexConfig {
    pub(super) base_url: String,
    pub(super) default_model: String,
    pub(super) enabled_models: Vec<String>,
    pub(super) timeout_secs: u64,
    pub(super) compaction_window: Option<u64>,
}

impl Default for RawCodexConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_CODEX_BASE_URL.to_string(),
            default_model: DEFAULT_CODEX_MODEL.to_string(),
            enabled_models: default_enabled_codex_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            compaction_window: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawOllamaConfig {
    pub(super) base_url: String,
    pub(super) default_model: String,
    pub(super) enabled_models: Vec<String>,
    pub(super) timeout_secs: u64,
}

impl Default for RawOllamaConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            default_model: DEFAULT_OLLAMA_MODEL.to_string(),
            enabled_models: default_enabled_ollama_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawOpenRouterConfig {
    pub(super) base_url: String,
    pub(super) enabled_models: Vec<String>,
    pub(super) timeout_secs: u64,
    pub(super) zdr_only: bool,
}

impl Default for RawOpenRouterConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OPENROUTER_BASE_URL.to_string(),
            enabled_models: default_enabled_openrouter_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            zdr_only: false,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct RawProvidersConfig {
    pub(super) gemini: RawGeminiConfig,
    pub(super) codex: RawCodexConfig,
    pub(super) ollama: RawOllamaConfig,
    pub(super) ollama_local: RawOllamaLocalConfig,
    pub(super) openrouter: RawOpenRouterConfig,
    pub(super) opencode_go: OpenCodeGoConfig,
    pub(super) custom_endpoints: Vec<CustomEndpointConfig>,
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct RawConfig {
    pub(super) schema_version: u32,
    pub(super) proxy: RawProxyConfig,
    pub(super) cloudcode: RawCloudCodeConfig,
    pub(super) providers: RawProvidersConfig,
    pub(super) usage_dir: Option<PathBuf>,
    pub(super) launcher_auto_start: Option<bool>,
    pub(super) check_for_updates: Option<bool>,
}

impl Default for RawConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            proxy: RawProxyConfig::default(),
            cloudcode: RawCloudCodeConfig::default(),
            providers: RawProvidersConfig::default(),
            usage_dir: None,
            launcher_auto_start: None,
            check_for_updates: None,
        }
    }
}
