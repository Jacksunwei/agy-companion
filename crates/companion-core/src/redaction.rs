use serde::{Deserialize, Serialize};

use crate::config::{
    AgentHarnessConfig, AgentMode, CloudCodeConfig, DEFAULT_CODEX_BASE_URL,
    DEFAULT_OLLAMA_BASE_URL, DEFAULT_OPENROUTER_BASE_URL, DEFAULT_TIMEOUT_SECS, ProxyConfig,
};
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
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RedactedAgentHarnessConfig {
    pub enabled: bool,
    pub default_mode: AgentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

impl RedactedAgentHarnessConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl From<&AgentHarnessConfig> for RedactedAgentHarnessConfig {
    fn from(cfg: &AgentHarnessConfig) -> Self {
        Self {
            enabled: cfg.enabled,
            default_mode: cfg.default_mode,
            default_model: cfg.default_model.clone(),
            default_effort: cfg.default_effort.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RedactedGrokBuildConfig {
    #[serde(flatten)]
    pub harness: RedactedAgentHarnessConfig,
    pub api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_hint: Option<String>,
}

impl RedactedGrokBuildConfig {
    pub fn is_default(&self) -> bool {
        self.harness.is_default() && !self.api_key_configured && self.api_key_hint.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RedactedAgentProvidersConfig {
    #[serde(
        default,
        skip_serializing_if = "RedactedAgentHarnessConfig::is_default"
    )]
    pub codex: RedactedAgentHarnessConfig,
    #[serde(
        default,
        skip_serializing_if = "RedactedAgentHarnessConfig::is_default"
    )]
    pub claude: RedactedAgentHarnessConfig,
    #[serde(default, skip_serializing_if = "RedactedGrokBuildConfig::is_default")]
    pub grok_build: RedactedGrokBuildConfig,
}

impl RedactedAgentProvidersConfig {
    pub fn is_default(&self) -> bool {
        self.codex.is_default() && self.claude.is_default() && self.grok_build.is_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactedConfig {
    pub schema_version: u32,
    pub proxy: ProxyConfig,
    pub cloudcode: CloudCodeConfig,
    pub providers: RedactedProvidersConfig,
    #[serde(
        default,
        skip_serializing_if = "RedactedAgentProvidersConfig::is_default"
    )]
    pub agent_providers: RedactedAgentProvidersConfig,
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
mod tests {
    use super::*;
    use crate::{
        AUTH_SCHEMA_VERSION, ApiKey, CodexAuthMode, CodexCredentials, Config, GeminiCredentials,
        PROXY_PLACEHOLDER_API_KEY, SecretString,
    };

    #[test]
    fn masks_api_key_without_leaking_middle() {
        let secret = "AIzaSyD1234567890abcd";
        let masked = mask_api_key(secret);
        assert_eq!(masked, "AIza...abcd");
        assert!(!masked.contains("SyD1234567890"));

        assert_eq!(mask_api_key("short"), "****");
        assert_eq!(mask_api_key("12345678901"), "****");
        assert_eq!(api_key_hint(Some("")), None);
        assert_eq!(api_key_hint(None), None);
    }

    #[test]
    fn handles_boundary_lengths_whitespace_and_multibyte_utf8() {
        assert_eq!(mask_api_key("12345678901"), "****");
        assert_eq!(mask_api_key("123456789012"), "1234...9012");
        assert_eq!(mask_api_key(""), "");
        assert_eq!(mask_api_key("   \t\n "), "");
        assert_eq!(api_key_hint(Some("   \t\n ")), None);

        assert_eq!(mask_api_key("αβγδεζηθικλμ"), "αβγδ...ικλμ");
        assert_eq!(mask_api_key("🔑🔑🔑🔑12345678"), "🔑🔑🔑🔑...5678");
        assert_eq!(mask_api_key("🔑🔑🔑"), "****");

        assert_eq!(mask_account_id(""), "");
        assert_eq!(mask_account_id("   "), "");
        assert_eq!(mask_account_id("short"), "****");
        assert_eq!(mask_account_id("1234567"), "****");
        assert_eq!(mask_account_id("12345678"), "...5678");
        assert_eq!(mask_account_id("acct_abcdef1234wxyz"), "...wxyz");
    }

    #[test]
    fn redacted_config_never_exposes_plaintext_api_key_and_matches_nested_shape() {
        let secret = "AIzaSyD1234567890abcd";
        let cfg = Config::default();
        let creds = GeminiCredentials::new(ApiKey::parse_strict(secret).unwrap());

        let redacted = cfg.redacted_with_auth(Some(&creds), None, None);
        assert!(redacted.providers.gemini.api_key_configured);
        assert_eq!(
            redacted.providers.gemini.api_key_hint.as_deref(),
            Some("AIza...abcd")
        );
        assert!(!redacted.providers.codex.authenticated);
        assert_eq!(redacted.providers.codex.account_hint, None);
        assert_eq!(redacted.providers.codex.plan_type, None);
        assert_eq!(redacted.providers.codex.expires_at_ms, None);

        let json = serde_json::to_string(&redacted).expect("serialize redacted");
        assert!(!json.contains(secret));
        assert!(!json.contains("SyD1234567890"));

        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(val["schema_version"], 1);
        assert_eq!(val["proxy"]["host"], "127.0.0.1");
        assert_eq!(val["proxy"]["port"], 24141);
        assert_eq!(val["cloudcode"]["upstream"], "auto");
        assert_eq!(val["providers"]["gemini"]["api_key_configured"], true);
        assert_eq!(val["providers"]["gemini"]["api_key_hint"], "AIza...abcd");
        assert_eq!(
            val["providers"]["codex"]["base_url"],
            "https://chatgpt.com/backend-api/codex"
        );
        assert_eq!(val["providers"]["codex"]["default_model"], "gpt-6.2-sol");
        assert_eq!(val["providers"]["codex"]["authenticated"], false);

        let blank_redacted = cfg.redacted_with_auth(None, None, None);
        assert!(!blank_redacted.providers.gemini.api_key_configured);
        assert_eq!(blank_redacted.providers.gemini.api_key_hint, None);
        assert!(!blank_redacted.providers.codex.authenticated);
    }

    #[test]
    fn redacted_codex_config_exposes_only_redacted_metadata_never_tokens() {
        let cfg = Config::default();
        let codex_creds = CodexCredentials {
            schema_version: AUTH_SCHEMA_VERSION,
            auth_mode: CodexAuthMode::ChatGptOAuth,
            access_token: SecretString::new("eyJhbGciOiJSUzI1NiJ9.super_secret_access.sig"),
            refresh_token: SecretString::new("rt_super_secret_refresh_token"),
            id_token: Some(SecretString::new(
                "eyJhbGciOiJSUzI1NiJ9.super_secret_id.sig",
            )),
            account_id: "acct_org_99887766wxyz".to_string(),
            expires_at_ms: 1_900_000_000_000,
            plan_type: Some("pro".to_string()),
            email_hint: Some("j***@example.com".to_string()),
            last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
            quota_binding: Some(crate::CodexSignInBinding::new_random()),
        };

        let redacted = cfg.redacted_with_auth(None, Some(&codex_creds), None);
        assert!(redacted.providers.codex.authenticated);
        assert_eq!(
            redacted.providers.codex.account_hint.as_deref(),
            Some("j***@example.com")
        );
        assert_eq!(redacted.providers.codex.plan_type.as_deref(), Some("pro"));
        assert_eq!(
            redacted.providers.codex.expires_at_ms,
            Some(1_900_000_000_000)
        );

        let json = serde_json::to_string(&redacted).expect("serialize");
        for forbidden in [
            "super_secret_access",
            "super_secret_refresh_token",
            "super_secret_id",
            "acct_org_99887766wxyz",
            "quota_binding",
        ] {
            assert!(
                !json.contains(forbidden),
                "redacted config leaked '{forbidden}': {json}"
            );
        }

        // Without email_hint, falls back to masked account_id suffix
        let mut no_email = codex_creds;
        no_email.email_hint = None;
        let redacted_fallback = cfg.redacted_with_auth(None, Some(&no_email), None);
        assert_eq!(
            redacted_fallback.providers.codex.account_hint.as_deref(),
            Some("...wxyz")
        );
    }

    #[test]
    fn api_key_hint_and_redacted_quarantine_proxy_placeholder_sentinel() {
        for raw in [
            PROXY_PLACEHOLDER_API_KEY,
            "  agy-companion-local  ",
            "\tagy-companion-local\n",
        ] {
            assert_eq!(
                api_key_hint(Some(raw)),
                None,
                "expected None hint for placeholder '{raw}'"
            );
        }

        let cfg = Config::default();
        for raw in [PROXY_PLACEHOLDER_API_KEY, "  agy-companion-local  "] {
            let json = format!(r#"{{"schema_version":1,"api_key":"{raw}"}}"#);
            let creds =
                GeminiCredentials::from_json_str(&json, std::path::Path::new("gemini.json"))
                    .expect("disk placeholder normalizes to None");
            assert!(creds.is_none());

            let redacted = cfg.redacted_with_auth(creds.as_ref(), None, None);
            assert!(!redacted.providers.gemini.api_key_configured);
            assert_eq!(redacted.providers.gemini.api_key_hint, None);
        }
    }

    #[test]
    fn redacted_ollama_config_always_serializes_and_exposes_only_masked_hint_when_configured() {
        let cfg = Config::default();
        let default_redacted = cfg.redacted_with_auth(None, None, None);
        assert!(!default_redacted.providers.ollama.api_key_configured);
        assert_eq!(default_redacted.providers.ollama.api_key_hint, None);

        let default_json = serde_json::to_string(&default_redacted).expect("serialize default");
        let mut default_val: serde_json::Value = serde_json::from_str(&default_json).unwrap();
        assert_eq!(
            default_val["providers"]["ollama"],
            serde_json::to_value(RedactedOllamaConfig::default()).unwrap(),
            "default RedactedOllamaConfig must always serialize cleanly: {default_json}"
        );
        let roundtrip: RedactedConfig =
            serde_json::from_str(&default_json).expect("roundtrip default");
        assert_eq!(roundtrip, default_redacted);

        // Legacy JSON omitting `providers.ollama` still deserializes cleanly to default (#[serde(default)]).
        default_val["providers"]
            .as_object_mut()
            .unwrap()
            .remove("ollama");
        let legacy_roundtrip: RedactedConfig =
            serde_json::from_value(default_val).expect("legacy roundtrip without ollama");
        assert_eq!(legacy_roundtrip, default_redacted);

        // Configured credentials serialize "ollama" with masked hint and zero plaintext leak
        let secret = "ol_super_secret_key_9876";
        let creds = crate::OllamaCredentials::parse(secret).unwrap();
        let configured = cfg.redacted_with_auth(None, None, Some(&creds));
        assert!(configured.providers.ollama.api_key_configured);
        assert_eq!(
            configured.providers.ollama.api_key_hint.as_deref(),
            Some("ol_s...9876")
        );
        let configured_json = serde_json::to_string(&configured).expect("serialize configured");
        assert!(!configured_json.contains(secret));
        assert!(!configured_json.contains("super_secret_key"));
        let configured_val: serde_json::Value = serde_json::from_str(&configured_json).unwrap();
        assert_eq!(
            configured_val["providers"]["ollama"]["api_key_configured"],
            true
        );
        assert_eq!(
            configured_val["providers"]["ollama"]["api_key_hint"],
            "ol_s...9876"
        );

        // Non-default OllamaConfig (e.g. paused enabled_models) serializes "ollama"
        let mut custom_cfg = Config::default();
        custom_cfg.providers.ollama.enabled_models = Vec::new();
        let custom_redacted = custom_cfg.redacted_with_auth(None, None, None);
        assert!(!custom_redacted.providers.ollama.api_key_configured);
        let custom_val: serde_json::Value =
            serde_json::to_value(&custom_redacted).expect("serialize custom");
        assert_eq!(
            custom_val["providers"]["ollama"]["enabled_models"],
            serde_json::json!([])
        );

        // Disk placeholder normalizes to unconfigured None
        let placeholder_json =
            format!(r#"{{"schema_version":1,"api_key":"  {PROXY_PLACEHOLDER_API_KEY}  "}}"#);
        let placeholder_creds = crate::OllamaCredentials::from_json_str(
            &placeholder_json,
            std::path::Path::new("ollama.json"),
        )
        .expect("placeholder normalizes to None");
        assert!(placeholder_creds.is_none());
        let unconfigured = cfg.redacted_with_auth(None, None, placeholder_creds.as_ref());
        assert!(!unconfigured.providers.ollama.api_key_configured);
        assert_eq!(unconfigured.providers.ollama.api_key_hint, None);
    }

    #[test]
    fn redacted_openrouter_config_omits_when_default_and_redacts_when_configured() {
        let cfg = Config::default();
        let default_redacted = cfg.redacted_with_all_auth(None, None, None, None);
        assert!(default_redacted.providers.openrouter.is_default());
        assert_eq!(default_redacted, cfg.redacted_with_auth(None, None, None));

        // Unconfigured default MUST omit `providers.openrouter` so golden JSON fixtures stay byte-identical
        let default_val = serde_json::to_value(&default_redacted).expect("serialize default");
        assert!(
            default_val["providers"].get("openrouter").is_none(),
            "default RedactedOpenRouterConfig must be omitted from JSON: {default_val}"
        );
        let roundtrip: RedactedConfig =
            serde_json::from_value(default_val).expect("deserialize without openrouter");
        assert_eq!(roundtrip, default_redacted);

        // Configured credentials serialize `providers.openrouter` with masked hint and zero plaintext leak
        let secret = "sk-or-v1-super-secret-token-7777";
        let creds = crate::OpenRouterCredentials::parse(secret).unwrap();
        let configured = cfg.redacted_with_all_auth(None, None, None, Some(&creds));
        assert!(!configured.providers.openrouter.is_default());
        assert!(configured.providers.openrouter.api_key_configured);
        assert_eq!(
            configured.providers.openrouter.api_key_hint.as_deref(),
            Some("sk-o...7777")
        );
        let configured_json = serde_json::to_string(&configured).expect("serialize configured");
        assert!(!configured_json.contains(secret));
        assert!(!configured_json.contains("super-secret-token"));
        let configured_val: serde_json::Value = serde_json::from_str(&configured_json).unwrap();
        assert_eq!(
            configured_val["providers"]["openrouter"]["api_key_configured"],
            true
        );
        assert_eq!(
            configured_val["providers"]["openrouter"]["api_key_hint"],
            "sk-o...7777"
        );

        // Non-default OpenRouterConfig (e.g. paused enabled_models: []) serializes `providers.openrouter`
        let mut paused_cfg = Config::default();
        paused_cfg.providers.openrouter.enabled_models = Vec::new();
        let paused_redacted = paused_cfg.redacted_with_all_auth(None, None, None, None);
        assert!(!paused_redacted.providers.openrouter.is_default());
        let paused_val = serde_json::to_value(&paused_redacted).expect("serialize paused");
        assert_eq!(
            paused_val["providers"]["openrouter"]["enabled_models"],
            serde_json::json!([])
        );
        assert!(
            paused_val["providers"]["openrouter"]
                .get("api_key_hint")
                .is_none()
        );
        assert!(
            paused_val["providers"]["openrouter"]
                .get("zdr_only")
                .is_none(),
            "zdr_only=false must be omitted from RedactedOpenRouterConfig JSON"
        );

        // zdr_only=true with unconfigured key serializes providers.openrouter (omitting api_key_hint)
        let mut zdr_cfg = Config::default();
        zdr_cfg.providers.openrouter.zdr_only = true;
        let zdr_redacted = zdr_cfg.redacted_with_all_auth(None, None, None, None);
        assert!(!zdr_redacted.providers.openrouter.is_default());
        assert!(zdr_redacted.providers.openrouter.zdr_only);
        let zdr_val = serde_json::to_value(&zdr_redacted).expect("serialize zdr_only");
        assert_eq!(zdr_val["providers"]["openrouter"]["zdr_only"], true);
        assert!(
            zdr_val["providers"]["openrouter"]
                .get("api_key_hint")
                .is_none()
        );
        let zdr_roundtrip: RedactedConfig =
            serde_json::from_value(zdr_val).expect("deserialize zdr_only");
        assert_eq!(zdr_roundtrip, zdr_redacted);
    }

    #[test]
    fn redacted_agent_providers_omits_when_default_and_redacts_grok_build_key() {
        let cfg = Config::default();
        let default_redacted = cfg.redacted_with_agent_auth(None, None, None, None, None);
        assert!(default_redacted.agent_providers.is_default());
        assert_eq!(
            default_redacted,
            cfg.redacted_with_all_auth(None, None, None, None)
        );

        let default_val = serde_json::to_value(&default_redacted).expect("serialize default");
        assert!(
            default_val.get("agent_providers").is_none(),
            "default agent_providers must be omitted from RedactedConfig JSON: {default_val}"
        );
        let roundtrip: RedactedConfig =
            serde_json::from_value(default_val).expect("roundtrip without agent_providers");
        assert_eq!(roundtrip, default_redacted);

        // Configured Grok Build key serializes api_key_configured + masked hint with zero plaintext leak
        let secret = "grok_super_secret_agent_key_3581";
        let creds = crate::GrokBuildCredentials::parse(secret).unwrap();
        let configured = cfg.redacted_with_agent_auth(None, None, None, None, Some(&creds));
        assert!(!configured.agent_providers.is_default());
        assert!(!configured.agent_providers.grok_build.is_default());
        assert!(configured.agent_providers.grok_build.api_key_configured);
        assert_eq!(
            configured
                .agent_providers
                .grok_build
                .api_key_hint
                .as_deref(),
            Some("grok...3581")
        );

        let configured_json = serde_json::to_string(&configured).expect("serialize configured");
        assert!(!configured_json.contains(secret));
        assert!(!configured_json.contains("super_secret_agent_key"));

        let configured_val: serde_json::Value = serde_json::from_str(&configured_json).unwrap();
        assert!(configured_val["agent_providers"].get("codex").is_none());
        assert!(configured_val["agent_providers"].get("claude").is_none());
        assert_eq!(
            configured_val["agent_providers"]["grok_build"]["api_key_configured"],
            true
        );
        assert_eq!(
            configured_val["agent_providers"]["grok_build"]["api_key_hint"],
            "grok...3581"
        );
        assert_eq!(
            configured_val["agent_providers"]["grok_build"]["enabled"],
            false
        );

        let configured_roundtrip: RedactedConfig =
            serde_json::from_str(&configured_json).expect("roundtrip configured");
        assert_eq!(configured_roundtrip, configured);

        // Enabled codex harness with model & effort serializes and omits untouched harnesses
        let mut custom_cfg = Config::default();
        custom_cfg.agent_providers.codex.enabled = true;
        custom_cfg.agent_providers.codex.default_mode = AgentMode::Agent;
        custom_cfg.agent_providers.codex.default_model = Some("gpt-5.4".to_string());
        custom_cfg.agent_providers.codex.default_effort = Some("high".to_string());
        let custom_redacted =
            custom_cfg.redacted_with_agent_auth(None, None, None, None, Some(&creds));
        let custom_val = serde_json::to_value(&custom_redacted).expect("serialize custom");
        assert_eq!(custom_val["agent_providers"]["codex"]["enabled"], true);
        assert_eq!(
            custom_val["agent_providers"]["codex"]["default_mode"],
            "agent"
        );
        assert_eq!(
            custom_val["agent_providers"]["codex"]["default_model"],
            "gpt-5.4"
        );
        assert_eq!(
            custom_val["agent_providers"]["codex"]["default_effort"],
            "high"
        );
        assert!(custom_val["agent_providers"].get("claude").is_none());
        let custom_roundtrip: RedactedConfig =
            serde_json::from_value(custom_val).expect("roundtrip custom");
        assert_eq!(custom_roundtrip, custom_redacted);
    }
}
