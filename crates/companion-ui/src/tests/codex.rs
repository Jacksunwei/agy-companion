use super::*;

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn settings_only_projects_limits_for_the_active_trusted_codex_sign_in() {
    use companion_core::codex_quota::CodexQuotaStore;
    use companion_core::{
        AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, CodexRateLimitObservation,
        CodexRateLimitsSnapshot, CodexSignInBinding, SecretString,
    };
    use companion_providers::{CodexAuthManager, CodexAuthOptions};

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.save_secure(&cfg_path).expect("save config");
    let auth_store: Arc<dyn AuthStore> =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("file auth store"));
    let codex_auth = Arc::new(
        CodexAuthManager::with_options(
            Arc::clone(&auth_store),
            CodexAuthOptions {
                callback_bind_port: 0,
                ..CodexAuthOptions::default()
            },
        )
        .expect("auth manager"),
    );
    let server = isolated_ui_server_with(&tmp, cfg_path.clone(), |opts| {
        opts.auth_store_override = Some(Arc::clone(&auth_store));
        opts.codex_auth_override = Some(Arc::clone(&codex_auth));
    });
    let binding = CodexSignInBinding::new_random();
    let mut creds = CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("synthetic-access"),
        refresh_token: SecretString::new("synthetic-refresh"),
        id_token: None,
        account_id: "synthetic-account".to_string(),
        expires_at_ms: 4_102_444_800_000,
        plan_type: None,
        email_hint: None,
        last_refresh_utc: "2025-05-15T12:00:00Z".to_string(),
        quota_binding: Some(binding),
    };
    let get = || async {
        let snapshot = server.get_settings_snapshot(None).await.expect("snapshot");
        let wire = serde_json::to_value(snapshot).expect("wire JSON");
        assert!(
            wire["config"]["providers"]["codex"]
                .get("quota_binding")
                .is_none()
        );
        wire
    };
    auth_store.save_codex(&creds).expect("save first sign-in");
    assert!(get().await.get("codex_usage_limits").is_none());
    assert!(!usage_dir.exists(), "a cache miss must not create storage");
    let expected: Value = serde_json::from_str(include_str!(
        "../../../../ui/tests/fixtures/settings_codex_usage_limits.json"
    ))
    .expect("quota fixture");
    let limits: CodexRateLimitsSnapshot = serde_json::from_value(expected.clone()).expect("limits");
    CodexQuotaStore::new(&usage_dir)
        .expect("quota store")
        .start_writer()
        .expect("writer")
        .record(&CodexRateLimitObservation {
            binding,
            dispatch_seq: 1,
            limits,
        })
        .expect("seed quota");

    assert_eq!(get().await["codex_usage_limits"], expected);
    server.start_codex_login().await.expect("pending login");
    let pending = get().await;
    assert_eq!(pending["codex_login_pending"], true);
    assert!(pending.get("codex_usage_limits").is_none());
    let canceled = server
        .cancel_codex_login_snapshot(None)
        .await
        .expect("cancel login");
    assert_eq!(
        serde_json::to_value(canceled).expect("wire JSON")["codex_usage_limits"],
        expected
    );

    let default_backend = cfg.providers.codex.base_url.clone();
    cfg.providers.codex.base_url = "https://example.com/codex".to_string();
    cfg.save_secure(&cfg_path).expect("save custom backend");
    assert!(get().await.get("codex_usage_limits").is_none());
    cfg.providers.codex.base_url = format!("{default_backend}/");
    cfg.save_secure(&cfg_path)
        .expect("save default backend with trailing slash");
    assert_eq!(get().await["codex_usage_limits"], expected);

    let expiry = creds.expires_at_ms;
    creds.expires_at_ms = 1;
    auth_store
        .save_codex(&creds)
        .expect("save expired access token");
    assert_eq!(get().await["codex_usage_limits"], expected);
    creds.expires_at_ms = expiry;

    let signed_out = server
        .disconnect_codex_snapshot(None)
        .await
        .expect("sign out");
    assert!(!signed_out.config.providers.codex.authenticated);
    assert!(
        serde_json::to_value(signed_out)
            .expect("wire JSON")
            .get("codex_usage_limits")
            .is_none()
    );
    creds.quota_binding = Some(CodexSignInBinding::new_random());
    auth_store
        .save_codex(&creds)
        .expect("sign in again to the same account");
    let new_sign_in = get().await;
    assert_eq!(
        new_sign_in["config"]["providers"]["codex"]["authenticated"],
        true
    );
    assert!(new_sign_in.get("codex_usage_limits").is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_test_connection_persists_quota_limits_across_200_429_untrusted_and_auth_race() {
    use axum::http::{HeaderMap, HeaderValue, StatusCode};
    use companion_core::codex_quota::CodexQuotaStore;
    use companion_core::{
        AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, CodexSignInBinding, SecretString,
    };
    use companion_providers::{CodexAuthManager, CodexAuthOptions};
    use std::sync::Mutex as StdMutex;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct MockReply {
        status: StatusCode,
        five_hour_pct: &'static str,
        five_hour_reset: &'static str,
        weekly_pct: &'static str,
        weekly_reset: &'static str,
        gate: Option<(Arc<Notify>, Arc<Notify>)>,
    }

    let reply_state = Arc::new(StdMutex::new(MockReply {
        status: StatusCode::OK,
        five_hour_pct: "18",
        five_hour_reset: "2000000300",
        weekly_pct: "42.5",
        weekly_reset: "2000604800",
        gate: None,
    }));
    let reply_for_route = Arc::clone(&reply_state);

    let mock_router = Router::new().route(
        "/responses",
        post(move || {
            let reply_for_route = Arc::clone(&reply_for_route);
            async move {
                let reply = reply_for_route.lock().expect("reply lock").clone();
                if let Some((started, release)) = reply.gate {
                    started.notify_one();
                    release.notified().await;
                }
                let mut headers = HeaderMap::new();
                headers.insert(
                    "x-codex-primary-window-minutes",
                    HeaderValue::from_static("300"),
                );
                headers.insert(
                    "x-codex-primary-used-percent",
                    HeaderValue::from_static(reply.five_hour_pct),
                );
                headers.insert(
                    "x-codex-primary-reset-at",
                    HeaderValue::from_static(reply.five_hour_reset),
                );
                headers.insert(
                    "x-codex-secondary-window-minutes",
                    HeaderValue::from_static("10080"),
                );
                headers.insert(
                    "x-codex-secondary-used-percent",
                    HeaderValue::from_static(reply.weekly_pct),
                );
                headers.insert(
                    "x-codex-secondary-reset-at",
                    HeaderValue::from_static(reply.weekly_reset),
                );
                let body = if reply.status.is_success() {
                    "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
                } else {
                    r#"{"error":{"message":"rate limited"}}"#
                };
                (reply.status, headers, body)
            }
        }),
    );
    let (mock_port, mock_handle) = spawn_mock_http(mock_router).await;
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.codex.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&cfg_path).expect("save config");

    let auth_store: Arc<dyn AuthStore> =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("file auth store"));
    let codex_auth = Arc::new(
        CodexAuthManager::with_options(
            Arc::clone(&auth_store),
            CodexAuthOptions {
                callback_bind_port: 0,
                ..CodexAuthOptions::default()
            },
        )
        .expect("auth manager"),
    );

    let make_creds = |binding: CodexSignInBinding| CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("synthetic-access-token"),
        refresh_token: SecretString::new("synthetic-refresh-token"),
        id_token: None,
        account_id: "acct_synthetic_quota_test".to_string(),
        expires_at_ms: 4_102_444_800_000,
        plan_type: Some("pro".to_string()),
        email_hint: Some("user@example.com".to_string()),
        last_refresh_utc: "2026-11-29T12:00:00Z".to_string(),
        quota_binding: Some(binding),
    };

    let binding_a = CodexSignInBinding::new_random();
    auth_store
        .save_codex(&make_creds(binding_a))
        .expect("save codex creds");

    let trusted_server = isolated_ui_server_with(&tmp, cfg_path.clone(), |opts| {
        opts.auth_store_override = Some(Arc::clone(&auth_store));
        opts.codex_auth_override = Some(Arc::clone(&codex_auth));
        opts.trust_loopback_codex_quota_fixture = true;
    });

    // (a) Authenticated 200 test_connection persists observed x-codex-* limits synchronously.
    assert!(
        trusted_server
            .get_settings_snapshot(None)
            .await
            .expect("initial snapshot")
            .codex_usage_limits
            .is_none()
    );
    let ok_payload = trusted_server
        .test_connection_payload(TestConnectionProvider::Codex)
        .await
        .expect("200 test connection");
    assert!(ok_payload.ok, "expected ok, got: {}", ok_payload.message);

    let after_200 = trusted_server
        .get_settings_snapshot(None)
        .await
        .expect("snapshot after 200")
        .codex_usage_limits
        .expect("limits persisted after 200 test_connection");
    assert_eq!(after_200.five_hour.expect("5h").used_percent, 18.0);
    assert_eq!(
        after_200.five_hour.expect("5h").resets_at,
        Some(2_000_000_300)
    );
    assert_eq!(after_200.weekly.expect("weekly").used_percent, 42.5);
    assert_eq!(
        after_200.weekly.expect("weekly").resets_at,
        Some(2_000_604_800)
    );

    // (b) 429 rate-limited response also persists updated quota headers before returning.
    {
        let mut r = reply_state.lock().expect("reply lock");
        r.status = StatusCode::TOO_MANY_REQUESTS;
        r.five_hour_pct = "100";
        r.weekly_pct = "85";
    }
    let limited_payload = trusted_server
        .test_connection_payload(TestConnectionProvider::Codex)
        .await
        .expect("429 test connection");
    assert!(!limited_payload.ok);
    assert!(
        limited_payload
            .message
            .contains("ChatGPT Codex quota limit reached"),
        "unexpected 429 message: {}",
        limited_payload.message
    );

    let after_429 = trusted_server
        .get_settings_snapshot(None)
        .await
        .expect("snapshot after 429")
        .codex_usage_limits
        .expect("limits persisted after 429 test_connection");
    assert_eq!(after_429.five_hour.expect("5h").used_percent, 100.0);
    assert_eq!(after_429.weekly.expect("weekly").used_percent, 85.0);

    // (c) Untrusted custom base_url (no loopback fixture override) must NOT persist spoofed headers.
    let untrusted_usage_dir = tmp.path().join("usage-untrusted");
    cfg.usage_dir = Some(untrusted_usage_dir.clone());
    cfg.save_secure(&cfg_path)
        .expect("save untrusted usage dir");
    {
        let mut r = reply_state.lock().expect("reply lock");
        r.status = StatusCode::OK;
        r.five_hour_pct = "99";
        r.weekly_pct = "99";
    }
    let untrusted_server = isolated_ui_server_with(&tmp, cfg_path.clone(), |opts| {
        opts.auth_store_override = Some(Arc::clone(&auth_store));
        opts.codex_auth_override = Some(Arc::clone(&codex_auth));
        opts.trust_loopback_codex_quota_fixture = false;
    });
    let untrusted_payload = untrusted_server
        .test_connection_payload(TestConnectionProvider::Codex)
        .await
        .expect("untrusted test connection");
    assert!(untrusted_payload.ok);
    assert!(
        !untrusted_usage_dir.exists(),
        "untrusted backend must not persist quota or create usage_dir"
    );
    assert!(
        CodexQuotaStore::new(&untrusted_usage_dir)
            .expect("store")
            .read(binding_a)
            .expect("read")
            .is_none()
    );

    // (d) Auth replacement while health_check is in flight must NOT persist the stale binding's quota.
    let race_usage_dir = tmp.path().join("usage-race");
    cfg.usage_dir = Some(race_usage_dir.clone());
    cfg.save_secure(&cfg_path).expect("save race usage dir");
    let binding_stale = CodexSignInBinding::new_random();
    let binding_replacement = CodexSignInBinding::new_random();
    auth_store
        .save_codex(&make_creds(binding_stale))
        .expect("save stale binding");

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    {
        let mut r = reply_state.lock().expect("reply lock");
        r.status = StatusCode::OK;
        r.five_hour_pct = "33";
        r.weekly_pct = "44";
        r.gate = Some((Arc::clone(&started), Arc::clone(&release)));
    }

    let server_for_task = trusted_server.clone();
    let test_task = tokio::spawn(async move {
        server_for_task
            .test_connection_payload(TestConnectionProvider::Codex)
            .await
    });
    started.notified().await;
    // Replace auth/codex.json with a new sign-in while health_check is mid-flight.
    auth_store
        .save_codex(&make_creds(binding_replacement))
        .expect("replace codex auth mid-flight");
    release.notify_one();

    let race_payload = test_task
        .await
        .expect("join race task")
        .expect("race test_connection");
    assert!(race_payload.ok);
    let race_store = CodexQuotaStore::new(&race_usage_dir).expect("race store");
    assert!(
        race_store
            .read(binding_stale)
            .expect("read stale")
            .is_none(),
        "stale binding observation must not be persisted after auth replacement"
    );
    assert!(
        race_store
            .read(binding_replacement)
            .expect("read replacement")
            .is_none()
    );
    assert!(
        trusted_server
            .get_settings_snapshot(None)
            .await
            .expect("snapshot after auth race")
            .codex_usage_limits
            .is_none()
    );

    mock_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_settings_reflects_redacted_codex_auth_and_fails_closed_on_corrupt_or_symlink() {
    use companion_core::{
        AUTH_SCHEMA_VERSION, AuthStore, CodexAuthMode, CodexCredentials, FileAuthStore,
        SecretString,
    };

    let tmp = TempDir::new().expect("temp dir");
    let cfg_path = tmp.path().join("config.json");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Authenticated auth/codex.json appears redacted in get_settings_snapshot with zero token leakage.
    let creds = CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("eyJhbGciOiJSUzI1NiJ9.ui_codex_access_secret.sig"),
        refresh_token: SecretString::new("rt_ui_codex_refresh_secret"),
        id_token: Some(SecretString::new(
            "eyJhbGciOiJSUzI1NiJ9.ui_codex_id_secret.sig",
        )),
        account_id: "acct_ui_99887766wxyz".to_string(),
        expires_at_ms: 1_950_000_000_000,
        plan_type: Some("pro".to_string()),
        email_hint: Some("j***@example.com".to_string()),
        last_refresh_utc: "2026-11-26T22:00:00Z".to_string(),
        quota_binding: None,
    };
    auth_store.save_codex(&creds).expect("save codex creds");

    let snap = server
        .get_settings_snapshot(None)
        .await
        .expect("get_settings_snapshot");
    let raw = serde_json::to_string(&snap).expect("serialize snapshot");
    for secret in [
        "ui_codex_access_secret",
        "rt_ui_codex_refresh_secret",
        "ui_codex_id_secret",
        "acct_ui_99887766wxyz",
    ] {
        assert!(!raw.contains(secret), "get_settings leaked '{secret}'");
    }
    assert!(snap.config.providers.codex.authenticated);
    assert_eq!(
        snap.config.providers.codex.account_hint.as_deref(),
        Some("j***@example.com")
    );
    assert_eq!(
        snap.config.providers.codex.plan_type.as_deref(),
        Some("pro")
    );
    assert_eq!(
        snap.config.providers.codex.expires_at_ms,
        Some(1_950_000_000_000)
    );

    // 2. Corrupt auth/codex.json fails closed in get_settings, save_settings, test_connection,
    // and set_launcher_integration without mutating disk.
    fs::write(auth_store.codex_path(), "{corrupt_codex_json").expect("write corrupt");
    assert!(server.get_settings_snapshot(None).await.is_err());
    assert!(
        server
            .test_connection_payload(TestConnectionProvider::Gemini)
            .await
            .is_err()
    );
    assert!(
        server
            .test_connection_payload(TestConnectionProvider::Codex)
            .await
            .is_err()
    );
    assert!(
        server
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
            .is_err()
    );
    assert!(
        server
            .set_launcher_integration_snapshot(true, None)
            .await
            .is_err()
    );
    assert!(
        !cfg_path.exists(),
        "save_settings must not mutate config when auth/codex.json is corrupt"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        fs::remove_file(auth_store.codex_path()).expect("remove corrupt");
        let victim = tmp.path().join("victim-codex.json");
        fs::write(&victim, "victim-codex-sentinel").expect("write victim");
        symlink(&victim, auth_store.codex_path()).expect("symlink codex");

        assert!(server.get_settings_snapshot(None).await.is_err());
        assert!(
            server
                .test_connection_payload(TestConnectionProvider::Gemini)
                .await
                .is_err()
        );
        assert!(
            server
                .test_connection_payload(TestConnectionProvider::Codex)
                .await
                .is_err()
        );
        assert!(
            server
                .set_launcher_integration_snapshot(true, None)
                .await
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(&victim).unwrap(),
            "victim-codex-sentinel"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_settings_codex_patch_persists_and_rejects_invalid_atomically() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    let initial = server
        .get_settings_snapshot(None)
        .await
        .expect("initial snapshot");
    assert_eq!(initial.supported_codex_models.len(), 4);
    assert_eq!(initial.supported_codex_models[0].id, "gpt-6.3-astra");
    assert!(!initial.codex_login_pending);

    // 1. Atomic rejection: valid Gemini API key + invalid Codex base_url writes neither disk file.
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set("test-codex-atomic-key".to_string())),
                            ..Default::default()
                        }),
                        codex: Some(CodexSettingsPatch {
                            base_url: Some("http://evil.example.com".to_string()),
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
    assert!(!cfg_path.exists());
    assert!(!auth_store.gemini_path().exists());

    // 2. Atomic rejection: invalid Codex model ID writes nothing.
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        codex: Some(CodexSettingsPatch {
                            enabled_models: Some(vec!["gemini-4-carbon".to_string()]),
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
    assert!(!cfg_path.exists());

    // 3. Valid Codex patch persists cleanly (including empty enabled_models pause) without touching Gemini.
    let saved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    codex: Some(CodexSettingsPatch {
                        default_model: Some("gpt-6.2-astra".to_string()),
                        enabled_models: Some(vec![
                            "gpt-6.2-astra".to_string(),
                            "gpt-6.1-terra".to_string(),
                        ]),
                        base_url: None,
                        compaction_window: None,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save codex settings");
    assert_eq!(saved.config.providers.codex.default_model, "gpt-6.3-astra");
    assert_eq!(
        saved.config.providers.codex.enabled_models,
        vec!["gpt-6.3-astra", "gpt-6.1-terra"]
    );

    let paused = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    codex: Some(CodexSettingsPatch {
                        enabled_models: Some(vec![]),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("pause codex models");
    assert!(paused.config.providers.codex.enabled_models.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn save_settings_codex_compaction_window_persists_clears_and_rejects_invalid_and_unknown() {
    assert!(
        serde_json::from_str::<SaveSettingsArgs>(
            r#"{"providers":{"codex":{"compaction_window":500000,"unknown_codex_field":1}}}"#
        )
        .is_err(),
        "SaveSettingsArgs must deny unknown fields inside providers.codex"
    );

    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // Patch containing ONLY `{ "providers": { "codex": { "compaction_window": 500000 } } }`.
    let args: SaveSettingsArgs =
        serde_json::from_str(r#"{"providers":{"codex":{"compaction_window":500000}}}"#)
            .expect("deserialize compaction_window patch");
    let saved = server
        .save_settings_snapshot(args, None)
        .await
        .expect("save compaction_window 500000");
    assert_eq!(
        saved.config.providers.codex.compaction_window,
        Some(500_000)
    );
    let on_disk_raw = fs::read_to_string(&cfg_path).expect("read config.json");
    let on_disk: Value = serde_json::from_str(&on_disk_raw).expect("parse config.json");
    assert_eq!(on_disk["providers"]["codex"]["compaction_window"], 500_000);

    // Out-of-range values fail without mutating config.json.
    for invalid in [63_999_u64, 783_701_u64] {
        let invalid_args: SaveSettingsArgs = serde_json::from_str(&format!(
            r#"{{"providers":{{"codex":{{"compaction_window":{invalid}}}}}}}"#
        ))
        .expect("deserialize invalid compaction_window");
        assert!(
            server
                .save_settings_snapshot(invalid_args, None)
                .await
                .is_err(),
            "out-of-range compaction_window {invalid} must fail"
        );
        assert_eq!(
            fs::read_to_string(&cfg_path).expect("re-read config.json"),
            on_disk_raw,
            "failed save must not mutate config.json"
        );
    }

    // Explicit JSON null clears compaction_window back to None and omits it from config.json.
    let clear_args: SaveSettingsArgs =
        serde_json::from_str(r#"{"providers":{"codex":{"compaction_window":null}}}"#)
            .expect("deserialize null compaction_window");
    let cleared = server
        .save_settings_snapshot(clear_args, None)
        .await
        .expect("clear compaction_window");
    assert_eq!(cleared.config.providers.codex.compaction_window, None);
    let cleared_disk: Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read cleared config.json"))
            .expect("parse cleared config.json");
    assert!(
        cleared_disk["providers"]["codex"]
            .get("compaction_window")
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_oauth_lifecycle_and_test_connection_via_ui_server() {
    use companion_providers::{CodexAuthManager, CodexAuthOptions};

    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");

    // Helper: minimal unsigned JWT encoding account_id, plan_type, email, and future exp.
    fn make_test_jwt(payload_json: &str) -> String {
        fn b64url(input: &[u8]) -> String {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = String::new();
            for chunk in input.chunks(3) {
                let b0 = chunk[0] as u32;
                let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
                let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
                let triple = (b0 << 16) | (b1 << 8) | b2;
                out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
                out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
                if chunk.len() > 1 {
                    out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
                }
                if chunk.len() > 2 {
                    out.push(TABLE[(triple & 0x3f) as usize] as char);
                }
            }
            out
        }
        format!(
            "{}.{}.sig",
            b64url(br#"{"alg":"RS256","typ":"JWT"}"#),
            b64url(payload_json.as_bytes())
        )
    }

    let access_jwt = make_test_jwt(
        r#"{"exp":4102444800,"https://api.openai.com/auth":{"chatgpt_account_id":"acct_ui_test_12345","chatgpt_plan_type":"pro"},"https://api.openai.com/profile":{"email":"jack@example.com"}}"#,
    );
    let access_jwt_for_oauth = access_jwt.clone();
    let access_jwt_for_codex = access_jwt.clone();
    let refresh_secret = "rt_ui_secret_should_never_leak";
    let codex_hits = Arc::new(AtomicUsize::new(0));
    let codex_hits_clone = Arc::clone(&codex_hits);

    let mock_router = Router::new()
        .route(
            "/oauth/token",
            post(move || {
                let access = access_jwt_for_oauth.clone();
                async move {
                    axum::Json(json!({
                        "access_token": access,
                        "refresh_token": refresh_secret,
                        "expires_in": 3600
                    }))
                }
            }),
        )
        .route(
            "/responses",
            post(move |headers: axum::http::HeaderMap| {
                let expected_auth = format!("Bearer {access_jwt_for_codex}");
                let hits = Arc::clone(&codex_hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let acct = headers
                        .get("chatgpt-account-id")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == expected_auth && acct == "acct_ui_test_12345" {
                        let sse = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n";
                        (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            sse.to_string(),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            [("content-type", "application/json")],
                            r#"{"error":{"message":"unauthorized"}}"#.to_string(),
                        )
                    }
                }
            }),
        );
    let (mock_port, mock_handle) = spawn_mock_http(mock_router).await;
    tokio::task::yield_now().await;

    let mut cfg = config_with_port(free_closed_port().await);
    cfg.providers.codex.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&cfg_path).expect("save config");

    let auth_store: Arc<dyn AuthStore> =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("file auth store"));
    let codex_auth = Arc::new(
        CodexAuthManager::with_options(
            Arc::clone(&auth_store),
            CodexAuthOptions {
                oauth_issuer: format!("http://127.0.0.1:{mock_port}"),
                callback_bind_port: 0,
                ..CodexAuthOptions::default()
            },
        )
        .expect("codex auth manager"),
    );

    let server = isolated_ui_server_with(&tmp, cfg_path.clone(), |o| {
        o.auth_store_override = Some(Arc::clone(&auth_store));
        o.codex_auth_override = Some(Arc::clone(&codex_auth));
    });

    // 1. Unauthenticated Codex test_connection fails cleanly without contacting upstream.
    let unauth = server
        .test_connection_payload(TestConnectionProvider::Codex)
        .await
        .expect("unauth codex test");
    assert!(!unauth.ok);
    assert_eq!(codex_hits.load(Ordering::SeqCst), 0);

    // 2. start_codex_login -> pending == true -> cancel_codex_login_snapshot -> pending == false.
    let started1 = server.start_codex_login().await.expect("start login 1");
    assert!(started1.authorize_url.contains("/oauth/authorize?"));
    assert!(started1.callback_listening);
    assert!(!started1.manual_fallback);
    assert!(
        server
            .get_settings_snapshot(None)
            .await
            .expect("pending snap")
            .codex_login_pending
    );

    let canceled = server
        .cancel_codex_login_snapshot(None)
        .await
        .expect("cancel login");
    assert!(!canceled.codex_login_pending);
    assert!(!canceled.config.providers.codex.authenticated);

    // 3. start_codex_login + complete_codex_login_snapshot via manual callback URL.
    let started2 = server.start_codex_login().await.expect("start login 2");
    let state_param = started2
        .authorize_url
        .split('&')
        .find_map(|kv| kv.strip_prefix("state="))
        .expect("state query param")
        .to_string();
    let completed = server
        .complete_codex_login_snapshot(
            &format!("http://localhost:1455/auth/callback?code=authcode-123&state={state_param}"),
            None,
        )
        .await
        .expect("complete codex login");
    assert!(!completed.codex_login_pending);
    assert!(completed.config.providers.codex.authenticated);
    assert_eq!(
        completed.config.providers.codex.plan_type.as_deref(),
        Some("pro")
    );
    assert_eq!(
        completed.config.providers.codex.account_hint.as_deref(),
        Some("jack@example.com")
    );
    let completed_raw = serde_json::to_string(&completed).expect("serialize completed");
    assert!(!completed_raw.contains(&access_jwt));
    assert!(!completed_raw.contains(refresh_secret));

    // 4. Authenticated Codex test_connection succeeds against mock Responses server.
    let ok = server
        .test_connection_payload(TestConnectionProvider::Codex)
        .await
        .expect("authed codex test");
    assert!(ok.ok, "expected ok, got: {}", ok.message);
    assert_eq!(ok.message, "Connected \u{00b7} OpenAI Codex");
    assert!(!ok.message.contains("http://") && !ok.message.contains("https://"));
    assert!(!ok.message.contains(&access_jwt));
    assert!(!ok.message.contains(refresh_secret));
    assert_eq!(codex_hits.load(Ordering::SeqCst), 1);

    // 5. disconnect_codex_snapshot clears auth/codex.json and resets authenticated.
    let disconnected = server
        .disconnect_codex_snapshot(None)
        .await
        .expect("disconnect codex");
    assert!(!disconnected.config.providers.codex.authenticated);
    assert!(!disconnected.codex_login_pending);
    assert!(auth_store.load_codex().expect("load codex").is_none());

    mock_handle.abort();
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn codex_l1_fallback_survives_transient_db_err_without_masking_ok_none() {
    use companion_core::codex_quota::CodexQuotaStore;
    use companion_core::{
        AUTH_SCHEMA_VERSION, CodexAuthMode, CodexCredentials, CodexRateLimitObservation,
        CodexRateLimitsSnapshot, CodexSignInBinding, SecretString,
    };

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.save_secure(&cfg_path).expect("save config");
    let auth_store: Arc<dyn AuthStore> =
        Arc::new(FileAuthStore::for_config_path(&cfg_path).expect("auth store"));
    let server = isolated_ui_server_with(&tmp, cfg_path, |opts| {
        opts.auth_store_override = Some(Arc::clone(&auth_store));
    });

    let binding = CodexSignInBinding::new_random();
    let creds = CodexCredentials {
        schema_version: AUTH_SCHEMA_VERSION,
        auth_mode: CodexAuthMode::ChatGptOAuth,
        access_token: SecretString::new("synthetic-access"),
        refresh_token: SecretString::new("synthetic-refresh"),
        id_token: None,
        account_id: "synthetic-account".to_string(),
        expires_at_ms: 4_102_444_800_000,
        plan_type: None,
        email_hint: None,
        last_refresh_utc: "2025-05-15T12:00:00Z".to_string(),
        quota_binding: Some(binding),
    };
    auth_store.save_codex(&creds).expect("save codex");

    let expected: Value = serde_json::from_str(include_str!(
        "../../../../ui/tests/fixtures/settings_codex_usage_limits.json"
    ))
    .expect("fixture");
    let limits: CodexRateLimitsSnapshot = serde_json::from_value(expected.clone()).expect("limits");
    CodexQuotaStore::new(&usage_dir)
        .expect("store")
        .start_writer()
        .expect("writer")
        .record(&CodexRateLimitObservation {
            binding,
            dispatch_seq: 1,
            limits,
        })
        .expect("seed");

    // 1. Healthy DB read populates L1 fallback.
    let s1 = server.get_settings_snapshot(None).await.expect("snap 1");
    assert!(s1.codex_usage_limits.is_some());

    // 2. Replace codex-quota.db with a directory to force a deterministic DB read Err -> L1 served.
    let db_path = usage_dir.join("codex-quota.db");
    let backup_path = usage_dir.join("codex-quota.db.bak");
    std::fs::rename(&db_path, &backup_path).expect("move db");
    std::fs::create_dir(&db_path).expect("create dir at db path");
    let s_err = server.get_settings_snapshot(None).await.expect("snap err");
    assert!(
        s_err.codex_usage_limits.is_some(),
        "L1 fallback must survive transient DB read Err"
    );

    // 3. Remove bogus dir (missing DB => Ok(None)) -> L1 MUST NOT mask Ok(None).
    std::fs::remove_dir(&db_path).expect("remove dir");
    let s_none = server.get_settings_snapshot(None).await.expect("snap none");
    assert!(
        s_none.codex_usage_limits.is_none(),
        "L1 fallback must never mask Ok(None)"
    );
}
