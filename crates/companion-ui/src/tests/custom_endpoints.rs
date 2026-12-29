use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::header;
use serde_json::{Value, json};

use super::*;

async fn spawn_fake_custom_openai_server(
    expected_token: Option<&'static str>,
    models_status: StatusCode,
    chat_status: StatusCode,
) -> (
    String,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
    tokio::task::JoinHandle<()>,
) {
    let saw_auth = Arc::new(AtomicBool::new(false));
    let saw_chat_probe = Arc::new(AtomicBool::new(false));
    let saw_auth_models = Arc::clone(&saw_auth);
    let saw_auth_chat = Arc::clone(&saw_auth);
    let saw_chat_clone = Arc::clone(&saw_chat_probe);

    let app = Router::new()
        .route(
            "/v1/models",
            get(move |headers: axum::http::HeaderMap| {
                let saw = Arc::clone(&saw_auth_models);
                async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    if auth.is_some() {
                        saw.store(true, Ordering::SeqCst);
                    }
                    if let Some(tok) = expected_token {
                        let expected = format!("Bearer {tok}");
                        if auth != Some(expected.as_str()) {
                            return (
                                StatusCode::UNAUTHORIZED,
                                [(header::CONTENT_TYPE, "application/json")],
                                r#"{"error":{"message":"RAW_UPSTREAM_SECRET_LEAK_GUARD"}}"#
                                    .to_string(),
                            );
                        }
                    }
                    if models_status != StatusCode::OK {
                        return (
                            models_status,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"error":"RAW_UPSTREAM_BODY_MUST_NOT_LEAK"}"#.to_string(),
                        );
                    }
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({
                            "data": [
                                { "id": "deepseek-chat", "display_name": "DeepSeek Chat", "context_window": 65536 },
                                { "id": "deepseek-reasoner" },
                                { "id": "text-embedding-3-small" }
                            ]
                        })
                        .to_string(),
                    )
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let saw_auth = Arc::clone(&saw_auth_chat);
                let saw_chat = Arc::clone(&saw_chat_clone);
                async move {
                    saw_chat.store(true, Ordering::SeqCst);
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    if auth.is_some() {
                        saw_auth.store(true, Ordering::SeqCst);
                    }
                    if let Some(tok) = expected_token {
                        let expected = format!("Bearer {tok}");
                        if auth != Some(expected.as_str()) {
                            return (
                                StatusCode::UNAUTHORIZED,
                                [(header::CONTENT_TYPE, "application/json")],
                                r#"{"error":"RAW_CHAT_BODY_SECRET"}"#.to_string(),
                            );
                        }
                    }
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    assert_eq!(parsed["max_tokens"], 1);
                    if chat_status != StatusCode::OK {
                        return (
                            chat_status,
                            [(header::CONTENT_TYPE, "application/json")],
                            r#"{"error":"RAW_UPSTREAM_CHAT_BODY"}"#.to_string(),
                        );
                    }
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        json!({
                            "id": "chatcmpl-1",
                            "choices": [{ "message": { "role": "assistant", "content": "ok" } }]
                        })
                        .to_string(),
                    )
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;
    (format!("http://{addr}"), saw_auth, saw_chat_probe, handle)
}

#[tokio::test]
async fn custom_endpoint_save_preserve_clear_delete_and_redaction_lifecycle() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save initial");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Initial snapshot surfaces built-in presets (DeepSeek) and empty custom_endpoints.
    let initial = server.get_settings_snapshot(None).await.expect("initial");
    assert!(initial.config.providers.custom_endpoints.is_empty());
    let ds_preset = initial
        .custom_endpoint_presets
        .iter()
        .find(|p| p.id == "deepseek")
        .expect("deepseek preset");
    assert_eq!(ds_preset.default_base_url, "https://api.deepseek.com/v1");
    assert_eq!(
        ds_preset.default_capabilities.reasoning_text_echo_field,
        Some(companion_core::CustomReasoningEchoField::ReasoningContent)
    );

    // 2. Reject unknown preset on strict UI write; reject invalid id or non-loopback http.
    assert!(
        server
            .save_custom_endpoint(
                SaveCustomEndpointArgs {
                    id: "bad-preset".to_string(),
                    name: "Bad".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    enabled: true,
                    preset: Some("nonexistent-preset".to_string()),
                    enabled_models: vec![],
                    manual_models: vec![],
                    model_metadata: Default::default(),
                    session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                    timeout_secs: 600,
                    capabilities: None,
                    api_key: None,
                },
                None,
            )
            .await
            .is_err()
    );
    assert!(
        server
            .save_custom_endpoint(
                SaveCustomEndpointArgs {
                    id: "bad--id".to_string(),
                    name: "Bad".to_string(),
                    base_url: "https://api.example.com".to_string(),
                    enabled: true,
                    preset: None,
                    enabled_models: vec![],
                    manual_models: vec![],
                    model_metadata: Default::default(),
                    session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                    timeout_secs: 600,
                    capabilities: None,
                    api_key: None,
                },
                None,
            )
            .await
            .is_err()
    );
    assert!(
        server
            .save_custom_endpoint(
                SaveCustomEndpointArgs {
                    id: "remote-http".to_string(),
                    name: "Remote".to_string(),
                    base_url: "http://api.deepseek.com/v1".to_string(),
                    enabled: true,
                    preset: None,
                    enabled_models: vec![],
                    manual_models: vec![],
                    model_metadata: Default::default(),
                    session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                    timeout_secs: 600,
                    capabilities: None,
                    api_key: None,
                },
                None,
            )
            .await
            .is_err()
    );

    // 3. Save DeepSeek endpoint with URL stripping `/chat/completions`, secret key, and manual model.
    let ds_secret = "sk-deepseek-custom-secret-9876";
    let saved_ds = server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "deepseek".to_string(),
                name: "  DeepSeek  ".to_string(),
                base_url: "https://api.deepseek.com/v1/chat/completions".to_string(),
                enabled: true,
                preset: Some("deepseek".to_string()),
                enabled_models: vec!["deepseek-reasoner".to_string()],
                manual_models: vec![companion_core::CustomManualModelConfig {
                    id: "deepseek-reasoner".to_string(),
                    display_name: Some("DeepSeek R1".to_string()),
                }],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: Some(ApiKeyPatch::Set(ds_secret.to_string())),
            },
            None,
        )
        .await
        .expect("save deepseek");

    let serialized_snap = serde_json::to_string(&saved_ds).expect("serialize");
    assert!(
        !serialized_snap.contains(ds_secret),
        "SettingsSnapshot leaked plaintext custom endpoint key"
    );
    let raw_cfg = fs::read_to_string(&cfg_path).expect("read config.json");
    assert!(
        !raw_cfg.contains(ds_secret),
        "config.json leaked plaintext custom endpoint key"
    );
    assert_eq!(saved_ds.config.providers.custom_endpoints.len(), 1);
    let ds_redacted = &saved_ds.config.providers.custom_endpoints[0];
    assert_eq!(ds_redacted.base_url, "https://api.deepseek.com/v1");
    assert_eq!(ds_redacted.name, "DeepSeek");
    assert!(ds_redacted.api_key_configured);
    assert_eq!(ds_redacted.api_key_hint.as_deref(), Some("sk-d...9876"));

    #[cfg(unix)]
    assert_eq!(
        fs::metadata(auth_store.custom_endpoint_path("deepseek").unwrap())
            .expect("custom-deepseek.json metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    // 4. Add a second keyless loopback endpoint (preserving `/api/v3` or adding `/v1` on empty path).
    let saved_both = server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "local-vllm".to_string(),
                name: "Local vLLM".to_string(),
                base_url: "http://127.0.0.1:4000".to_string(),
                enabled: true,
                preset: None,
                enabled_models: vec!["qwen3-32b".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 300,
                capabilities: None,
                api_key: None,
            },
            None,
        )
        .await
        .expect("save local-vllm");
    assert_eq!(saved_both.config.providers.custom_endpoints.len(), 2);
    assert_eq!(
        saved_both.config.providers.custom_endpoints[1].base_url,
        "http://127.0.0.1:4000/v1"
    );
    assert!(!saved_both.config.providers.custom_endpoints[1].api_key_configured);
    assert!(saved_both.config.providers.custom_endpoints[0].api_key_configured);

    // 5. Updating deepseek with api_key = None preserves the existing key.
    let updated_ds = server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "deepseek".to_string(),
                name: "DeepSeek".to_string(),
                base_url: "https://api.deepseek.com".to_string(),
                enabled: false,
                preset: Some("deepseek".to_string()),
                enabled_models: vec!["deepseek-chat".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: None,
            },
            None,
        )
        .await
        .expect("update deepseek without key");
    assert!(updated_ds.config.providers.custom_endpoints[0].api_key_configured);
    assert!(!updated_ds.config.providers.custom_endpoints[0].enabled);

    // 6. Generic save_settings preserves custom_endpoints when providers.custom_endpoints is None.
    let after_generic_save = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        default_model: Some("gemini-4-neon".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("generic save_settings");
    assert_eq!(
        after_generic_save.config.providers.custom_endpoints.len(),
        2
    );
    assert!(after_generic_save.config.providers.custom_endpoints[0].api_key_configured);

    // 7. Set a key on local-vllm, then Clear deepseek key -> preserves local-vllm key!
    let vllm_secret = "sk-vllm-sibling-key-1111";
    server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "local-vllm".to_string(),
                name: "Local vLLM".to_string(),
                base_url: "http://127.0.0.1:4000/v1".to_string(),
                enabled: true,
                preset: None,
                enabled_models: vec!["qwen3-32b".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 300,
                capabilities: None,
                api_key: Some(ApiKeyPatch::Set(vllm_secret.to_string())),
            },
            None,
        )
        .await
        .expect("set vllm key");

    let cleared_ds = server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "deepseek".to_string(),
                name: "DeepSeek".to_string(),
                base_url: "https://api.deepseek.com/v1".to_string(),
                enabled: true,
                preset: Some("deepseek".to_string()),
                enabled_models: vec!["deepseek-chat".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: Some(ApiKeyPatch::Clear),
            },
            None,
        )
        .await
        .expect("clear deepseek key");
    assert!(!cleared_ds.config.providers.custom_endpoints[0].api_key_configured);
    assert!(cleared_ds.config.providers.custom_endpoints[1].api_key_configured);

    // 8. Delete local-vllm removes both config entry and sibling key, deleting custom-endpoints.json once empty.
    let after_del = server
        .delete_custom_endpoint("local-vllm", None)
        .await
        .expect("delete local-vllm");
    assert_eq!(after_del.config.providers.custom_endpoints.len(), 1);
    assert_eq!(
        after_del.config.providers.custom_endpoints[0].id,
        "deepseek"
    );
    assert!(
        !auth_store
            .custom_endpoint_path("local-vllm")
            .unwrap()
            .exists()
    );
    assert!(
        !auth_store
            .custom_endpoint_path("deepseek")
            .unwrap()
            .exists()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn custom_endpoint_save_and_delete_preserve_secrets_when_config_write_fails() {
    struct RestoreDirMode(PathBuf);
    impl Drop for RestoreDirMode {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    let tmp = TempDir::new().expect("tmp");
    let cfg_dir = tmp.path().join("ro_custom_cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg_dir");
    let cfg_path = cfg_dir.join("config.json");
    Config::default()
        .save_secure(&cfg_path)
        .expect("seed config.json");

    let server = isolated_ui_server(&tmp, cfg_path.clone());
    let orig_key = "sk-orig-custom-key-0001";
    server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "deepseek".to_string(),
                name: "DeepSeek".to_string(),
                base_url: "https://api.deepseek.com/v1".to_string(),
                enabled: true,
                preset: Some("deepseek".to_string()),
                enabled_models: vec!["deepseek-chat".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: Some(ApiKeyPatch::Set(orig_key.to_string())),
            },
            None,
        )
        .await
        .expect("seed deepseek");

    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let _restore_guard = RestoreDirMode(cfg_dir.clone());
    fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o500)).expect("chmod 0500");

    // 1. Failed Set on existing endpoint restores orig_key.
    assert!(
        server
            .save_custom_endpoint(
                SaveCustomEndpointArgs {
                    id: "deepseek".to_string(),
                    name: "DeepSeek Mutated".to_string(),
                    base_url: "https://api.deepseek.com/v1".to_string(),
                    enabled: true,
                    preset: Some("deepseek".to_string()),
                    enabled_models: vec!["deepseek-chat".to_string()],
                    manual_models: vec![],
                    model_metadata: Default::default(),
                    session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                    timeout_secs: 600,
                    capabilities: None,
                    api_key: Some(ApiKeyPatch::Set("sk-mutated-custom-9999".to_string())),
                },
                None,
            )
            .await
            .is_err()
    );
    assert_eq!(
        auth_store
            .load_custom_endpoints_credentials()
            .expect("reload")
            .expect("creds")
            .get("deepseek")
            .expect("key")
            .expose(),
        orig_key
    );

    // 2. Failed Clear on existing endpoint restores orig_key.
    assert!(
        server
            .save_custom_endpoint(
                SaveCustomEndpointArgs {
                    id: "deepseek".to_string(),
                    name: "DeepSeek".to_string(),
                    base_url: "https://api.deepseek.com/v1".to_string(),
                    enabled: true,
                    preset: Some("deepseek".to_string()),
                    enabled_models: vec!["deepseek-chat".to_string()],
                    manual_models: vec![],
                    model_metadata: Default::default(),
                    session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                    timeout_secs: 600,
                    capabilities: None,
                    api_key: Some(ApiKeyPatch::Clear),
                },
                None,
            )
            .await
            .is_err()
    );
    assert_eq!(
        auth_store
            .load_custom_endpoints_credentials()
            .expect("reload")
            .expect("creds")
            .get("deepseek")
            .expect("key")
            .expose(),
        orig_key
    );

    // 3. Failed Set on brand-new endpoint removes the newly created key.
    assert!(
        server
            .save_custom_endpoint(
                SaveCustomEndpointArgs {
                    id: "new-gw".to_string(),
                    name: "New Gateway".to_string(),
                    base_url: "http://127.0.0.1:4000/v1".to_string(),
                    enabled: true,
                    preset: None,
                    enabled_models: vec![],
                    manual_models: vec![],
                    model_metadata: Default::default(),
                    session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                    timeout_secs: 600,
                    capabilities: None,
                    api_key: Some(ApiKeyPatch::Set("sk-new-should-rollback".to_string())),
                },
                None,
            )
            .await
            .is_err()
    );
    assert!(
        auth_store
            .load_custom_endpoints_credentials()
            .expect("reload")
            .expect("creds")
            .get("new-gw")
            .is_none()
    );

    // 4. Failed delete_custom_endpoint (config.json save fails) preserves orig_key.
    assert!(
        server
            .delete_custom_endpoint("deepseek", None)
            .await
            .is_err()
    );
    assert_eq!(
        auth_store
            .load_custom_endpoints_credentials()
            .expect("reload")
            .expect("creds")
            .get("deepseek")
            .expect("key")
            .expose(),
        orig_key
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_endpoint_discover_and_test_support_transient_and_stored_keys_and_redact_errors() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    Config::default()
        .save_secure(&cfg_path)
        .expect("save config");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    let (base_url, saw_auth, _saw_chat, handle) =
        spawn_fake_custom_openai_server(Some("sk-live-test-key"), StatusCode::OK, StatusCode::OK)
            .await;

    // 1. Transient inline key works during Add flow without touching auth/custom-endpoints.json.
    let discovered = server
        .discover_custom_models(DiscoverCustomModelsArgs {
            id: None,
            base_url: base_url.clone(),
            api_key: Some(ApiKeyPatch::Set("sk-live-test-key".to_string())),
            timeout_secs: Some(5),
        })
        .await
        .expect("discover with transient key");
    assert!(discovered.supported);
    assert_eq!(discovered.normalized_base_url, format!("{base_url}/v1"));
    assert_eq!(discovered.models.len(), 2);
    assert!(saw_auth.load(Ordering::SeqCst));
    assert!(
        !auth_store
            .custom_endpoint_path("local-vllm")
            .unwrap()
            .exists()
    );
    assert!(
        !auth_store
            .custom_endpoint_path("deepseek")
            .unwrap()
            .exists()
    );

    // 2. Save key for endpoint `gw`, then discover/test with api_key = None uses stored key.
    server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "gw".to_string(),
                name: "Gateway".to_string(),
                base_url: base_url.clone(),
                enabled: true,
                preset: None,
                enabled_models: vec!["deepseek-chat".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: Some(ApiKeyPatch::Set("sk-live-test-key".to_string())),
            },
            None,
        )
        .await
        .expect("save gw");

    let tested = server
        .test_custom_endpoint(TestCustomEndpointArgs {
            id: Some("gw".to_string()),
            base_url: base_url.clone(),
            api_key: None,
            probe_model: None,
            timeout_secs: Some(5),
        })
        .await
        .expect("test with stored key");
    assert!(tested.ok);
    assert!(tested.discovery_supported);
    assert_eq!(tested.models_found, 2);

    // 3. Passing ApiKeyPatch::Clear overrides stored key and fails 401 without leaking raw body.
    let unauth_test = server
        .test_custom_endpoint(TestCustomEndpointArgs {
            id: Some("gw".to_string()),
            base_url: base_url.clone(),
            api_key: Some(ApiKeyPatch::Clear),
            probe_model: None,
            timeout_secs: Some(5),
        })
        .await
        .expect("test with clear key returns ok=false");
    assert!(!unauth_test.ok);
    assert!(unauth_test.message.contains("401"));
    assert!(
        !unauth_test
            .message
            .contains("RAW_UPSTREAM_SECRET_LEAK_GUARD")
    );

    let unauth_disc = server
        .discover_custom_models(DiscoverCustomModelsArgs {
            id: Some("gw".to_string()),
            base_url: base_url.clone(),
            api_key: Some(ApiKeyPatch::Clear),
            timeout_secs: Some(5),
        })
        .await
        .expect_err("discover 401 must err");
    assert!(unauth_disc.contains("401"));
    assert!(!unauth_disc.contains("RAW_UPSTREAM_SECRET_LEAK_GUARD"));
    handle.abort();

    // 4. 404 /models triggers non-blocking fallback and optional chat probe.
    let (no_models_url, _saw_auth2, saw_chat2, no_models_handle) =
        spawn_fake_custom_openai_server(None, StatusCode::NOT_FOUND, StatusCode::OK).await;
    let fallback_disc = server
        .discover_custom_models(DiscoverCustomModelsArgs {
            id: None,
            base_url: no_models_url.clone(),
            api_key: None,
            timeout_secs: None,
        })
        .await
        .expect("404 discover returns supported=false");
    assert!(!fallback_disc.supported);
    assert!(fallback_disc.models.is_empty());

    let probe_test = server
        .test_custom_endpoint(TestCustomEndpointArgs {
            id: None,
            base_url: no_models_url,
            api_key: None,
            probe_model: Some("my-manual-model".to_string()),
            timeout_secs: None,
        })
        .await
        .expect("chat probe");
    assert!(probe_test.ok);
    assert!(!probe_test.discovery_supported);
    assert!(saw_chat2.load(Ordering::SeqCst));
    no_models_handle.abort();
}

