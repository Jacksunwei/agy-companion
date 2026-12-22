use super::*;

#[test]
fn openrouter_patch_and_query_dtos_enforce_deny_unknown_fields_and_serde_names() {
    use crate::types::{GetOpenRouterKeyArgs, GetOpenRouterModelsArgs, OpenRouterSettingsPatch};

    // TestConnectionProvider::OpenRouter uses exact "openrouter" wire tag.
    let tc_args: TestConnectionArgs =
        serde_json::from_str(r#"{"provider":"openrouter"}"#).expect("parse openrouter provider");
    assert_eq!(tc_args.provider, TestConnectionProvider::OpenRouter);
    assert_eq!(
        serde_json::to_string(&TestConnectionProvider::OpenRouter).expect("serialize"),
        r#""openrouter""#
    );

    // Valid OpenRouterSettingsPatch parses cleanly.
    let valid_patch: SaveSettingsArgs = serde_json::from_str(
        r#"{"providers":{"openrouter":{"api_key":{"set":"sk-or-v1-test-123456"},"base_url":"https://openrouter.ai/api/v1","enabled_models":[],"timeout_secs":120}}}"#,
    )
    .expect("valid openrouter patch");
    let or_patch = valid_patch
        .providers
        .as_ref()
        .and_then(|p| p.openrouter.as_ref())
        .expect("openrouter patch");
    assert_eq!(or_patch.enabled_models, Some(Vec::new()));
    assert_eq!(or_patch.timeout_secs, Some(120));

    // Unknown fields rejected (S2 deny_unknown_fields).
    assert!(serde_json::from_str::<OpenRouterSettingsPatch>(r#"{"unknown":true}"#).is_err());
    assert!(
        serde_json::from_str::<SaveSettingsArgs>(
            r#"{"providers":{"openrouter":{"extra_field":1}}}"#
        )
        .is_err()
    );
    assert!(serde_json::from_str::<GetOpenRouterModelsArgs>(r#"{"unknown":"x"}"#).is_err());
    assert!(serde_json::from_str::<GetOpenRouterKeyArgs>(r#"{"unknown":1}"#).is_err());

    // Empty objects deserialize to defaults cleanly.
    assert_eq!(
        serde_json::from_str::<GetOpenRouterModelsArgs>("{}").unwrap(),
        GetOpenRouterModelsArgs::default()
    );
    assert_eq!(
        serde_json::from_str::<GetOpenRouterKeyArgs>("{}").unwrap(),
        GetOpenRouterKeyArgs::default()
    );
}

#[tokio::test]
async fn openrouter_save_settings_dark_when_unconfigured_validates_keys_and_pauses_models() {
    use crate::types::OpenRouterSettingsPatch;
    use companion_core::PROXY_PLACEHOLDER_API_KEY;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.save_secure(&cfg_path).expect("save config");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");

    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Unconfigured snapshot omits both `config.providers.openrouter` and `openrouter_key_status`.
    let unconfigured = server.get_settings_snapshot(None).await.expect("snapshot");
    let unconfigured_val = serde_json::to_value(&unconfigured).expect("serialize unconfigured");
    assert!(
        unconfigured_val["config"]["providers"]
            .get("openrouter")
            .is_none(),
        "unconfigured default must omit config.providers.openrouter: {unconfigured_val}"
    );
    assert!(
        unconfigured_val.get("openrouter_key_status").is_none(),
        "unconfigured default must omit openrouter_key_status"
    );

    // 2. Reject placeholder, empty, and control-char API keys before mutating disk.
    for bad_key in [
        "",
        "   ",
        PROXY_PLACEHOLDER_API_KEY,
        "sk-or-v1-bad\nnewline",
        "sk-or-v1-has space",
    ] {
        let res = server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        openrouter: Some(OpenRouterSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set(bad_key.to_string())),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                None,
            )
            .await;
        assert!(res.is_err(), "expected rejection for bad key '{bad_key:?}'");
    }
    assert!(auth_store.load_openrouter().unwrap().is_none());

    // 3. Reject non-HTTPS remote base_url (S3).
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        openrouter: Some(OpenRouterSettingsPatch {
                            base_url: Some("http://evil.example.com/api/v1".to_string()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                None,
            )
            .await
            .is_err()
    );

    // 4. Save valid key + paused enabled_models: [] + custom timeout_secs.
    let secret = "sk-or-v1-super-secret-live-key-9876";
    let saved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    openrouter: Some(OpenRouterSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set(secret.to_string())),
                        base_url: None,
                        enabled_models: Some(Vec::new()),
                        timeout_secs: Some(300),
                        zdr_only: None,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save valid openrouter settings");
    assert!(saved.config.providers.openrouter.api_key_configured);
    assert_eq!(
        saved.config.providers.openrouter.api_key_hint.as_deref(),
        Some("sk-o...9876")
    );
    assert!(
        saved.config.providers.openrouter.enabled_models.is_empty(),
        "explicit enabled_models: [] must persist as non-destructive pause"
    );
    assert_eq!(saved.config.providers.openrouter.timeout_secs, 300);

    // Canonical deepseek-v4.1-flash and legacy snapshots normalize cleanly, while arbitrary bare slugs fail.
    let ds_saved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    openrouter: Some(OpenRouterSettingsPatch {
                        enabled_models: Some(vec![
                            "deepseek/deepseek-v4.1-flash-1214".to_string(),
                            "deepseek-v4.1-flash".to_string(),
                            "deepseek/deepseek-v4.1-flash:tee".to_string(),
                        ]),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("canonical and legacy DeepSeek OpenRouter models should normalize");
    assert_eq!(
        ds_saved.config.providers.openrouter.enabled_models,
        vec![
            "deepseek-v4.1-flash".to_string(),
            "deepseek/deepseek-v4.1-flash:tee".to_string()
        ]
    );
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        openrouter: Some(OpenRouterSettingsPatch {
                            enabled_models: Some(vec!["arbitrary-bare-slug".to_string()]),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                None,
            )
            .await
            .is_err(),
        "arbitrary non-slash OpenRouter slug must still be rejected"
    );

    let serialized = serde_json::to_string(&saved).expect("serialize saved");
    assert!(
        !serialized.contains(secret) && !serialized.contains("super-secret-live-key"),
        "plaintext OpenRouter key leaked in SettingsSnapshot"
    );
    let raw_cfg = fs::read_to_string(&cfg_path).expect("read config.json");
    assert!(!raw_cfg.contains(secret));
    assert_eq!(
        auth_store
            .load_openrouter()
            .expect("load auth")
            .expect("saved creds")
            .api_key
            .expose(),
        secret
    );
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(auth_store.openrouter_path())
            .expect("auth file metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    // 5. Clear removes auth/openrouter.json cleanly.
    let cleared = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    openrouter: Some(OpenRouterSettingsPatch {
                        api_key: Some(ApiKeyPatch::Clear),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("clear openrouter key");
    assert!(!cleared.config.providers.openrouter.api_key_configured);
    assert_eq!(cleared.config.providers.openrouter.api_key_hint, None);
    assert!(auth_store.load_openrouter().unwrap().is_none());
}

#[tokio::test]
async fn openrouter_test_connection_and_get_models_and_key_lifecycle() {
    use crate::types::{GetOpenRouterKeyArgs, GetOpenRouterModelsArgs, OpenRouterSettingsPatch};
    use axum::response::IntoResponse;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");

    let key_hits = Arc::new(AtomicUsize::new(0));
    let models_hits = Arc::new(AtomicUsize::new(0));
    let key_mode = Arc::new(std::sync::Mutex::new("ok"));

    let key_hits_c = Arc::clone(&key_hits);
    let key_mode_c = Arc::clone(&key_mode);
    let models_hits_c = Arc::clone(&models_hits);

    let secret = "sk-or-v1-mock-key-alpha-5555";
    let expected_auth = format!("Bearer {secret}");

    let router = Router::new()
        .route(
            "/api/v1/key",
            get(move |headers: axum::http::HeaderMap| {
                let hits = Arc::clone(&key_hits_c);
                let mode = Arc::clone(&key_mode_c);
                let expected = expected_auth.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let m = *mode.lock().unwrap();
                    match m {
                        "ok" if auth == expected => (
                            StatusCode::OK,
                            r#"{"data":{"label":"dev-key","limit":50.0,"limit_remaining":31.4,"limit_reset":"monthly","include_byok_in_limit":false,"usage":18.6,"usage_daily":1.42,"usage_weekly":6.1,"usage_monthly":18.6,"byok_usage":0.85,"byok_usage_daily":0.2,"byok_usage_weekly":0.5,"byok_usage_monthly":0.85,"is_free_tier":false,"is_provisioning_key":false,"free_model_daily_requests":1000}}"#,
                        )
                            .into_response(),
                        "ok_updated" if auth == expected => (
                            StatusCode::OK,
                            r#"{"data":{"label":"dev-key","limit":50.0,"limit_remaining":29.0,"limit_reset":"monthly","include_byok_in_limit":false,"usage":21.0,"usage_daily":3.82,"usage_weekly":8.5,"usage_monthly":21.0,"byok_usage":0.85,"byok_usage_daily":0.2,"byok_usage_weekly":0.5,"byok_usage_monthly":0.85,"is_free_tier":false,"is_provisioning_key":false,"free_model_daily_requests":1000}}"#,
                        )
                            .into_response(),
                        "401" => (StatusCode::UNAUTHORIZED, r#"{"error":{"code":401,"message":"Invalid key"}}"#)
                            .into_response(),
                        "429" => (
                            StatusCode::TOO_MANY_REQUESTS,
                            r#"{"error":{"code":429,"message":"Rate limited"}}"#,
                        )
                            .into_response(),
                        _ => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            r#"{"error":{"code":500,"message":"Internal"}}"#,
                        )
                            .into_response(),
                    }
                }
            }),
        )
        .route(
            "/api/v1/models",
            get(move || {
                let hits = Arc::clone(&models_hits_c);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        r#"{"data":[
                            {"id":"anthropic/claude-sonnet-4.6","name":"Anthropic: Claude Sonnet 4.6","context_length":200000,"top_provider":{"max_completion_tokens":32768},"pricing":{"prompt":"0.000003","completion":"0.000015","input_cache_read":"0.0000003"},"supported_parameters":["tools","reasoning","structured_outputs"],"architecture":{"input_modalities":["text","image"]}},
                            {"id":"deepseek/deepseek-r1","name":"DeepSeek: R1","context_length":163840,"top_provider":{"max_completion_tokens":32768},"pricing":{"prompt":"0.00000055","completion":"0.00000219"},"supported_parameters":["reasoning"],"architecture":{"input_modalities":["text"]}},
                            {"id":"openrouter/auto","name":"Auto Router","context_length":200000,"pricing":{"prompt":"-1","completion":"-1"},"supported_parameters":[],"architecture":{"input_modalities":["text"]}}
                        ]}"#,
                    )
                        .into_response()
                }
            }),
        );

    let (mock_port, mock_handle) = spawn_mock_http(router).await;
    tokio::task::yield_now().await;

    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.openrouter.base_url = format!("http://127.0.0.1:{mock_port}/api/v1");
    cfg.save_secure(&cfg_path).expect("save config");

    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Unconfigured: test_connection(OpenRouter) & get_openrouter_key make 0 HTTP calls and never create usage_dir/DB.
    let unauth_test = server
        .test_connection_payload(TestConnectionProvider::OpenRouter)
        .await
        .expect("unauth test_connection");
    assert!(!unauth_test.ok);
    assert_eq!(key_hits.load(Ordering::SeqCst), 0);

    let unauth_key = server
        .get_openrouter_key(GetOpenRouterKeyArgs::default())
        .await
        .expect("unauth get_openrouter_key");
    assert!(!unauth_key.configured);
    assert!(unauth_key.key_status.is_none());
    assert!(!unauth_key.stale);
    assert_eq!(unauth_key.last_error, None);
    assert_eq!(key_hits.load(Ordering::SeqCst), 0);
    assert!(!usage_dir.exists());

    // 2. Public get_openrouter_models works unconfigured without creating openrouter-quota.db, caches, and filters.
    let models_1 = server
        .get_openrouter_models(GetOpenRouterModelsArgs::default())
        .await
        .expect("models initial fetch");
    assert!(!models_1.cached);
    assert_eq!(models_1.total_count, 3);
    assert_eq!(models_1.models.len(), 3);
    assert!(models_1.fetched_at_ms.is_some());
    assert!(!models_1.curated_models.is_empty());
    assert_eq!(models_hits.load(Ordering::SeqCst), 1);
    let auto_model = models_1
        .models
        .iter()
        .find(|m| m.id == "openrouter/auto")
        .expect("openrouter/auto");
    assert_eq!(auto_model.pricing.prompt, None, "'-1' must map to None");
    assert!(
        !usage_dir.exists(),
        "unconfigured /models must not create quota DB"
    );

    let filtered = server
        .get_openrouter_models(GetOpenRouterModelsArgs {
            query: Some("SONNET".to_string()),
            force_refresh: Some(false),
            ..Default::default()
        })
        .await
        .expect("models cached filter");
    assert!(filtered.cached);
    assert_eq!(filtered.total_count, 3);
    assert_eq!(filtered.models.len(), 1);
    assert_eq!(filtered.models[0].id, "anthropic/claude-sonnet-4.6");
    assert!(filtered.models[0].supports_reasoning);
    assert!(filtered.models[0].supports_vision);
    assert!(filtered.models[0].supports_tools);
    assert_eq!(
        models_hits.load(Ordering::SeqCst),
        1,
        "cache hit must not hit upstream"
    );

    // 3. Configure API key via save_settings -> test_connection(OpenRouter) 200.
    server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    openrouter: Some(OpenRouterSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set(secret.to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save openrouter key");

    let ok_test = server
        .test_connection_payload(TestConnectionProvider::OpenRouter)
        .await
        .expect("authed test_connection");
    assert!(ok_test.ok, "expected ok, got: {}", ok_test.message);
    assert_eq!(ok_test.message, "Connected \u{00b7} OpenRouter");
    assert_eq!(key_hits.load(Ordering::SeqCst), 1);

    // Force-refreshing models while authenticated persists prices into openrouter-quota.db (when sqlite enabled).
    let refreshed_models = server
        .get_openrouter_models(GetOpenRouterModelsArgs {
            query: None,
            force_refresh: Some(true),
            ..Default::default()
        })
        .await
        .expect("force refresh models");
    assert!(!refreshed_models.cached);
    assert_eq!(models_hits.load(Ordering::SeqCst), 2);

    #[cfg(feature = "sqlite")]
    {
        use companion_core::openrouter_quota::OpenRouterQuotaStore;

        let store = OpenRouterQuotaStore::new(&usage_dir).expect("quota store");
        let saved_price = store
            .load_model_price("anthropic/claude-sonnet-4.6")
            .expect("load price")
            .expect("price persisted");
        assert!((saved_price.prompt_usd_per_token.unwrap() - 0.000003).abs() < 1e-12);

        // SettingsSnapshot now carries cached openrouter_key_status from test_connection.
        let snap = server
            .get_settings_snapshot(None)
            .await
            .expect("snapshot with key status");
        let status = snap
            .openrouter_key_status
            .expect("openrouter_key_status populated");
        assert_eq!(status.label.as_deref(), Some("dev-key"));
        assert_eq!(status.limit_usd, Some(50.0));
        assert_eq!(status.limit_remaining_usd, Some(31.4));
        assert!((status.usage_daily_usd - 1.42).abs() < 1e-9);
        assert_eq!(status.free_model_daily_requests, Some(1000));

        // 4. get_openrouter_key respects 60s cooldown (0 extra HTTP calls when force_refresh is false).
        let cached_key = server
            .get_openrouter_key(GetOpenRouterKeyArgs::default())
            .await
            .expect("cooldown cached key");
        assert!(cached_key.configured);
        assert!(!cached_key.stale);
        assert_eq!(cached_key.last_error, None);
        assert_eq!(
            cached_key.key_status.as_ref().unwrap().limit_remaining_usd,
            Some(31.4)
        );
        assert_eq!(key_hits.load(Ordering::SeqCst), 1);

        // 5. force_refresh: true bypasses normal 60s cooldown when NOT in hard backoff.
        *key_mode.lock().unwrap() = "ok_updated";
        let forced_key = server
            .get_openrouter_key(GetOpenRouterKeyArgs {
                force_refresh: Some(true),
            })
            .await
            .expect("force refresh key");
        assert!(forced_key.configured);
        assert!(!forced_key.stale);
        assert_eq!(
            forced_key.key_status.as_ref().unwrap().limit_remaining_usd,
            Some(29.0)
        );
        assert_eq!(key_hits.load(Ordering::SeqCst), 2);

        // 6. HTTP 401 on test_connection returns ok=false without leaking secret and preserves prior snapshot.
        *key_mode.lock().unwrap() = "401";
        let rejected = server
            .test_connection_payload(TestConnectionProvider::OpenRouter)
            .await
            .expect("401 test_connection");
        assert!(!rejected.ok);
        assert!(!rejected.message.contains(secret));
        assert_eq!(key_hits.load(Ordering::SeqCst), 3);

        // 7. HTTP 429 triggers hard backoff (>= 120s) -> even force_refresh: true does not hit upstream!
        *key_mode.lock().unwrap() = "429";
        let rate_limited = server
            .get_openrouter_key(GetOpenRouterKeyArgs {
                force_refresh: Some(true),
            })
            .await
            .expect("429 key");
        assert!(rate_limited.configured);
        assert!(rate_limited.stale);
        assert!(rate_limited.last_error.is_some());
        assert_eq!(
            rate_limited
                .key_status
                .as_ref()
                .unwrap()
                .limit_remaining_usd,
            Some(29.0),
            "stale snapshot must be preserved on transient error"
        );
        assert_eq!(key_hits.load(Ordering::SeqCst), 4);

        let blocked_force = server
            .get_openrouter_key(GetOpenRouterKeyArgs {
                force_refresh: Some(true),
            })
            .await
            .expect("hard backoff blocks force_refresh");
        assert!(blocked_force.configured);
        assert!(blocked_force.stale);
        assert!(blocked_force.last_error.is_some());
        assert_eq!(
            key_hits.load(Ordering::SeqCst),
            4,
            "hard backoff must suppress upstream hit even with force_refresh=true"
        );

        // 8. Clearing key clears openrouter-quota.db key status and omits openrouter_key_status from SettingsSnapshot.
        let cleared = server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        openrouter: Some(OpenRouterSettingsPatch {
                            api_key: Some(ApiKeyPatch::Clear),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("clear key");
        assert!(cleared.openrouter_key_status.is_none());
        assert!(store.load_key_status().expect("load cleared").is_none());
    }

    mock_handle.abort();
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn openrouter_key_persisted_rate_limit_blocks_force_refresh_after_restart_in_final_60s() {
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::types::GetOpenRouterKeyArgs;
    use axum::response::IntoResponse;
    use companion_core::OpenRouterCredentials;
    use companion_core::openrouter_quota::OpenRouterQuotaStore;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");

    let key_hits = Arc::new(AtomicUsize::new(0));
    let key_hits_c = Arc::clone(&key_hits);
    let router = Router::new().route(
        "/api/v1/key",
        get(move || {
            let hits = Arc::clone(&key_hits_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, r#"{"data":{"usage":0.0}}"#).into_response()
            }
        }),
    );
    let (mock_port, mock_handle) = spawn_mock_http(router).await;
    tokio::task::yield_now().await;

    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.openrouter.base_url = format!("http://127.0.0.1:{mock_port}/api/v1");
    cfg.save_secure(&cfg_path).expect("save config");

    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    auth_store
        .save_openrouter(&OpenRouterCredentials::parse("sk-or-v1-restart-429-key-7777").unwrap())
        .expect("save openrouter creds");

    let now_ms = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let rate_limit_msg = "OpenRouter rate limit exceeded while checking API key status";
    OpenRouterQuotaStore::new(&usage_dir)
        .expect("quota store")
        .record_poll_error(now_ms.saturating_add(30_000), rate_limit_msg)
        .expect("seed 429 cooldown");

    // Fresh CompanionUiServer simulates a restart (`openrouter_key_error_streak == 0`) with
    // only 30s remaining in the persisted 429 backoff window (<= 60s min poll interval).
    let fresh_server = isolated_ui_server(&tmp, cfg_path);
    let result = fresh_server
        .get_openrouter_key(GetOpenRouterKeyArgs {
            force_refresh: Some(true),
        })
        .await
        .expect("get_openrouter_key during persisted 429 backoff");

    assert!(result.configured);
    assert!(result.stale);
    assert_eq!(result.last_error.as_deref(), Some(rate_limit_msg));
    assert_eq!(
        key_hits.load(Ordering::SeqCst),
        0,
        "persisted 429 rate-limit backoff must block force_refresh even after restart in final 60s"
    );

    mock_handle.abort();
}

#[tokio::test]
async fn openrouter_zdr_only_patch_and_redacted_config_serde_parity() {
    use crate::types::OpenRouterSettingsPatch;
    use companion_core::RedactedOpenRouterConfig;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save initial");

    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Toggling ONLY zdr_only=true must mark has_config_changes=true, persist, and serialize
    //    `zdr_only: true` while omitting `api_key_hint` when unconfigured.
    let saved_on = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    openrouter: Some(OpenRouterSettingsPatch {
                        zdr_only: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save zdr_only=true");

    assert!(saved_on.config.providers.openrouter.zdr_only);
    assert!(!saved_on.config.providers.openrouter.api_key_configured);
    assert_eq!(saved_on.config.providers.openrouter.api_key_hint, None);

    let snap_val = serde_json::to_value(&saved_on).expect("serialize snapshot");
    let or_obj = snap_val["config"]["providers"]["openrouter"]
        .as_object()
        .expect("non-default zdr_only=true must serialize providers.openrouter");
    assert_eq!(or_obj.get("zdr_only"), Some(&json!(true)));
    assert_eq!(or_obj.get("api_key_configured"), Some(&json!(false)));
    assert!(
        !or_obj.contains_key("api_key_hint"),
        "api_key_hint must be omitted when unconfigured (serde parity with TS parser)"
    );

    let roundtrip: RedactedOpenRouterConfig = serde_json::from_value(Value::Object(or_obj.clone()))
        .expect("roundtrip redacted openrouter");
    assert_eq!(roundtrip, saved_on.config.providers.openrouter);

    // 2. Toggling zdr_only=false returns openrouter to default (omitted from providers JSON).
    let saved_off = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    openrouter: Some(OpenRouterSettingsPatch {
                        zdr_only: Some(false),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save zdr_only=false");
    assert!(!saved_off.config.providers.openrouter.zdr_only);
    let off_val = serde_json::to_value(&saved_off).expect("serialize off snapshot");
    assert!(
        off_val["config"]["providers"]
            .as_object()
            .unwrap()
            .get("openrouter")
            .is_none(),
        "default unconfigured openrouter with zdr_only=false must remain omitted"
    );
}

#[tokio::test]
async fn openrouter_models_scope_free_only_zdr_propagation_and_memory_cache_sync() {
    use std::collections::HashMap;
    use std::sync::RwLock;

    use crate::types::{GetOpenRouterModelsArgs, OpenRouterCatalogScope};
    use axum::response::IntoResponse;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");

    let router = Router::new()
        .route(
            "/api/v1/models",
            get(|| async {
                (
                    StatusCode::OK,
                    r#"{"data":[
                        {"id":"anthropic/claude-opus-5.5","name":"Anthropic: Claude Opus 5.5","context_length":1000000,"top_provider":{"max_completion_tokens":128000},"pricing":{"prompt":"0.000005","completion":"0.000025"},"supported_parameters":["tools","reasoning","structured_outputs"],"architecture":{"input_modalities":["text","image"],"output_modalities":["text"]}},
                        {"id":"anthropic/claude-sonnet-5.5","name":"Anthropic: Claude Sonnet 5.5","context_length":1000000,"top_provider":{"max_completion_tokens":128000},"pricing":{"prompt":"0.000003","completion":"0.000015"},"supported_parameters":["tools","reasoning"],"architecture":{"input_modalities":["text","image"],"output_modalities":["text"]}},
                        {"id":"qwen/qwen4-coder:free","name":"Qwen: Qwen4 Coder (free)","context_length":131072,"top_provider":{"max_completion_tokens":32768},"pricing":{"prompt":"0","completion":"0"},"supported_parameters":["tools"],"architecture":{"input_modalities":["text"],"output_modalities":["text"]}},
                        {"id":"openrouter/auto","name":"Auto Router","context_length":200000,"pricing":{"prompt":"-1","completion":"-1"},"supported_parameters":[],"architecture":{"input_modalities":["text"],"output_modalities":["text"]}},
                        {"id":"black-forest-labs/flux-2-pro","name":"FLUX.2 Pro","context_length":4096,"pricing":{"prompt":"0","completion":"0"},"supported_parameters":[],"architecture":{"input_modalities":["text"],"output_modalities":["image"]}}
                    ]}"#,
                )
                    .into_response()
            }),
        )
        .route(
            "/api/v1/endpoints/zdr",
            get(|| async {
                (
                    StatusCode::OK,
                    r#"{"data":[
                        {"model_id":"anthropic/claude-opus-5.5","status":0,"safety_retention":false},
                        {"model_id":"anthropic/claude-sonnet-5.5","status":0,"safety_retention":true},
                        {"model_id":"qwen/qwen4-coder:free","status":-2,"safety_retention":false}
                    ]}"#,
                )
                    .into_response()
            }),
        );

    let (mock_port, mock_handle) = spawn_mock_http(router).await;
    tokio::task::yield_now().await;

    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.openrouter.base_url = format!("http://127.0.0.1:{mock_port}/api/v1");
    cfg.save_secure(&cfg_path).expect("save config");

    let shared_cache = Arc::new(RwLock::new(HashMap::new()));
    let server = isolated_ui_server_with(&tmp, cfg_path, |opts| {
        opts.openrouter_metadata_cache = Some(Arc::clone(&shared_cache));
    });

    // 1. Omitted scope defaults to All, propagates zdr_fetched/zdr_error/coding_ready_count,
    //    updates shared in-memory metadata cache, and preserves S6 dormant DB when unconfigured.
    let all_res = server
        .get_openrouter_models(GetOpenRouterModelsArgs::default())
        .await
        .expect("all scope fetch");
    assert_eq!(all_res.total_count, 5);
    assert_eq!(all_res.coding_ready_count, 3);
    assert_eq!(all_res.models.len(), 5);
    assert!(all_res.zdr_fetched);
    assert_eq!(all_res.zdr_error, None);
    assert!(
        !usage_dir.exists(),
        "unconfigured get_openrouter_models must never create usage_dir or openrouter-quota.db"
    );
    {
        let cache_guard = shared_cache.read().unwrap();
        assert_eq!(
            cache_guard.len(),
            5,
            "in-memory metadata cache must be populated on fresh fetch even when unconfigured"
        );
        assert!(cache_guard["anthropic/claude-opus-5.5"].supports_vision);
    }

    let opus = all_res
        .models
        .iter()
        .find(|m| m.id == "anthropic/claude-opus-5.5")
        .unwrap();
    assert!(opus.coding_ready && opus.zdr_supported && opus.zdr_strict);
    let sonnet = all_res
        .models
        .iter()
        .find(|m| m.id == "anthropic/claude-sonnet-5.5")
        .unwrap();
    assert!(sonnet.coding_ready && sonnet.zdr_supported && !sonnet.zdr_strict);
    let qwen_free = all_res
        .models
        .iter()
        .find(|m| m.id == "qwen/qwen4-coder:free")
        .unwrap();
    assert!(qwen_free.coding_ready && !qwen_free.zdr_supported);

    // 2. scope = Coding filters to coding_ready models while preserving total_count & coding_ready_count.
    let coding_res = server
        .get_openrouter_models(GetOpenRouterModelsArgs {
            scope: Some(OpenRouterCatalogScope::Coding),
            ..Default::default()
        })
        .await
        .expect("coding scope cached");
    assert!(coding_res.cached);
    assert_eq!(coding_res.total_count, 5);
    assert_eq!(coding_res.coding_ready_count, 3);
    assert_eq!(coding_res.models.len(), 3);
    assert!(coding_res.models.iter().all(|m| m.coding_ready));

    // 3. scope = Coding + free_only = true returns only free coding-ready models.
    let free_coding = server
        .get_openrouter_models(GetOpenRouterModelsArgs {
            scope: Some(OpenRouterCatalogScope::Coding),
            free_only: Some(true),
            ..Default::default()
        })
        .await
        .expect("free coding scope cached");
    assert_eq!(free_coding.models.len(), 1);
    assert_eq!(free_coding.models[0].id, "qwen/qwen4-coder:free");

    mock_handle.abort();
}

#[test]
fn openrouter_golden_fixtures_round_trip() {
    use crate::types::{GetOpenRouterKeyResult, GetOpenRouterModelsResult};

    const MODELS_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/openrouter_models_catalog.json");
    const KEY_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/openrouter_key_status.json");

    let expected_models: Value =
        serde_json::from_str(MODELS_FIXTURE).expect("parse models fixture JSON");
    let parsed_models: GetOpenRouterModelsResult =
        serde_json::from_value(expected_models.clone()).expect("deserialize models fixture");
    assert_eq!(
        serde_json::to_value(&parsed_models).expect("re-serialize models fixture"),
        expected_models,
        "openrouter_models_catalog.json must round-trip identically through GetOpenRouterModelsResult"
    );
    assert_eq!(
        parsed_models.curated_models,
        companion_core::curated_openrouter_model_presets(),
        "fixture curated_models must match curated_openrouter_model_presets()"
    );
    assert_eq!(parsed_models.total_count, parsed_models.models.len());
    assert_eq!(
        parsed_models.coding_ready_count,
        parsed_models
            .models
            .iter()
            .filter(|m| m.coding_ready)
            .count()
    );
    assert!(parsed_models.zdr_fetched);

    let expected_key: Value = serde_json::from_str(KEY_FIXTURE).expect("parse key fixture JSON");
    let parsed_key: GetOpenRouterKeyResult =
        serde_json::from_value(expected_key.clone()).expect("deserialize key fixture");
    assert_eq!(
        serde_json::to_value(&parsed_key).expect("re-serialize key fixture"),
        expected_key,
        "openrouter_key_status.json must round-trip identically through GetOpenRouterKeyResult"
    );
    assert!(parsed_key.configured);
    assert!(!parsed_key.stale);
    assert!(parsed_key.key_status.is_some());
}

#[test]
fn openrouter_catalog_slot_uses_wall_clock_ttl_and_handles_backward_jump() {
    use companion_providers::{DEFAULT_OPENROUTER_CATALOG_TTL, OpenRouterProvider};

    let provider = OpenRouterProvider::new("http://127.0.0.1:9/api/v1", None, 5).unwrap();
    let mut slot = crate::server::OpenRouterCatalogSlot {
        base_url: "http://127.0.0.1:9/api/v1".to_string(),
        api_key: None,
        cache: provider.catalog_cache().clone(),
        fetched_at_ms: None,
    };
    assert!(!slot.is_fresh_at(100_000, DEFAULT_OPENROUTER_CATALOG_TTL));

    slot.fetched_at_ms = Some(100_000);
    let ttl_ms = u64::try_from(DEFAULT_OPENROUTER_CATALOG_TTL.as_millis()).unwrap();
    assert!(slot.is_fresh_at(100_000, DEFAULT_OPENROUTER_CATALOG_TTL));
    assert!(slot.is_fresh_at(100_000 + ttl_ms - 1, DEFAULT_OPENROUTER_CATALOG_TTL));
    assert!(!slot.is_fresh_at(100_000 + ttl_ms, DEFAULT_OPENROUTER_CATALOG_TTL));
    assert!(
        !slot.is_fresh_at(99_999, DEFAULT_OPENROUTER_CATALOG_TTL),
        "backward clock jump must mark OpenRouterCatalogSlot stale"
    );
}
