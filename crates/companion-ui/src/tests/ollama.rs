use super::*;

#[tokio::test]
async fn save_settings_ollama_patch_persists_preserves_clears_and_rejects_invalid_or_placeholder() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Key-only save when config.json absent -> creates 0700 auth/ and 0600 auth/ollama.json WITHOUT config.json.
    let secret = "ol_test_valid_key_1234";
    let key_only = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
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
        .expect("ollama key-only save");
    assert!(
        !cfg_path.exists(),
        "key-only save must not create config.json"
    );
    assert!(auth_store.ollama_path().is_file());
    assert!(key_only.config.providers.ollama.api_key_configured);
    assert_eq!(
        key_only.config.providers.ollama.api_key_hint.as_deref(),
        Some("ol_t...1234")
    );
    assert_eq!(key_only.supported_ollama_models.len(), 12);
    assert_eq!(
        key_only.supported_ollama_models[0].id,
        "deepseek-v4-pro:0813"
    );
    assert_eq!(
        key_only.supported_ollama_models[1].id,
        "deepseek-v4.1-flash"
    );
    let raw_snap = serde_json::to_string(&key_only).expect("serialize");
    assert!(!raw_snap.contains(secret));

    #[cfg(unix)]
    {
        assert_eq!(
            fs::metadata(auth_store.auth_dir().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(auth_store.ollama_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // 2. Combined api_key + default_model + enabled_models (incl. [] pause) persists both without leaking plaintext.
    let secret2 = "ol_test_updated_key_5678";
    let combined = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set(secret2.to_string())),
                        default_model: Some("gemma4:31b".to_string()),
                        enabled_models: Some(vec![]),
                        base_url: None,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("combined ollama save");
    assert!(cfg_path.is_file());
    assert!(combined.config.providers.ollama.api_key_configured);
    assert_eq!(
        combined.config.providers.ollama.api_key_hint.as_deref(),
        Some("ol_t...5678")
    );
    assert_eq!(combined.config.providers.ollama.default_model, "gemma4:31b");
    assert!(combined.config.providers.ollama.enabled_models.is_empty());
    let cfg_disk = fs::read_to_string(&cfg_path).expect("read config.json");
    assert!(!cfg_disk.contains(secret2));

    // 3. Omitting api_key preserves existing key; invalid/placeholder/bad model/bad base_url fail atomically.
    let model_only = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
                        enabled_models: Some(vec!["glm-5.3".to_string(), "gemma4:31b".to_string()]),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("model-only save");
    assert!(model_only.config.providers.ollama.api_key_configured);
    assert_eq!(
        model_only.config.providers.ollama.api_key_hint.as_deref(),
        Some("ol_t...5678")
    );
    assert_eq!(
        model_only.config.providers.ollama.enabled_models,
        vec!["glm-5.3", "gemma4:31b"]
    );

    for bad_key in [
        "",
        "   ",
        "bad key with spaces",
        "bad\nkey",
        companion_core::PROXY_PLACEHOLDER_API_KEY,
    ] {
        assert!(
            server
                .save_settings_snapshot(
                    SaveSettingsArgs {
                        providers: Some(ProvidersSettingsPatch {
                            ollama: Some(OllamaSettingsPatch {
                                api_key: Some(ApiKeyPatch::Set(bad_key.to_string())),
                                default_model: Some("kimi-k3.1-pro".to_string()),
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
            "bad key {bad_key:?} must fail"
        );
    }
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        ollama: Some(OllamaSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set(
                                "ol_should_not_persist_9999".to_string()
                            )),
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
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        ollama: Some(OllamaSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set(
                                "ol_should_not_persist_9999".to_string()
                            )),
                            default_model: Some("gemini-4-carbon".to_string()),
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
    assert_eq!(
        auth_store
            .load_ollama()
            .expect("load ollama")
            .expect("preserved")
            .api_key
            .expose(),
        secret2
    );

    // 4. Clearing key removes auth/ollama.json cleanly.
    let cleared = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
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
        .expect("clear ollama key");
    assert!(!cleared.config.providers.ollama.api_key_configured);
    assert_eq!(cleared.config.providers.ollama.api_key_hint, None);
    assert!(!auth_store.ollama_path().exists());
}

#[tokio::test]
async fn save_settings_rolls_back_ollama_auth_on_config_failure_and_fails_closed_on_corrupt_or_symlink()
 {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_dir = tmp.path().join("cfg");
    fs::create_dir_all(&cfg_dir).expect("mkdir");
    let cfg_path = cfg_dir.join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save initial config");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Read-only config dir rollback on Unix for Day-0 Set, Set-over-existing, and Clear-over-existing.
    #[cfg(unix)]
    {
        struct DirModeGuard<'a>(&'a Path);
        impl Drop for DirModeGuard<'_> {
            fn drop(&mut self) {
                let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o700));
            }
        }

        // Day-0 Set -> config write fails -> auth/ollama.json rolled back to absent
        fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o500)).expect("chmod 0500");
        let guard = DirModeGuard(&cfg_dir);
        assert!(
            server
                .save_settings_snapshot(
                    SaveSettingsArgs {
                        providers: Some(ProvidersSettingsPatch {
                            ollama: Some(OllamaSettingsPatch {
                                api_key: Some(ApiKeyPatch::Set(
                                    "ol_rollback_day0_1111".to_string()
                                )),
                                default_model: Some("glm-5.3".to_string()),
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
        drop(guard);
        assert!(auth_store.load_ollama().unwrap().is_none());

        // Seed existing key + Gemini key, then fail config write on Set-over-existing and Clear-over-existing
        let old_ol = companion_core::OllamaCredentials::parse("ol_old_existing_2222").unwrap();
        let old_gem = GeminiCredentials::new(ApiKey::parse_strict("AIzaSyOldGemini2222").unwrap());
        auth_store.save_ollama(&old_ol).expect("seed ollama");
        auth_store.save_gemini(&old_gem).expect("seed gemini");

        fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o500)).expect("chmod 0500");
        let guard2 = DirModeGuard(&cfg_dir);
        assert!(
            server
                .save_settings_snapshot(
                    SaveSettingsArgs {
                        providers: Some(ProvidersSettingsPatch {
                            gemini: Some(GeminiSettingsPatch {
                                api_key: Some(ApiKeyPatch::Set("AIzaSyNewGemini3333".to_string())),
                                ..Default::default()
                            }),
                            ollama: Some(OllamaSettingsPatch {
                                api_key: Some(ApiKeyPatch::Set("ol_new_existing_3333".to_string())),
                                default_model: Some("gemma4:31b".to_string()),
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
                .save_settings_snapshot(
                    SaveSettingsArgs {
                        providers: Some(ProvidersSettingsPatch {
                            ollama: Some(OllamaSettingsPatch {
                                api_key: Some(ApiKeyPatch::Clear),
                                default_model: Some("kimi-k3.1-pro".to_string()),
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
        drop(guard2);
        assert_eq!(
            auth_store.load_ollama().unwrap().unwrap().api_key.expose(),
            "ol_old_existing_2222"
        );
        assert_eq!(
            auth_store.load_gemini().unwrap().unwrap().api_key.expose(),
            "AIzaSyOldGemini2222"
        );
        auth_store.clear_gemini().expect("clear gemini");
    }

    // 2. Corrupt auth/ollama.json fails closed across get_settings, save_settings (when ollama.api_key omitted),
    //    test_connection, and set_launcher_integration without mutating gemini.json.
    auth_store
        .save_ollama(&companion_core::OllamaCredentials::parse("ol_before_corrupt_4444").unwrap())
        .expect("seed");
    fs::write(auth_store.ollama_path(), "{corrupt_ollama_json").expect("write corrupt");

    assert!(server.get_settings_snapshot(None).await.is_err());
    assert!(
        server
            .test_connection_payload(TestConnectionProvider::Ollama)
            .await
            .is_err()
    );
    assert!(
        server
            .test_connection_payload(TestConnectionProvider::Gemini)
            .await
            .is_err()
    );
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set("AIzaSyShouldRollbackGem1".to_string())),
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
        auth_store.load_gemini().unwrap().is_none(),
        "failed save due to corrupt ollama.json must not leave gemini.json mutated"
    );
    assert!(
        server
            .set_launcher_integration_snapshot(true, None)
            .await
            .is_err()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        fs::remove_file(auth_store.ollama_path()).expect("remove corrupt");
        let victim = tmp.path().join("victim-ollama.json");
        fs::write(&victim, "victim-ollama-sentinel").expect("write victim");
        symlink(&victim, auth_store.ollama_path()).expect("symlink ollama");

        assert!(server.get_settings_snapshot(None).await.is_err());
        assert!(
            server
                .test_connection_payload(TestConnectionProvider::Ollama)
                .await
                .is_err()
        );
        assert!(
            server
                .save_settings_snapshot(
                    SaveSettingsArgs {
                        providers: Some(ProvidersSettingsPatch {
                            gemini: Some(GeminiSettingsPatch {
                                api_key: Some(ApiKeyPatch::Set(
                                    "AIzaSyShouldNotWriteSymlink1".to_string()
                                )),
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
        assert!(auth_store.load_gemini().unwrap().is_none());
        assert!(
            server
                .set_launcher_integration_snapshot(true, None)
                .await
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(&victim).unwrap(),
            "victim-ollama-sentinel"
        );
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_balance_lifecycle_clears_on_key_change_and_persists_on_test_connection() {
    use std::time::{SystemTime, UNIX_EPOCH};

    use axum::response::IntoResponse;
    use companion_core::OLLAMA_QUOTA_DB_FILENAME;
    use companion_core::ollama_quota::OllamaQuotaStore;

    let now_epoch_ms = || -> u64 {
        u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    };

    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let quota_db_path = usage_dir.join(OLLAMA_QUOTA_DB_FILENAME);
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");

    let hits = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(std::sync::Mutex::new("ok_1"));
    let gate = Arc::new(tokio::sync::Mutex::new(false));
    let notify = Arc::new(tokio::sync::Notify::new());

    let hits_c = Arc::clone(&hits);
    let mode_c = Arc::clone(&mode);
    let gate_c = Arc::clone(&gate);
    let notify_c = Arc::clone(&notify);
    let router = Router::new().route(
        "/api/balance",
        get(move |headers: axum::http::HeaderMap| {
            let hits = Arc::clone(&hits_c);
            let mode = Arc::clone(&mode_c);
            let gate = Arc::clone(&gate_c);
            let notify = Arc::clone(&notify_c);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let should_wait = *gate.lock().await;
                if should_wait {
                    notify.notified().await;
                }
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let current_mode = *mode.lock().unwrap();
                match current_mode {
                    "ok_1" if auth == "Bearer ol_key_alpha_1111" => (
                        StatusCode::OK,
                        [(axum::http::header::RETRY_AFTER, "0")],
                        r#"{"plan":"pro","included":{"balance_usd":18.5,"allowance_usd":20.0,"period":{"until":"2027-01-01T00:00:00Z"}},"purchased":{"balance_usd":4.25}}"#,
                    )
                        .into_response(),
                    "429" => {
                        let mut resp = (
                            StatusCode::TOO_MANY_REQUESTS,
                            r#"{"error":"rate limited"}"#,
                        )
                            .into_response();
                        resp.headers_mut().insert(
                            axum::http::header::RETRY_AFTER,
                            axum::http::HeaderValue::from_static("300"),
                        );
                        resp
                    }
                    "401" => (
                        StatusCode::UNAUTHORIZED,
                        r#"{"error":"invalid api key"}"#,
                    )
                        .into_response(),
                    _ => (
                        StatusCode::OK,
                        r#"{"included":{"balance_usd":9.0,"allowance_usd":20.0}}"#,
                    )
                        .into_response(),
                }
            }
        }),
    );
    let (mock_port, mock_handle) = spawn_mock_http(router).await;
    tokio::task::yield_now().await;

    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.ollama.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&cfg_path).expect("save config");

    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Missing key test_connection(Ollama) returns ok=false with 0 HTTP calls and never creates usage_dir/DB.
    let unauth = server
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("unauth test");
    assert!(!unauth.ok);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(!usage_dir.exists());
    assert!(!quota_db_path.exists());

    // 2. Save KeyA -> test_connection(Ollama) 200 persists snapshot to ollama-quota.db -> projected in get_settings.
    server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("ol_key_alpha_1111".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save key alpha");

    let before_ms = now_epoch_ms();
    let ok = server
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("authed test");
    assert!(ok.ok, "expected ok, got: {}", ok.message);
    assert_eq!(ok.message, "Connected \u{00b7} Ollama Cloud");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let snap = server
        .get_settings_snapshot(None)
        .await
        .expect("snapshot with balance");
    let bal = snap.ollama_balance.expect("ollama_balance populated");
    assert!(!bal.refreshing);
    assert_eq!(bal.last_error, None);
    assert!(bal.next_allowed_poll_at_ms >= before_ms + 120_000);
    let inc = bal.snapshot.as_ref().unwrap().included.as_ref().unwrap();
    assert!((inc.balance_usd - 18.5).abs() < 1e-9);
    assert!((inc.allowance_usd - 20.0).abs() < 1e-9);
    assert_eq!(
        bal.snapshot.as_ref().unwrap().purchased_balance_usd,
        Some(4.25)
    );

    // 3. 429 with Retry-After: 300 preserves stale snapshot and sets next_allowed_poll_at_ms >= now + 300_000.
    *mode.lock().unwrap() = "429";
    let t429_before = now_epoch_ms();
    let rate_limited = server
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("429 payload");
    assert!(!rate_limited.ok);
    let snap_429 = server
        .get_settings_snapshot(None)
        .await
        .expect("snap after 429")
        .ollama_balance
        .expect("stale preserved");
    assert_eq!(
        snap_429
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        18.5
    );
    assert!(snap_429.last_error.is_some());
    assert!(snap_429.next_allowed_poll_at_ms >= t429_before + 300_000);

    // 4. 401 is a terminal auth error: clears L1 + L2 snapshot, bumps generation, and sets last_error.
    let gen_before_401 = server.ollama_balance.generation();
    *mode.lock().unwrap() = "401";
    let unauth_401 = server
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("401 payload");
    assert!(!unauth_401.ok);
    assert!(server.ollama_balance.generation() > gen_before_401);
    let snap_401 = server
        .get_settings_snapshot(None)
        .await
        .expect("snap after 401")
        .ollama_balance
        .expect("401 status retained with error");
    assert!(snap_401.snapshot.is_none());
    assert!(snap_401.last_error.is_some());
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .and_then(|r| r.snapshot)
            .is_none(),
        "401 must clear persisted L2 snapshot so bridge readers never serve revoked-key data"
    );

    // 5. Same key + unchanged base_url preserves ollama-quota.db; failed save preserves ollama-quota.db.
    server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("ol_key_alpha_1111".to_string())),
                        base_url: Some(format!("http://127.0.0.1:{mock_port}")),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("same key save");
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_some()
    );
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        ollama: Some(OllamaSettingsPatch {
                            api_key: Some(ApiKeyPatch::Clear),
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
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_some(),
        "failed save must not clear ollama-quota.db"
    );

    // 6. Changing key clears ollama-quota.db; auth-race guard skips persisting stale fetch after key change.
    *mode.lock().unwrap() = "ok_2";
    *gate.lock().await = true;
    let server_arc = Arc::new(server);
    let s_test = Arc::clone(&server_arc);
    let test_fut = tokio::spawn(async move {
        s_test
            .test_connection_payload(TestConnectionProvider::Ollama)
            .await
    });
    // Wait until mock handler has started and is parked on Notify
    let start_hits = hits.load(Ordering::SeqCst);
    for _ in 0..100 {
        if hits.load(Ordering::SeqCst) > start_hits {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(hits.load(Ordering::SeqCst) > start_hits);

    // Replace key while test_connection(Ollama) is in flight -> clears quota DB.
    server_arc
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("ol_key_beta_2222".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("replace key to beta");
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_none(),
        "replacing Ollama key must clear ollama-quota.db"
    );

    // Release in-flight Alpha test_connection -> auth-race guard must discard result and NOT write to DB.
    *gate.lock().await = false;
    notify.notify_waiters();
    let _ = test_fut.await.expect("join test_fut");
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_none(),
        "stale Alpha fetch must not write to ollama-quota.db after key changed to Beta"
    );

    // 7. Run fresh test_connection for Beta, then verify base_url change and Clear also clear ollama-quota.db.
    let ok_beta = server_arc
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("beta test");
    assert!(ok_beta.ok);
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_some()
    );

    server_arc
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
                        base_url: Some("https://ollama.com".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("base_url change");
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_none(),
        "changing Ollama base_url must clear ollama-quota.db"
    );

    // Restore base_url to mock, fetch, then test Clear.
    server_arc
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
                        base_url: Some(format!("http://127.0.0.1:{mock_port}")),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("restore mock base_url");
    server_arc
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("beta test 2");
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_some()
    );

    let cleared = server_arc
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    ollama: Some(OllamaSettingsPatch {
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
    assert!(cleared.ollama_balance.is_none());
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .unwrap()
            .read()
            .unwrap()
            .is_none()
    );

    let _ = auth_store;
    mock_handle.abort();
}

#[test]
fn swr_quota_slot_fingerprint_preserves_l1_on_transient_error_and_clears_on_binding_change() {
    use crate::swr_quota::{SwrQuotaSlot, compute_binding_fingerprint, sanitize_quota_error};

    let slot: SwrQuotaSlot<u32> = SwrQuotaSlot::new();
    let fp1 = compute_binding_fingerprint("ollama_secret_alpha", "https://ollama.com");
    let fp2 = compute_binding_fingerprint("ollama_secret_beta", "https://ollama.com");
    assert_ne!(fp1, fp2);
    assert_eq!(
        fp1,
        compute_binding_fingerprint("ollama_secret_alpha", "https://ollama.com")
    );

    let (changed, needs_l2) = slot.ensure_binding(fp1);
    assert!(!changed);
    assert!(needs_l2);
    let gen0 = slot.generation();

    assert!(slot.apply_success(fp1, Some(gen0), 42, 1_000, 121_000));
    let snap = slot.snapshot(fp1).expect("bound snapshot");
    assert_eq!(snap.value, Some(42));
    assert_eq!(snap.fetched_at_ms, Some(1_000));
    assert_eq!(snap.last_error, None);

    // Transient error preserves value and fetched_at_ms, stores sanitized error.
    let long_err = format!("timeout\n{}\t", "x".repeat(300));
    assert!(slot.apply_transient_error(fp1, Some(gen0), 122_000, 137_000, &long_err));
    let stale = slot.snapshot(fp1).expect("stale snapshot");
    assert_eq!(stale.value, Some(42));
    assert_eq!(stale.fetched_at_ms, Some(1_000));
    assert_eq!(stale.next_allowed_poll_at_ms, 137_000);
    assert_eq!(
        stale.last_error.as_deref(),
        Some(sanitize_quota_error(&long_err).as_str())
    );
    assert!(stale.last_error.unwrap().len() <= 256);

    // Binding change clears L1 and bumps generation.
    let (changed, needs_l2) = slot.ensure_binding(fp2);
    assert!(changed);
    assert!(needs_l2);
    assert!(slot.generation() > gen0);
    assert!(slot.snapshot(fp1).is_none());
    let fresh = slot.snapshot(fp2).expect("new binding snapshot");
    assert_eq!(fresh.value, None);
    assert_eq!(fresh.last_error, None);

    // Stale generation write for old binding is rejected.
    assert!(!slot.apply_success(fp1, Some(gen0), 99, 200_000, 320_000));
    assert_eq!(slot.snapshot(fp2).unwrap().value, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_l1_survives_l2_failure_and_uses_short_backoff_on_500() {
    let mode = Arc::new(std::sync::Mutex::new("ok"));
    let mode_ref = Arc::clone(&mode);
    let app = axum::Router::new().route(
        "/api/balance",
        axum::routing::get(move || {
            let mode_ref = Arc::clone(&mode_ref);
            async move {
                match *mode_ref.lock().unwrap() {
                    "ok" => (
                        axum::http::StatusCode::OK,
                        r#"{"included":{"balance_usd":12.5,"allowance_usd":20.0}}"#,
                    ),
                    _ => (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        r#"{"error":"boom"}"#,
                    ),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let mock_port = listener.local_addr().unwrap().port();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("temp dir");
    let config_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.ollama.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&config_path).expect("save config");
    let auth_store = FileAuthStore::for_config_path(&config_path).expect("auth store");
    auth_store
        .save_ollama(&companion_core::OllamaCredentials::parse("ol_test_l1_key_1234").expect("key"))
        .expect("save ollama key");

    let server = isolated_ui_server(&tmp, config_path);

    // Populate L1 + L2 via test_connection.
    let res = server
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("test ok");
    assert!(res.ok);

    // Delete L2 DB to prove subsequent reads serve L1 without disappearing.
    let db_path = companion_core::ollama_quota::OllamaQuotaStore::new(&usage_dir)
        .expect("store")
        .db_path()
        .to_path_buf();
    std::fs::remove_file(&db_path).expect("remove db");
    let from_l1 = server
        .get_settings_snapshot(None)
        .await
        .expect("snap from l1")
        .ollama_balance
        .expect("l1 balance");
    assert_eq!(
        from_l1
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        12.5
    );

    // Transient 500 preserves L1 snapshot and uses short 15s backoff (not 120s).
    *mode.lock().unwrap() = "500";
    let before_500 = crate::tools::current_epoch_ms();
    let res_500 = server
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("test 500");
    assert!(!res_500.ok);
    let after_500 = server
        .get_settings_snapshot(None)
        .await
        .expect("snap after 500")
        .ollama_balance
        .expect("stale l1 balance");
    assert_eq!(
        after_500
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        12.5
    );
    assert!(after_500.last_error.is_some());
    assert!(after_500.next_allowed_poll_at_ms >= before_500 + 15_000);
    assert!(after_500.next_allowed_poll_at_ms < before_500 + 60_000);

    mock_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_ollama_401_clears_l1_and_l2_without_self_abort() {
    let app = axum::Router::new().route(
        "/api/balance",
        axum::routing::get(|| async {
            (
                axum::http::StatusCode::UNAUTHORIZED,
                r#"{"error":"revoked key"}"#,
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let mock_port = listener.local_addr().unwrap().port();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("temp dir");
    let config_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.providers.ollama.base_url = format!("http://127.0.0.1:{mock_port}");
    cfg.save_secure(&config_path).expect("save config");
    let auth_store = FileAuthStore::for_config_path(&config_path).expect("auth store");
    auth_store
        .save_ollama(&companion_core::OllamaCredentials::parse("ol_bg_401_key_1234").expect("key"))
        .expect("save key");

    // Seed an expired balance snapshot into L2 so background refresh fires immediately.
    use companion_core::ollama_quota::OllamaQuotaStore;
    use companion_core::{OllamaBalanceSnapshot, OllamaIncludedUsdBalance};
    let now_ms = crate::tools::current_epoch_ms();
    OllamaQuotaStore::new(&usage_dir)
        .expect("store")
        .record_success(
            &OllamaBalanceSnapshot {
                included: Some(OllamaIncludedUsdBalance {
                    balance_usd: 19.0,
                    allowance_usd: 20.0,
                    period_from: None,
                    period_until: None,
                }),
                ..Default::default()
            },
            now_ms.saturating_sub(200_000),
            now_ms.saturating_sub(1_000),
        )
        .expect("seed expired L2");

    let server = Arc::new(isolated_ui_server(&tmp, config_path));
    let mut snap = server
        .get_settings_snapshot(None)
        .await
        .expect("initial snap");
    assert!(snap.ollama_balance.as_ref().unwrap().snapshot.is_some());
    let gen_before = server.ollama_balance.generation();

    server.schedule_ollama_balance_refresh(&mut snap);
    assert!(snap.ollama_balance.as_ref().unwrap().refreshing);

    let mut settled = None;
    for _ in 0..100 {
        let s = server.get_settings_snapshot(None).await.expect("poll snap");
        if let Some(bal) = s.ollama_balance
            && !bal.refreshing
            && bal.last_error.is_some()
        {
            settled = Some(bal);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let settled = settled.expect("background 401 should finish without self-abort");
    assert!(server.ollama_balance.generation() > gen_before);
    assert!(
        settled.snapshot.is_none(),
        "L1 snapshot must be cleared on 401"
    );
    assert!(
        OllamaQuotaStore::new(&usage_dir)
            .expect("store")
            .read()
            .expect("read")
            .and_then(|r| r.snapshot)
            .is_none(),
        "L2 snapshot must be cleared on background 401"
    );

    mock_handle.abort();
}
