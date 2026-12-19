use std::fmt;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

mod agents;
mod ollama_local;

pub(crate) use agents::validate_agent_token;
pub use agents::{
    AgentHarnessConfig, AgentHarnessConfigPatch, AgentMode, AgentProviderId, AgentProvidersConfig,
    AgentProvidersConfigPatch, MAX_AGENT_EFFORT_LEN, MAX_AGENT_MODEL_LEN,
};
use ollama_local::RawOllamaLocalConfig;
pub use ollama_local::{OllamaLocalConfig, OllamaLocalConfigPatch};

use crate::auth::{
    CodexCredentials, GeminiCredentials, GrokBuildCredentials, OllamaCredentials,
    OpenRouterCredentials,
};
use crate::fs_safe::{self, FsError, SymlinkPolicy};
pub use crate::models::DEFAULT_OLLAMA_LOCAL_BASE_URL;
use crate::models::{
    DEFAULT_CODEX_MODEL, DEFAULT_GEMINI_MODEL, DEFAULT_OLLAMA_MODEL,
    MAX_OLLAMA_LOCAL_ENABLED_MODELS, default_enabled_codex_models, default_enabled_gemini_models,
    default_enabled_ollama_models, default_enabled_openrouter_models,
    normalize_enabled_codex_models, normalize_enabled_gemini_models,
    normalize_enabled_ollama_local_models, normalize_enabled_ollama_models,
    normalize_enabled_openrouter_models, normalize_ollama_config_model_id, validate_codex_model,
    validate_gemini_model, validate_ollama_local_model_id, validate_ollama_local_num_ctx,
    validate_ollama_model, validate_openrouter_config_model_id,
};
use crate::redaction::{
    RedactedAgentHarnessConfig, RedactedAgentProvidersConfig, RedactedCodexConfig, RedactedConfig,
    RedactedGeminiConfig, RedactedGrokBuildConfig, RedactedOllamaConfig, RedactedOllamaLocalConfig,
    RedactedOpenCodeGoConfig, RedactedOpenRouterConfig, RedactedProvidersConfig, api_key_hint,
};
use crate::validation::{validate_trimmed_ascii_field, validate_upstream_url};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_LISTEN_HOST: &str = "127.0.0.1";
pub const DEFAULT_LISTEN_PORT: u16 = 24141;
pub const DEFAULT_LISTEN_PORT_NONZERO: NonZeroU16 =
    NonZeroU16::new(DEFAULT_LISTEN_PORT).expect("DEFAULT_LISTEN_PORT is non-zero");
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub const DEFAULT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub const DEFAULT_OLLAMA_BASE_URL: &str = "https://ollama.com";
pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const MAX_OPENROUTER_ENABLED_MODELS: usize = crate::models::MAX_OPENROUTER_ENABLED_MODELS;
pub const CLOUDCODE_DAILY_UPSTREAM_URL: &str = "https://daily-cloudcode-pa.googleapis.com";
pub const CLOUDCODE_PROD_UPSTREAM_URL: &str = "https://cloudcode-pa.googleapis.com";
pub const DEFAULT_CLOUDCODE_UPSTREAM_URL: &str = "auto";
pub const DEFAULT_TIMEOUT_SECS: u64 = 900;
pub const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;
pub const CONFIG_PATH_ENV_VAR: &str = "AGY_COMPANION_CONFIG";
pub(crate) const XDG_CONFIG_HOME_ENV_VAR: &str = "XDG_CONFIG_HOME";
pub(crate) const XDG_DATA_HOME_ENV_VAR: &str = "XDG_DATA_HOME";

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("unsupported config schema version {found} (supported: {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    #[error("unsupported auth schema version {found} (supported: {supported})")]
    UnsupportedAuthSchemaVersion { found: u32, supported: u32 },
    #[error("invalid listen host '{host}': only 127.0.0.1 and localhost are allowed")]
    InvalidListenHost { host: String },
    #[error("invalid listen port: port must be greater than 0")]
    InvalidListenPort,
    #[error("invalid timeout: timeout_secs must be greater than 0")]
    InvalidTimeout,
    #[error("invalid default model: {reason}")]
    InvalidModel { reason: String },
    #[error(
        "invalid gemini.api_key: must contain only printable ASCII characters without internal spaces or control characters"
    )]
    InvalidApiKey,
    #[error(
        "invalid Antigravity CSRF token: must be 1..=512 printable ASCII bytes without whitespace or control characters"
    )]
    InvalidCsrfToken,
    #[error("invalid Antigravity LS endpoint: {reason}")]
    InvalidLsEndpoint { reason: String },
    #[error(
        "api_key cannot be set to the internal proxy placeholder ('agy-companion-local'); enter a real Gemini API key"
    )]
    PlaceholderApiKey,
    #[error("{field} {reason}")]
    InvalidField { field: String, reason: String },
    #[error("invalid upstream base URL: {reason}")]
    InvalidBaseUrl { reason: String },
    #[error("invalid path: {reason}")]
    InvalidPath { reason: String },
    #[error(transparent)]
    Fs(#[from] FsError),
    #[error("unable to determine user home directory")]
    HomeDirUnavailable,
    #[error("failed to parse config file '{path}' at line {line}, column {column}")]
    ParseConfig {
        path: PathBuf,
        line: usize,
        column: usize,
    },
    #[error("failed to serialize config: {reason}")]
    SerializeConfig { reason: String },
    #[error("failed to parse auth file '{path}' at line {line}, column {column}")]
    ParseAuth {
        path: PathBuf,
        line: usize,
        column: usize,
    },
    #[error("invalid auth credentials: {reason}")]
    InvalidAuthCredentials { reason: String },
    #[error("failed to serialize auth credentials: {reason}")]
    SerializeAuth { reason: String },
    #[error("usage database error at '{path}': {reason}")]
    UsageDatabase { path: PathBuf, reason: String },
    #[error("corrupted integration markers in '{path}': {reason}")]
    CorruptedMarkers { path: PathBuf, reason: String },
    #[error("unsupported shell '{shell}': expected zsh, bash, or fish")]
    InvalidShell { shell: String },
    #[error("I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoopbackHost {
    #[default]
    Ipv4Loopback,
    Localhost,
}

