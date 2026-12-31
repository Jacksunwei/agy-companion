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
fn redacted_codex_config_omits_default_compaction_window_and_includes_override() {
    let default_cfg = Config::default();
    let default_redacted = default_cfg.redacted_with_all_auth(None, None, None, None);
    assert_eq!(default_redacted.providers.codex.compaction_window, None);
    let default_val = serde_json::to_value(&default_redacted).expect("serialize default");
    assert!(
        default_val["providers"]["codex"]
            .get("compaction_window")
            .is_none(),
        "compaction_window must be omitted when None: {default_val}"
    );

    let mut custom_cfg = Config::default();
    custom_cfg.providers.codex.compaction_window = Some(500_000);
    let custom_redacted = custom_cfg.redacted_with_all_auth(None, None, None, None);
    assert_eq!(
        custom_redacted.providers.codex.compaction_window,
        Some(500_000)
    );
    let custom_val = serde_json::to_value(&custom_redacted).expect("serialize custom");
    assert_eq!(
        custom_val["providers"]["codex"]["compaction_window"],
        serde_json::json!(500_000)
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
        let creds = GeminiCredentials::from_json_str(&json, std::path::Path::new("gemini.json"))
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
    let roundtrip: RedactedConfig = serde_json::from_str(&default_json).expect("roundtrip default");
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
fn redacted_custom_endpoints_omits_when_empty_and_never_leaks_keys() {
    use std::collections::BTreeMap;

    let default_cfg = Config::default();
    let default_redacted =
        default_cfg.redacted_with_all_auth_and_custom(None, None, None, None, None);
    assert!(default_redacted.providers.custom_endpoints.is_empty());
    let default_val = serde_json::to_value(&default_redacted).expect("serialize default");
    assert!(
        default_val["providers"].get("custom_endpoints").is_none(),
        "empty custom_endpoints must be omitted from JSON: {default_val}"
    );

    let mut cfg = Config::default();
    cfg.providers.custom_endpoints = vec![
        crate::CustomEndpointConfig {
            id: "deepseek".to_string(),
            name: "DeepSeek".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            enabled: true,
            preset: Some("deepseek".to_string()),
            enabled_models: vec!["deepseek-reasoner".to_string()],
            manual_models: vec![],
            model_metadata: BTreeMap::new(),
            timeout_secs: 600,
            session_id_header: crate::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            capabilities: None,
        },
        crate::CustomEndpointConfig {
            id: "local-vllm".to_string(),
            name: "Local vLLM".to_string(),
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            enabled: false,
            preset: None,
            enabled_models: vec![],
            manual_models: vec![],
            model_metadata: BTreeMap::new(),
            timeout_secs: 300,
            session_id_header: crate::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
            capabilities: None,
        },
    ];

    let mut keys = BTreeMap::new();
    let secret = "sk-deepseek-super-secret-value-4321";
    keys.insert("deepseek".to_string(), SecretString::new(secret));
    let creds = crate::CustomEndpointsCredentials::new(keys);

    let redacted = cfg.redacted_with_all_auth_and_custom(None, None, None, None, Some(&creds));
    assert_eq!(redacted.providers.custom_endpoints.len(), 2);
    assert!(redacted.providers.custom_endpoints[0].api_key_configured);
    assert_eq!(
        redacted.providers.custom_endpoints[0]
            .api_key_hint
            .as_deref(),
        Some("sk-d...4321")
    );
    assert!(!redacted.providers.custom_endpoints[1].api_key_configured);
    assert_eq!(redacted.providers.custom_endpoints[1].api_key_hint, None);

    let json = serde_json::to_string(&redacted).expect("serialize custom redacted");
    assert!(!json.contains(secret));
    assert!(!json.contains("super-secret-value"));
}