#[test]
fn custom_endpoint_request_dtos_deny_unknown_fields() {
    assert!(
        serde_json::from_str::<SaveCustomEndpointArgs>(
            r#"{"id":"gw","name":"GW","base_url":"https://api.example.com/v1","extra":1}"#
        )
        .is_err()
    );
    assert!(serde_json::from_str::<DeleteCustomEndpointArgs>(r#"{"id":"gw","extra":1}"#).is_err());
    assert!(
        serde_json::from_str::<DiscoverCustomModelsArgs>(
            r#"{"base_url":"https://api.example.com/v1","extra":1}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<TestCustomEndpointArgs>(
            r#"{"base_url":"https://api.example.com/v1","extra":1}"#
        )
        .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_endpoint_quarantines_placeholder_key_and_serializes_concurrent_saves() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    Config::default().save_secure(&cfg_path).expect("save cfg");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = Arc::new(isolated_ui_server(&tmp, cfg_path.clone()));

    let placeholder = companion_core::PROXY_PLACEHOLDER_API_KEY.to_string();
    assert!(
        server
            .save_custom_endpoint(
                SaveCustomEndpointArgs {
                    id: "gw".to_string(),
                    name: "GW".to_string(),
                    base_url: "https://api.example.com/v1".to_string(),
                    enabled: true,
                    preset: None,
                    enabled_models: vec![],
                    manual_models: vec![],
                    model_metadata: Default::default(),
                    session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                    timeout_secs: 600,
                    capabilities: None,
                    api_key: Some(ApiKeyPatch::Set(placeholder.clone())),
                },
                None,
            )
            .await
            .is_err()
    );
    assert!(
        server
            .discover_custom_models(DiscoverCustomModelsArgs {
                id: None,
                base_url: "https://api.example.com/v1".to_string(),
                api_key: Some(ApiKeyPatch::Set(placeholder.clone())),
                timeout_secs: Some(5),
            })
            .await
            .is_err()
    );
    assert!(
        server
            .test_custom_endpoint(TestCustomEndpointArgs {
                id: None,
                base_url: "https://api.example.com/v1".to_string(),
                api_key: Some(ApiKeyPatch::Set(placeholder)),
                probe_model: None,
                timeout_secs: Some(5),
            })
            .await
            .is_err()
    );

    let s1 = Arc::clone(&server);
    let s2 = Arc::clone(&server);
    let s3 = Arc::clone(&server);
    let (r1, r2, r3) = tokio::join!(
        s1.save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "ep-a".to_string(),
                name: "Endpoint A".to_string(),
                base_url: "http://127.0.0.1:4001/v1".to_string(),
                enabled: true,
                preset: None,
                enabled_models: vec!["model-a".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: Some(ApiKeyPatch::Set("sk-concurrent-a-1111".to_string())),
            },
            None,
        ),
        s2.save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "ep-b".to_string(),
                name: "Endpoint B".to_string(),
                base_url: "http://127.0.0.1:4002/v1".to_string(),
                enabled: true,
                preset: None,
                enabled_models: vec!["model-b".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: Some(ApiKeyPatch::Set("sk-concurrent-b-2222".to_string())),
            },
            None,
        ),
        s3.save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        default_model: Some("gemini-4-neon".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        ),
    );
    r1.expect("concurrent ep-a");
    r2.expect("concurrent ep-b");
    r3.expect("concurrent save_settings");

    let snap = server
        .get_settings_snapshot(None)
        .await
        .expect("final snap");
    assert_eq!(snap.config.providers.custom_endpoints.len(), 2);
    assert_eq!(snap.config.providers.gemini.default_model, "gemini-4-neon");
    let creds = auth_store
        .load_custom_endpoints_credentials()
        .expect("load creds")
        .expect("creds present");
    assert_eq!(creds.get("ep-a").unwrap().expose(), "sk-concurrent-a-1111");
    assert_eq!(creds.get("ep-b").unwrap().expose(), "sk-concurrent-b-2222");
}

#[tokio::test]
async fn save_custom_endpoint_rejects_renaming_existing_endpoint() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    Config::default().save_secure(&cfg_path).expect("save cfg");
    let server = isolated_ui_server(&tmp, cfg_path);

    server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "my-relay".to_string(),
                name: "My Relay".to_string(),
                base_url: "http://127.0.0.1:4001/v1".to_string(),
                enabled: true,
                preset: None,
                enabled_models: vec!["model-a".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: None,
            },
            None,
        )
        .await
        .expect("initial save succeeds");

    let err = server
        .save_custom_endpoint(
            SaveCustomEndpointArgs {
                id: "my-relay".to_string(),
                name: "Renamed Relay".to_string(),
                base_url: "http://127.0.0.1:4001/v1".to_string(),
                enabled: true,
                preset: None,
                enabled_models: vec!["model-a".to_string()],
                manual_models: vec![],
                model_metadata: Default::default(),
                session_id_header: companion_core::DEFAULT_CUSTOM_SESSION_ID_HEADER.to_string(),
                timeout_secs: 600,
                capabilities: None,
                api_key: None,
            },
            None,
        )
        .await
        .expect_err("renaming existing endpoint must fail");
    assert!(
        err.contains("cannot be changed after creation"),
        "unexpected error: {err}"
    );
}