impl LoopbackHost {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ipv4Loopback => "127.0.0.1",
            Self::Localhost => "localhost",
        }
    }
}

impl fmt::Display for LoopbackHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LoopbackHost {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "127.0.0.1" => Ok(Self::Ipv4Loopback),
            "localhost" => Ok(Self::Localhost),
            _ => Err(CoreError::InvalidListenHost {
                host: s.to_string(),
            }),
        }
    }
}

impl Serialize for LoopbackHost {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for LoopbackHost {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse::<Self>().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    pub host: LoopbackHost,
    pub port: NonZeroU16,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            host: LoopbackHost::Ipv4Loopback,
            port: DEFAULT_LISTEN_PORT_NONZERO,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CloudCodeUpstream {
    #[default]
    Auto,
    Fixed(String),
}

impl CloudCodeUpstream {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        if raw == DEFAULT_CLOUDCODE_UPSTREAM_URL {
            return Ok(Self::Auto);
        }
        validate_upstream_url(raw)?;
        Ok(Self::Fixed(raw.to_string()))
    }

    pub const fn mode_label(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fixed(_) => "fixed",
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Auto => DEFAULT_CLOUDCODE_UPSTREAM_URL,
            Self::Fixed(url) => url.as_str(),
        }
    }

    pub fn fixed_url(&self) -> Option<&str> {
        match self {
            Self::Auto => None,
            Self::Fixed(url) => Some(url.as_str()),
        }
    }

    pub const fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }
}

impl fmt::Display for CloudCodeUpstream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CloudCodeUpstream {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for CloudCodeUpstream {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CloudCodeUpstream {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudCodeConfig {
    pub upstream: CloudCodeUpstream,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeminiConfig {
    pub base_url: String,
    pub default_model: String,
    #[serde(default = "default_enabled_gemini_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            default_model: DEFAULT_GEMINI_MODEL.to_string(),
            enabled_models: default_enabled_gemini_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexConfig {
    pub base_url: String,
    pub default_model: String,
    #[serde(default = "default_enabled_codex_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_CODEX_BASE_URL.to_string(),
            default_model: DEFAULT_CODEX_MODEL.to_string(),
            enabled_models: default_enabled_codex_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OllamaConfig {
    pub base_url: String,
    pub default_model: String,
    #[serde(default = "default_enabled_ollama_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
            default_model: DEFAULT_OLLAMA_MODEL.to_string(),
            enabled_models: default_enabled_ollama_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

fn default_openrouter_base_url() -> String {
    DEFAULT_OPENROUTER_BASE_URL.to_string()
}

fn is_default_openrouter_base_url(url: &str) -> bool {
    url == DEFAULT_OPENROUTER_BASE_URL
}

fn is_default_enabled_openrouter_models(models: &[String]) -> bool {
    models == default_enabled_openrouter_models().as_slice()
}

fn default_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn is_default_timeout_secs(secs: &u64) -> bool {
    *secs == DEFAULT_TIMEOUT_SECS
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenRouterConfig {
    #[serde(
        default = "default_openrouter_base_url",
        skip_serializing_if = "is_default_openrouter_base_url"
    )]
    pub base_url: String,
    #[serde(
        default = "default_enabled_openrouter_models",
        skip_serializing_if = "is_default_enabled_openrouter_models"
    )]
    pub enabled_models: Vec<String>,
    #[serde(
        default = "default_timeout_secs",
        skip_serializing_if = "is_default_timeout_secs"
    )]
    pub timeout_secs: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zdr_only: bool,
}

impl Default for OpenRouterConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OPENROUTER_BASE_URL.to_string(),
            enabled_models: default_enabled_openrouter_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            zdr_only: false,
        }
    }
}

impl OpenRouterConfig {
    pub fn is_default(&self) -> bool {
        self.base_url == DEFAULT_OPENROUTER_BASE_URL
            && self.enabled_models == default_enabled_openrouter_models()
            && self.timeout_secs == DEFAULT_TIMEOUT_SECS
            && !self.zdr_only
    }
}

/// OpenCode Go subscription (`https://opencode.ai/inference/go`). `enabled_models` holds bare
/// upstream IDs; Antigravity sees them as `ocgo-<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenCodeGoConfig {
    pub base_url: String,
    #[serde(default = "crate::opencode_go::default_enabled_opencode_go_models")]
    pub enabled_models: Vec<String>,
    pub timeout_secs: u64,
}

impl Default for OpenCodeGoConfig {
    fn default() -> Self {
        Self {
            base_url: crate::opencode_go::DEFAULT_OPENCODE_GO_BASE_URL.to_string(),
            enabled_models: crate::opencode_go::default_enabled_opencode_go_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

impl OpenCodeGoConfig {
    /// Default settings are not written to `config.json`, so older binaries (which reject
    /// unknown keys) can still read a config that never customized OpenCode Go.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvidersConfig {
    pub gemini: GeminiConfig,
    pub codex: CodexConfig,
    pub ollama: OllamaConfig,
    #[serde(default, skip_serializing_if = "OllamaLocalConfig::is_default")]
    pub ollama_local: OllamaLocalConfig,
    #[serde(default, skip_serializing_if = "OpenRouterConfig::is_default")]
    pub openrouter: OpenRouterConfig,
    #[serde(default, skip_serializing_if = "OpenCodeGoConfig::is_default")]
    pub opencode_go: OpenCodeGoConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub schema_version: u32,
    pub proxy: ProxyConfig,
    pub cloudcode: CloudCodeConfig,
    pub providers: ProvidersConfig,
    #[serde(default, skip_serializing_if = "AgentProvidersConfig::is_default")]
    pub agent_providers: AgentProvidersConfig,
    pub usage_dir: Option<PathBuf>,
    #[serde(default)]
    pub launcher_auto_start: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_for_updates: Option<bool>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            proxy: ProxyConfig::default(),
            cloudcode: CloudCodeConfig::default(),
            providers: ProvidersConfig::default(),
            agent_providers: AgentProvidersConfig::default(),
            usage_dir: None,
            launcher_auto_start: None,
            check_for_updates: None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyPatch {
    Clear,
    Set(String),
}

impl fmt::Debug for ApiKeyPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clear => f.write_str("ApiKeyPatch::Clear"),
            Self::Set(raw) => f
                .debug_tuple("ApiKeyPatch::Set")
                .field(&api_key_hint(Some(raw)))
                .finish(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyConfigPatch {
    pub host: Option<String>,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloudCodeConfigPatch {
    pub upstream: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GeminiConfigPatch {
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexConfigPatch {
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OllamaConfigPatch {
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenRouterConfigPatch {
    pub base_url: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
    pub zdr_only: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvidersConfigPatch {
    pub gemini: Option<GeminiConfigPatch>,
    pub codex: Option<CodexConfigPatch>,
    pub ollama: Option<OllamaConfigPatch>,
    pub ollama_local: Option<OllamaLocalConfigPatch>,
    pub openrouter: Option<OpenRouterConfigPatch>,
    pub opencode_go: Option<OpenCodeGoConfigPatch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenCodeGoConfigPatch {
    pub base_url: Option<String>,
    pub enabled_models: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigPatch {
    pub proxy: Option<ProxyConfigPatch>,
    pub cloudcode: Option<CloudCodeConfigPatch>,
    pub providers: Option<ProvidersConfigPatch>,
    pub launcher_auto_start: Option<Option<bool>>,
    pub check_for_updates: Option<Option<bool>>,
}

#[derive(Deserialize)]
#[serde(default)]
struct RawProxyConfig {
    host: String,
    port: u16,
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
struct RawCloudCodeConfig {
    upstream: String,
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
struct RawGeminiConfig {
    base_url: String,
    default_model: String,
    enabled_models: Vec<String>,
    timeout_secs: u64,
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
struct RawCodexConfig {
    base_url: String,
    default_model: String,
    enabled_models: Vec<String>,
    timeout_secs: u64,
}

impl Default for RawCodexConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_CODEX_BASE_URL.to_string(),
            default_model: DEFAULT_CODEX_MODEL.to_string(),
            enabled_models: default_enabled_codex_models(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct RawOllamaConfig {
    base_url: String,
    default_model: String,
    enabled_models: Vec<String>,
    timeout_secs: u64,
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
struct RawOpenRouterConfig {
    base_url: String,
    enabled_models: Vec<String>,
    timeout_secs: u64,
    zdr_only: bool,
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
struct RawProvidersConfig {
    gemini: RawGeminiConfig,
    codex: RawCodexConfig,
    ollama: RawOllamaConfig,
    ollama_local: RawOllamaLocalConfig,
    openrouter: RawOpenRouterConfig,
    opencode_go: OpenCodeGoConfig,
}

#[derive(Deserialize)]
#[serde(default)]
struct RawConfig {
    schema_version: u32,
    proxy: RawProxyConfig,
    cloudcode: RawCloudCodeConfig,
    providers: RawProvidersConfig,
    agent_providers: AgentProvidersConfig,
    usage_dir: Option<PathBuf>,
    launcher_auto_start: Option<bool>,
    check_for_updates: Option<bool>,
}

impl Default for RawConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            proxy: RawProxyConfig::default(),
            cloudcode: RawCloudCodeConfig::default(),
            providers: RawProvidersConfig::default(),
            agent_providers: AgentProvidersConfig::default(),
            usage_dir: None,
            launcher_auto_start: None,
            check_for_updates: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum TargetPlatform {
    Unix,
    Windows,
}

impl TargetPlatform {
    pub(crate) const fn current() -> Self {
        #[cfg(windows)]
        {
            Self::Windows
        }
        #[cfg(not(windows))]
        {
            Self::Unix
        }
    }
}

fn is_windows_drive_rooted(raw: &str, allow_forward_slash: bool) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || (allow_forward_slash && bytes[2] == b'/'))
}

fn is_windows_absolute(raw: &str) -> bool {
    if is_windows_drive_rooted(raw, true) {
        return true;
    }

    if let Some(verbatim_rest) = raw.strip_prefix(r"\\?\") {
        if verbatim_rest
            .as_bytes()
            .get(..4)
            .is_some_and(|prefix| prefix[..3].eq_ignore_ascii_case(b"UNC") && prefix[3] == b'\\')
        {
            let mut parts = verbatim_rest[4..].split('\\');
            let server = parts.next().unwrap_or("").trim();
            let share = parts.next().unwrap_or("").trim();
            return !server.is_empty()
                && !matches!(server, "." | "?")
                && !share.is_empty()
                && !matches!(share, "." | "?");
        }
        return is_windows_drive_rooted(verbatim_rest, false);
    }

    if let Some(unc_rest) = raw.strip_prefix(r"\\").or_else(|| raw.strip_prefix("//")) {
        let mut parts = unc_rest.split(['\\', '/']);
        let server = parts.next().unwrap_or("").trim();
        let share = parts.next().unwrap_or("").trim();
        return !server.is_empty()
            && !matches!(server, "." | "?")
            && !share.is_empty()
            && !matches!(share, "." | "?");
    }

    false
}

fn is_absolute_for_platform(raw: &str, platform: TargetPlatform) -> bool {
    match platform {
        TargetPlatform::Unix => raw.starts_with('/'),
        TargetPlatform::Windows => is_windows_absolute(raw),
    }
}

fn strip_optional_drive_prefix(segment: &str) -> &str {
    let bytes = segment.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &segment[2..]
    } else {
        segment
    }
}

fn has_parent_dir_traversal(raw: &str, platform: TargetPlatform) -> bool {
    match platform {
        TargetPlatform::Unix => raw.split('/').any(|seg| seg == ".."),
        TargetPlatform::Windows => raw
            .split(['/', '\\'])
            .any(|seg| strip_optional_drive_prefix(seg) == ".."),
    }
}

fn is_non_empty_dir(dir: &Path) -> bool {
    !dir.as_os_str().is_empty() && !dir.to_str().is_some_and(|s| s.trim().is_empty())
}

fn validate_platform_dir(dir: &Path, platform: TargetPlatform) -> Result<(), CoreError> {
    fs_safe::validate_path(dir)?;
    if dir
        .to_str()
        .is_some_and(|raw| has_parent_dir_traversal(raw, platform))
    {
        return Err(FsError::ParentDirTraversal.into());
    }
    Ok(())
}

pub(crate) fn resolve_xdg_base(
    xdg_env: Option<&str>,
    platform: TargetPlatform,
) -> Result<Option<PathBuf>, CoreError> {
    let Some(raw) = xdg_env else {
        return Ok(None);
    };

    if raw.trim().is_empty() {
        return Ok(None);
    }

    if raw.contains('\0') {
        return Err(FsError::ContainsNul.into());
    }

    if has_parent_dir_traversal(raw, platform) {
        return Err(FsError::ParentDirTraversal.into());
    }

    if !is_absolute_for_platform(raw, platform) {
        return Ok(None);
    }

    let candidate = PathBuf::from(raw);
    fs_safe::validate_path(&candidate)?;
    Ok(Some(candidate))
}

fn resolve_config_path_for_platform(
    env_override: Option<&str>,
    xdg_config_home: Option<&str>,
    platform_config_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    if let Some(raw_override) = env_override {
        let trimmed = raw_override.trim();
        if !trimmed.is_empty() {
            if trimmed.contains('\0') {
                return Err(FsError::ContainsNul.into());
            }
            if has_parent_dir_traversal(trimmed, platform) {
                return Err(FsError::ParentDirTraversal.into());
            }
            let path = PathBuf::from(trimmed);
            fs_safe::validate_path(&path)?;
            return Ok(path);
        }
    }

    if let Some(xdg_base) = resolve_xdg_base(xdg_config_home, platform)? {
        return Ok(xdg_base.join("agy-companion").join("config.json"));
    }

    match platform {
        TargetPlatform::Windows => {
            if let Some(config_dir) = platform_config_dir.filter(|dir| is_non_empty_dir(dir)) {
                validate_platform_dir(&config_dir, platform)?;
                return Ok(config_dir.join("agy-companion").join("config.json"));
            }
        }
        TargetPlatform::Unix => {}
    }

    let home_dir = home
        .filter(|dir| is_non_empty_dir(dir))
        .ok_or(CoreError::HomeDirUnavailable)?;
    validate_platform_dir(&home_dir, platform)?;
    Ok(home_dir
        .join(".config")
        .join("agy-companion")
        .join("config.json"))
}

fn resolve_data_dir_for_platform(
    xdg_data_home: Option<&str>,
    platform_data_local_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    if let Some(xdg_base) = resolve_xdg_base(xdg_data_home, platform)? {
        return Ok(xdg_base.join("agy-companion"));
    }

    match platform {
        TargetPlatform::Windows => {
            if let Some(data_local_dir) =
                platform_data_local_dir.filter(|dir| is_non_empty_dir(dir))
            {
                validate_platform_dir(&data_local_dir, platform)?;
                return Ok(data_local_dir.join("agy-companion"));
            }
        }
        TargetPlatform::Unix => {}
    }

    let home_dir = home
        .filter(|dir| is_non_empty_dir(dir))
        .ok_or(CoreError::HomeDirUnavailable)?;
    validate_platform_dir(&home_dir, platform)?;
    Ok(home_dir.join(".local").join("share").join("agy-companion"))
}

#[cfg(test)]
fn resolve_usage_dir_for_platform(
    xdg_data_home: Option<&str>,
    platform_data_local_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    Ok(
        resolve_data_dir_for_platform(xdg_data_home, platform_data_local_dir, home, platform)?
            .join("usage"),
    )
}

fn resolve_plugins_dir_for_platform(
    home: Option<PathBuf>,
    platform: TargetPlatform,
) -> Result<PathBuf, CoreError> {
    let home_dir = home
        .filter(|dir| is_non_empty_dir(dir))
        .ok_or(CoreError::HomeDirUnavailable)?;
    validate_platform_dir(&home_dir, platform)?;
    Ok(home_dir.join(".gemini").join("config").join("plugins"))
}

pub(crate) fn read_optional_env(var_name: &str) -> Result<Option<String>, CoreError> {
    match std::env::var(var_name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(CoreError::InvalidPath {
            reason: format!("{var_name} contains invalid UTF-8"),
        }),
    }
}

#[cfg(test)]
pub(crate) fn resolve_config_path(
    env_override: Option<&str>,
    home: Option<PathBuf>,
) -> Result<PathBuf, CoreError> {
    resolve_config_path_for_platform(env_override, None, None, home, TargetPlatform::current())
}

#[cfg(test)]
pub(crate) fn resolve_data_dir(home: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    resolve_data_dir_for_platform(None, None, home, TargetPlatform::current())
}

#[cfg(test)]
pub(crate) fn resolve_usage_dir(home: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    resolve_usage_dir_for_platform(None, None, home, TargetPlatform::current())
}

#[cfg(test)]
pub(crate) fn resolve_plugins_dir(home: Option<PathBuf>) -> Result<PathBuf, CoreError> {
    resolve_plugins_dir_for_platform(home, TargetPlatform::current())
}

pub fn default_config_path() -> Result<PathBuf, CoreError> {
    let platform = TargetPlatform::current();
    let env_override = read_optional_env(CONFIG_PATH_ENV_VAR)?;
    if let Some(ref raw) = env_override
        && !raw.trim().is_empty()
    {
        return resolve_config_path_for_platform(Some(raw), None, None, None, platform);
    }

    let xdg_config_home = read_optional_env(XDG_CONFIG_HOME_ENV_VAR)?;
    #[cfg(windows)]
    let platform_config_dir = fs_safe::default_platform_config_dir();
    #[cfg(not(windows))]
    let platform_config_dir = None;

    resolve_config_path_for_platform(
        None,
        xdg_config_home.as_deref(),
        platform_config_dir,
        fs_safe::default_home_dir(),
        platform,
    )
}

pub fn default_data_dir() -> Result<PathBuf, CoreError> {
    let platform = TargetPlatform::current();
    let xdg_data_home = read_optional_env(XDG_DATA_HOME_ENV_VAR)?;
    #[cfg(windows)]
    let platform_data_local_dir = fs_safe::default_platform_data_local_dir();
    #[cfg(not(windows))]
    let platform_data_local_dir = None;

    resolve_data_dir_for_platform(
        xdg_data_home.as_deref(),
        platform_data_local_dir,
        fs_safe::default_home_dir(),
        platform,
    )
}

pub fn default_usage_dir() -> Result<PathBuf, CoreError> {
    Ok(default_data_dir()?.join("usage"))
}

pub fn default_plugins_dir() -> Result<PathBuf, CoreError> {
    resolve_plugins_dir_for_platform(fs_safe::default_home_dir(), TargetPlatform::current())
}

impl Config {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedSchemaVersion {
                found: self.schema_version,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }
        if self.providers.gemini.timeout_secs == 0
            || self.providers.codex.timeout_secs == 0
            || self.providers.ollama.timeout_secs == 0
            || self.providers.ollama_local.timeout_secs == 0
            || self.providers.openrouter.timeout_secs == 0
            || self.providers.opencode_go.timeout_secs == 0
        {
            return Err(CoreError::InvalidTimeout);
        }

        validate_gemini_model(&self.providers.gemini.default_model)?;
        for model in &self.providers.gemini.enabled_models {
            validate_gemini_model(model)?;
        }
        validate_upstream_url(&self.providers.gemini.base_url)?;

        validate_codex_model(&self.providers.codex.default_model)?;
        for model in &self.providers.codex.enabled_models {
            validate_codex_model(model)?;
        }
        validate_upstream_url(&self.providers.codex.base_url)?;

        validate_ollama_model(&self.providers.ollama.default_model)?;
        for model in &self.providers.ollama.enabled_models {
            validate_ollama_model(model)?;
        }
        validate_upstream_url(&self.providers.ollama.base_url)?;

        if self.providers.ollama_local.enabled_models.len() > MAX_OLLAMA_LOCAL_ENABLED_MODELS {
            return Err(CoreError::InvalidModel {
                reason: format!(
                    "ollama_local enabled_models exceeds maximum of {MAX_OLLAMA_LOCAL_ENABLED_MODELS} models"
                ),
            });
        }
        for model in &self.providers.ollama_local.enabled_models {
            validate_ollama_local_model_id(model)?;
        }
        validate_upstream_url(&self.providers.ollama_local.base_url)?;
        if let Some(num_ctx) = self.providers.ollama_local.num_ctx {
            validate_ollama_local_num_ctx(num_ctx)?;
        }

        if self.providers.openrouter.enabled_models.len() > MAX_OPENROUTER_ENABLED_MODELS {
            return Err(CoreError::InvalidModel {
                reason: format!(
                    "openrouter enabled_models exceeds maximum of {MAX_OPENROUTER_ENABLED_MODELS} models"
                ),
            });
        }
        for model in &self.providers.openrouter.enabled_models {
            validate_openrouter_config_model_id(model)?;
        }
        validate_upstream_url(&self.providers.openrouter.base_url)?;

        for model in &self.providers.opencode_go.enabled_models {
            crate::opencode_go::validate_opencode_go_model(model)?;
        }
        validate_upstream_url(&self.providers.opencode_go.base_url)?;

        if let CloudCodeUpstream::Fixed(ref url) = self.cloudcode.upstream {
            validate_upstream_url(url)?;
        }
        if let Some(ref usage_dir) = self.usage_dir {
            fs_safe::validate_path(usage_dir)?;
        }

        self.agent_providers.validate()?;

        Ok(())
    }

    pub fn effective_usage_dir(&self) -> Result<PathBuf, CoreError> {
        if let Some(ref usage_dir) = self.usage_dir {
            fs_safe::validate_path(usage_dir)?;
            Ok(usage_dir.clone())
        } else {
            default_usage_dir()
        }
    }

    pub fn updates_enabled(&self) -> bool {
        self.check_for_updates.unwrap_or(true)
    }

    pub fn redacted_with_auth(
        &self,
        gemini_creds: Option<&GeminiCredentials>,
        codex_creds: Option<&CodexCredentials>,
        ollama_creds: Option<&OllamaCredentials>,
    ) -> RedactedConfig {
        self.redacted_with_all_auth(gemini_creds, codex_creds, ollama_creds, None)
    }

    pub fn redacted_with_all_auth(
        &self,
        gemini_creds: Option<&GeminiCredentials>,
        codex_creds: Option<&CodexCredentials>,
        ollama_creds: Option<&OllamaCredentials>,
        openrouter_creds: Option<&OpenRouterCredentials>,
    ) -> RedactedConfig {
        self.redacted_with_agent_auth(
            gemini_creds,
            codex_creds,
            ollama_creds,
            openrouter_creds,
            None,
        )
    }

    pub fn redacted_with_agent_auth(
        &self,
        gemini_creds: Option<&GeminiCredentials>,
        codex_creds: Option<&CodexCredentials>,
        ollama_creds: Option<&OllamaCredentials>,
        openrouter_creds: Option<&OpenRouterCredentials>,
        grok_build_creds: Option<&GrokBuildCredentials>,
    ) -> RedactedConfig {
        let hint = gemini_creds.map(|creds| creds.api_key.hint());
        let ollama_hint = ollama_creds.and_then(OllamaCredentials::api_key_hint);
        let openrouter_hint = openrouter_creds.and_then(OpenRouterCredentials::api_key_hint);
        let grok_build_hint = grok_build_creds.and_then(GrokBuildCredentials::api_key_hint);
        let (codex_authenticated, codex_account_hint, codex_plan_type, codex_expires_at_ms) =
            match codex_creds {
                Some(creds) => (
                    true,
                    creds.account_hint(),
                    creds.plan_type.clone(),
                    Some(creds.expires_at_ms),
                ),
                None => (false, None, None, None),
            };
        RedactedConfig {
            schema_version: self.schema_version,
            proxy: self.proxy,
            cloudcode: self.cloudcode.clone(),
            providers: RedactedProvidersConfig {
                gemini: RedactedGeminiConfig {
                    base_url: self.providers.gemini.base_url.clone(),
                    default_model: self.providers.gemini.default_model.clone(),
                    enabled_models: self.providers.gemini.enabled_models.clone(),
                    timeout_secs: self.providers.gemini.timeout_secs,
                    api_key_configured: hint.is_some(),
                    api_key_hint: hint,
                },
                codex: RedactedCodexConfig {
                    base_url: self.providers.codex.base_url.clone(),
                    default_model: self.providers.codex.default_model.clone(),
                    enabled_models: self.providers.codex.enabled_models.clone(),
                    timeout_secs: self.providers.codex.timeout_secs,
                    authenticated: codex_authenticated,
                    account_hint: codex_account_hint,
                    plan_type: codex_plan_type,
                    expires_at_ms: codex_expires_at_ms,
                },
                ollama: RedactedOllamaConfig {
                    base_url: self.providers.ollama.base_url.clone(),
                    default_model: self.providers.ollama.default_model.clone(),
                    enabled_models: self.providers.ollama.enabled_models.clone(),
                    timeout_secs: self.providers.ollama.timeout_secs,
                    api_key_configured: ollama_hint.is_some(),
                    api_key_hint: ollama_hint,
                },
                ollama_local: RedactedOllamaLocalConfig {
                    enabled: self.providers.ollama_local.enabled,
                    base_url: self.providers.ollama_local.base_url.clone(),
                    enabled_models: self.providers.ollama_local.enabled_models.clone(),
                    timeout_secs: self.providers.ollama_local.timeout_secs,
                    num_ctx: self.providers.ollama_local.num_ctx,
                },
                openrouter: RedactedOpenRouterConfig {
                    base_url: self.providers.openrouter.base_url.clone(),
                    api_key_configured: openrouter_hint.is_some(),
                    api_key_hint: openrouter_hint,
                    enabled_models: self.providers.openrouter.enabled_models.clone(),
                    timeout_secs: self.providers.openrouter.timeout_secs,
                    zdr_only: self.providers.openrouter.zdr_only,
                },
                opencode_go: RedactedOpenCodeGoConfig {
                    base_url: self.providers.opencode_go.base_url.clone(),
                    enabled_models: self.providers.opencode_go.enabled_models.clone(),
                    timeout_secs: self.providers.opencode_go.timeout_secs,
                },
            },
            agent_providers: RedactedAgentProvidersConfig {
                codex: RedactedAgentHarnessConfig::from(&self.agent_providers.codex),
                claude: RedactedAgentHarnessConfig::from(&self.agent_providers.claude),
                grok_build: RedactedGrokBuildConfig {
                    harness: RedactedAgentHarnessConfig::from(&self.agent_providers.grok_build),
                    api_key_configured: grok_build_hint.is_some(),
                    api_key_hint: grok_build_hint,
                },
            },
            launcher_auto_start: self.launcher_auto_start,
            check_for_updates: self.check_for_updates,
        }
    }

    /// Parses and validates a JSON string from `path` using dual-layer raw deserialization so
    /// domain errors (`InvalidListenHost`, `InvalidListenPort`, `InvalidBaseUrl`)
    /// preserve exact non-leaking `CoreError` variants instead of collapsing into `ParseConfig`.
    pub fn from_json_str(raw: &str, path: &Path) -> Result<Config, CoreError> {
        Self::from_json_str_with_migrated(raw, path).map(|(cfg, _)| cfg)
    }

    fn from_json_str_with_migrated(raw: &str, path: &Path) -> Result<(Config, bool), CoreError> {
        let raw_cfg: RawConfig =
            serde_json::from_str(raw).map_err(|err| CoreError::ParseConfig {
                path: path.to_path_buf(),
                line: err.line(),
                column: err.column(),
            })?;

        if raw_cfg.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedSchemaVersion {
                found: raw_cfg.schema_version,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }

        let host = raw_cfg.proxy.host.parse::<LoopbackHost>()?;
        let port = NonZeroU16::new(raw_cfg.proxy.port).ok_or(CoreError::InvalidListenPort)?;
        let upstream = CloudCodeUpstream::parse(&raw_cfg.cloudcode.upstream)?;
        let enabled_models =
            normalize_enabled_gemini_models(raw_cfg.providers.gemini.enabled_models)?;
        let codex_enabled_models =
            normalize_enabled_codex_models(raw_cfg.providers.codex.enabled_models)?;
        let raw_ollama_default = raw_cfg.providers.ollama.default_model;
        let ollama_default_model =
            normalize_ollama_config_model_id(&raw_ollama_default).into_owned();
        let raw_ollama_enabled = raw_cfg.providers.ollama.enabled_models;
        let ollama_enabled_models = normalize_enabled_ollama_models(raw_ollama_enabled.clone())?;
        let ollama_local_enabled_models =
            normalize_enabled_ollama_local_models(raw_cfg.providers.ollama_local.enabled_models)?;
        let raw_openrouter_enabled = raw_cfg.providers.openrouter.enabled_models;
        let openrouter_enabled_models =
            normalize_enabled_openrouter_models(raw_openrouter_enabled.clone())?;
        let mut opencode_go = raw_cfg.providers.opencode_go;
        opencode_go.enabled_models =
            crate::opencode_go::normalize_enabled_opencode_go_models(opencode_go.enabled_models)?;

        let migrated = raw_ollama_default != ollama_default_model
            || raw_ollama_enabled != ollama_enabled_models
            || raw_openrouter_enabled != openrouter_enabled_models;

        let config = Config {
            schema_version: raw_cfg.schema_version,
            proxy: ProxyConfig { host, port },
            cloudcode: CloudCodeConfig { upstream },
            providers: ProvidersConfig {
                gemini: GeminiConfig {
                    base_url: raw_cfg.providers.gemini.base_url,
                    default_model: raw_cfg.providers.gemini.default_model,
                    enabled_models,
                    timeout_secs: raw_cfg.providers.gemini.timeout_secs,
                },
                codex: CodexConfig {
                    base_url: raw_cfg.providers.codex.base_url,
                    default_model: raw_cfg.providers.codex.default_model,
                    enabled_models: codex_enabled_models,
                    timeout_secs: raw_cfg.providers.codex.timeout_secs,
                },
                ollama: OllamaConfig {
                    base_url: raw_cfg.providers.ollama.base_url,
                    default_model: ollama_default_model,
                    enabled_models: ollama_enabled_models,
                    timeout_secs: raw_cfg.providers.ollama.timeout_secs,
                },
                ollama_local: OllamaLocalConfig {
                    enabled: raw_cfg.providers.ollama_local.enabled,
                    base_url: raw_cfg.providers.ollama_local.base_url,
                    enabled_models: ollama_local_enabled_models,
                    timeout_secs: raw_cfg.providers.ollama_local.timeout_secs,
                    num_ctx: raw_cfg.providers.ollama_local.num_ctx,
                },
                openrouter: OpenRouterConfig {
                    base_url: raw_cfg.providers.openrouter.base_url,
                    enabled_models: openrouter_enabled_models,
                    timeout_secs: raw_cfg.providers.openrouter.timeout_secs,
                    zdr_only: raw_cfg.providers.openrouter.zdr_only,
                },
                opencode_go,
            },
            agent_providers: raw_cfg.agent_providers,
            usage_dir: raw_cfg.usage_dir,
            launcher_auto_start: raw_cfg.launcher_auto_start,
            check_for_updates: raw_cfg.check_for_updates,
        };
        config.validate()?;
        Ok((config, migrated))
    }

    /// Parses and validates raw UTF-8 JSON bytes from `path`.
    pub fn from_json_bytes(bytes: &[u8], path: &Path) -> Result<Config, CoreError> {
        let raw = std::str::from_utf8(bytes).map_err(|_| FsError::InvalidUtf8 {
            path: path.to_path_buf(),
        })?;
        Self::from_json_str(raw, path)
    }

    pub fn load_or_default(path: &Path) -> Result<Config, CoreError> {
        Self::load_or_default_with_migrated(path).map(|(cfg, _)| cfg)
    }

    /// Loads `path` via a single bounded `fs_safe` read and reports `migrated = true` iff an
    /// existing `config.json` changed normalized model IDs during load. Never mutates disk.
    pub fn load_or_default_with_migrated(path: &Path) -> Result<(Config, bool), CoreError> {
        let Some((raw, _meta)) = fs_safe::read_regular_file_utf8_bounded(
            path,
            MAX_CONFIG_FILE_BYTES,
            SymlinkPolicy::Reject,
        )?
        else {
            return Ok((Config::default(), false));
        };

        Self::from_json_str_with_migrated(&raw, path)
    }

    pub fn save_secure(&self, path: &Path) -> Result<(), CoreError> {
        self.validate()?;

        let mut payload =
            serde_json::to_string_pretty(self).map_err(|err| CoreError::SerializeConfig {
                reason: err.to_string(),
            })?;
        payload.push('\n');

        fs_safe::write_atomic_secure(path, payload.as_bytes())?;
        Ok(())
    }

    /// Transactionally applies a validated patch to `self.agent_providers`. On any validation
    /// error, `self` remains completely unmodified.
    pub fn apply_agent_providers_patch(
        &mut self,
        patch: AgentProvidersConfigPatch,
    ) -> Result<(), CoreError> {
        let mut next = self.clone();
        agents::apply_agent_providers_patch(&mut next.agent_providers, patch)?;
        next.validate()?;
        *self = next;
        Ok(())
    }

    /// Transactionally applies a validated patch to `self`. On any validation error,
    /// `self` remains completely unmodified.
    pub fn apply_patch(&mut self, patch: ConfigPatch) -> Result<(), CoreError> {
        let mut next = self.clone();

        if let Some(providers) = patch.providers {
            if let Some(gemini) = providers.gemini {
                if let Some(raw_model) = gemini.default_model {
                    let trimmed = validate_trimmed_ascii_field(&raw_model, "default_model")?;
                    validate_gemini_model(&trimmed)?;
                    next.providers.gemini.default_model = trimmed;
                }
                if let Some(raw_models) = gemini.enabled_models {
                    let mut trimmed_models = Vec::with_capacity(raw_models.len());
                    for raw_model in raw_models {
                        let trimmed = validate_trimmed_ascii_field(&raw_model, "enabled_models")?;
                        trimmed_models.push(trimmed);
                    }
                    next.providers.gemini.enabled_models =
                        normalize_enabled_gemini_models(trimmed_models)?;
                }
                if let Some(raw_base_url) = gemini.base_url {
                    let trimmed = validate_trimmed_ascii_field(&raw_base_url, "base_url")?;
                    validate_upstream_url(&trimmed)?;
                    next.providers.gemini.base_url = trimmed;
                }
                if let Some(secs) = gemini.timeout_secs {
                    if secs == 0 {
                        return Err(CoreError::InvalidTimeout);
                    }
                    next.providers.gemini.timeout_secs = secs;
                }
            }
            if let Some(codex) = providers.codex {
                if let Some(raw_model) = codex.default_model {
                    let trimmed = validate_trimmed_ascii_field(&raw_model, "codex.default_model")?;
                    validate_codex_model(&trimmed)?;
                    next.providers.codex.default_model = trimmed;
                }
                if let Some(raw_models) = codex.enabled_models {
                    let mut trimmed_models = Vec::with_capacity(raw_models.len());
                    for raw_model in raw_models {
                        let trimmed =
                            validate_trimmed_ascii_field(&raw_model, "codex.enabled_models")?;
                        trimmed_models.push(trimmed);
                    }
                    next.providers.codex.enabled_models =
                        normalize_enabled_codex_models(trimmed_models)?;
                }
                if let Some(raw_base_url) = codex.base_url {
                    let trimmed = validate_trimmed_ascii_field(&raw_base_url, "codex.base_url")?;
                    validate_upstream_url(&trimmed)?;
                    next.providers.codex.base_url = trimmed;
                }
                if let Some(secs) = codex.timeout_secs {
                    if secs == 0 {
                        return Err(CoreError::InvalidTimeout);
                    }
                    next.providers.codex.timeout_secs = secs;
                }
            }
            if let Some(opencode_go) = providers.opencode_go {
                if let Some(raw_models) = opencode_go.enabled_models {
                    let mut trimmed_models = Vec::with_capacity(raw_models.len());
                    for raw_model in raw_models {
                        trimmed_models.push(validate_trimmed_ascii_field(
                            &raw_model,
                            "opencode_go.enabled_models",
                        )?);
                    }
                    next.providers.opencode_go.enabled_models =
                        crate::opencode_go::normalize_enabled_opencode_go_models(trimmed_models)?;
                }
                if let Some(raw_base_url) = opencode_go.base_url {
                    let trimmed =
                        validate_trimmed_ascii_field(&raw_base_url, "opencode_go.base_url")?;
                    validate_upstream_url(&trimmed)?;
                    next.providers.opencode_go.base_url = trimmed;
                }
                if let Some(secs) = opencode_go.timeout_secs {
                    if secs == 0 {
                        return Err(CoreError::InvalidTimeout);
                    }
                    next.providers.opencode_go.timeout_secs = secs;
                }
            }
            if let Some(ollama) = providers.ollama {
                if let Some(raw_model) = ollama.default_model {
                    let trimmed = validate_trimmed_ascii_field(&raw_model, "ollama.default_model")?;
                    let normalized = normalize_ollama_config_model_id(&trimmed);
                    validate_ollama_model(&normalized)?;
                    next.providers.ollama.default_model = normalized.into_owned();
                }
                if let Some(raw_models) = ollama.enabled_models {
                    let mut trimmed_models = Vec::with_capacity(raw_models.len());
                    for raw_model in raw_models {
                        let trimmed =
                            validate_trimmed_ascii_field(&raw_model, "ollama.enabled_models")?;
                        trimmed_models.push(trimmed);
                    }
                    next.providers.ollama.enabled_models =
                        normalize_enabled_ollama_models(trimmed_models)?;
                }
                if let Some(raw_base_url) = ollama.base_url {
                    let trimmed = validate_trimmed_ascii_field(&raw_base_url, "ollama.base_url")?;
                    validate_upstream_url(&trimmed)?;
                    next.providers.ollama.base_url = trimmed;
                }
                if let Some(secs) = ollama.timeout_secs {
                    if secs == 0 {
                        return Err(CoreError::InvalidTimeout);
                    }
                    next.providers.ollama.timeout_secs = secs;
                }
            }
            if let Some(ollama_local) = providers.ollama_local {
                if let Some(enabled) = ollama_local.enabled {
                    next.providers.ollama_local.enabled = enabled;
                }
                if let Some(raw_models) = ollama_local.enabled_models {
                    let mut trimmed_models = Vec::with_capacity(raw_models.len());
                    for raw_model in raw_models {
                        let trimmed = validate_trimmed_ascii_field(
                            &raw_model,
                            "ollama_local.enabled_models",
                        )?;
                        trimmed_models.push(trimmed);
                    }
                    next.providers.ollama_local.enabled_models =
                        normalize_enabled_ollama_local_models(trimmed_models)?;
                }
                if let Some(raw_base_url) = ollama_local.base_url {
                    let trimmed =
                        validate_trimmed_ascii_field(&raw_base_url, "ollama_local.base_url")?;
                    validate_upstream_url(&trimmed)?;
                    next.providers.ollama_local.base_url = trimmed;
                }
                if let Some(secs) = ollama_local.timeout_secs {
                    if secs == 0 {
                        return Err(CoreError::InvalidTimeout);
                    }
                    next.providers.ollama_local.timeout_secs = secs;
                }
                if let Some(num_ctx_opt) = ollama_local.num_ctx {
                    if let Some(num_ctx) = num_ctx_opt {
                        validate_ollama_local_num_ctx(num_ctx)?;
                    }
                    next.providers.ollama_local.num_ctx = num_ctx_opt;
                }
            }
            if let Some(openrouter) = providers.openrouter {
                if let Some(raw_models) = openrouter.enabled_models {
                    let mut trimmed_models = Vec::with_capacity(raw_models.len());
                    for raw_model in raw_models {
                        let trimmed =
                            validate_trimmed_ascii_field(&raw_model, "openrouter.enabled_models")?;
                        trimmed_models.push(trimmed);
                    }
                    next.providers.openrouter.enabled_models =
                        normalize_enabled_openrouter_models(trimmed_models)?;
                }
                if let Some(raw_base_url) = openrouter.base_url {
                    let trimmed =
                        validate_trimmed_ascii_field(&raw_base_url, "openrouter.base_url")?;
                    validate_upstream_url(&trimmed)?;
                    next.providers.openrouter.base_url = trimmed;
                }
                if let Some(secs) = openrouter.timeout_secs {
                    if secs == 0 {
                        return Err(CoreError::InvalidTimeout);
                    }
                    next.providers.openrouter.timeout_secs = secs;
                }
                if let Some(zdr_only) = openrouter.zdr_only {
                    next.providers.openrouter.zdr_only = zdr_only;
                }
            }
        }

        if let Some(cloudcode) = patch.cloudcode
            && let Some(raw_upstream) = cloudcode.upstream
        {
            let trimmed = validate_trimmed_ascii_field(&raw_upstream, "cloudcode.upstream")?;
            next.cloudcode.upstream = CloudCodeUpstream::parse(&trimmed)?;
        }

        if let Some(proxy) = patch.proxy {
            if let Some(raw_host) = proxy.host {
                let trimmed = validate_trimmed_ascii_field(&raw_host, "proxy.host")?;
                next.proxy.host = trimmed.parse::<LoopbackHost>()?;
            }
            if let Some(port) = proxy.port {
                next.proxy.port = NonZeroU16::new(port).ok_or(CoreError::InvalidListenPort)?;
            }
        }

        if let Some(auto_start) = patch.launcher_auto_start {
            next.launcher_auto_start = auto_start;
        }
        if let Some(check_for_updates) = patch.check_for_updates {
            next.check_for_updates = check_for_updates;
        }

        next.validate()?;
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
