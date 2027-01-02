use super::*;

#[tokio::test]
async fn get_settings_never_returns_plaintext_api_key() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let secret = "test-super-secret-gemini-key-9876";
    let cfg = config_with_port(free_closed_port().await);
    cfg.save_secure(&cfg_path).expect("save");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    auth_store
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict(secret).expect("key"),
        ))
        .expect("save gemini auth");

    let server = isolated_ui_server(&tmp, cfg_path);
    let snap = server.get_settings_snapshot(None).await.expect("snapshot");
    let raw = serde_json::to_string(&snap).expect("serialize");
    assert!(!raw.contains(secret), "plaintext API key leaked: {raw}");
    assert!(snap.config.providers.gemini.api_key_configured);
    assert_eq!(
        snap.config.providers.gemini.api_key_hint.as_deref(),
        Some("test...9876")
    );
}

#[tokio::test]
async fn save_settings_persists_preserves_clears_and_rejects_invalid_or_placeholder_keys() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let closed_port = free_closed_port().await;
    config_with_port(closed_port)
        .save_secure(&cfg_path)
        .expect("save initial");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");

    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Set API key + model + account_plan.
    let saved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                account_plan: Some(AccountPlan::Personal),
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("test-valid-key-abcd".to_string())),
                        default_model: Some("gemini-4-neon".to_string()),
                        enabled_models: Some(vec!["gemini-4-neon".to_string()]),
                        base_url: None,
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save valid");
    assert!(saved.config.providers.gemini.api_key_configured);
    assert_eq!(
        saved.config.providers.gemini.api_key_hint.as_deref(),
        Some("test...abcd")
    );
    assert_eq!(saved.config.providers.gemini.default_model, "gemini-4-neon");
    assert_eq!(saved.account_plan.mode, AccountPlanMode::Personal);

    let raw_cfg = fs::read_to_string(&cfg_path).expect("read config.json");
    assert!(!raw_cfg.contains("test-valid-key-abcd"));
    assert!(!raw_cfg.contains("api_key"));
    assert_eq!(
        auth_store
            .load_gemini()
            .expect("load auth")
            .expect("saved creds")
            .api_key
            .expose(),
        "test-valid-key-abcd"
    );
    #[cfg(unix)]
    {
        assert_eq!(
            fs::metadata(&cfg_path)
                .expect("cfg metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(auth_store.auth_dir().unwrap())
                .expect("auth dir metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(auth_store.gemini_path())
                .expect("auth file metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // 2. Omitting api_key preserves existing key.
    let preserved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        default_model: Some("gemini-5-pro".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("preserve key");
    assert!(preserved.config.providers.gemini.api_key_configured);
    assert_eq!(
        preserved.config.providers.gemini.default_model,
        "gemini-5-pro"
    );
    assert_eq!(
        auth_store
            .load_gemini()
            .expect("reload auth after preserve")
            .expect("preserved creds")
            .api_key
            .expose(),
        "test-valid-key-abcd"
    );

    // 3. Rejects placeholder key, blank key, conflicting account_plan + cloudcode.upstream, and non-loopback host.
    let placeholder_err = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("agy-companion-local".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("placeholder must fail");
    assert!(placeholder_err.to_lowercase().contains("placeholder"));

    for blank in ["", "   "] {
        assert!(
            server
                .save_settings_snapshot(
                    SaveSettingsArgs {
                        providers: Some(ProvidersSettingsPatch {
                            gemini: Some(GeminiSettingsPatch {
                                api_key: Some(ApiKeyPatch::Set(blank.to_string())),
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
            "blank key {blank:?} must fail"
        );
        assert_eq!(
            auth_store
                .load_gemini()
                .expect("reload auth after blank rejection")
                .expect("key preserved after blank rejection")
                .api_key
                .expose(),
            "test-valid-key-abcd"
        );
    }

    let conflict_err = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                account_plan: Some(AccountPlan::Auto),
                cloudcode: Some(CloudCodeSettingsPatch {
                    upstream: Some("auto".to_string()),
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("conflict must fail");
    assert!(conflict_err.contains("cannot specify both"));

    let host_err = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                proxy: Some(ProxySettingsPatch {
                    host: Some("0.0.0.0".to_string()),
                    port: None,
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect_err("0.0.0.0 must fail");
    assert!(!host_err.is_empty());

    // 4. Clear key explicitly.
    let cleared = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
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
    assert!(!cleared.config.providers.gemini.api_key_configured);
    assert!(cleared.config.providers.gemini.api_key_hint.is_none());
    assert!(
        auth_store
            .load_gemini()
            .expect("reload auth after clear")
            .is_none()
    );
    assert!(!auth_store.gemini_path().exists());
}

#[test]
fn save_settings_args_denies_unknown_fields_at_every_nesting_level() {
    for bad in [
        r#"{"unknown_root": 1}"#,
        r#"{"proxy": {"unknown_proxy": 1}}"#,
        r#"{"cloudcode": {"unknown_cc": 1}}"#,
        r#"{"providers": {"unknown_provider": {}}}"#,
        r#"{"providers": {"gemini": {"unknown_gemini": 1}}}"#,
        r#"{"providers": {"codex": {"unknown_codex": 1}}}"#,
        r#"{"providers": {"ollama": {"unknown_ollama": 1}}}"#,
    ] {
        assert!(
            serde_json::from_str::<SaveSettingsArgs>(bad).is_err(),
            "must reject unknown field: {bad}"
        );
    }
    assert!(serde_json::from_str::<GetUsageArgs>(r#"{"range":"7d","extra":1}"#).is_err());
    assert!(
        serde_json::from_str::<TestConnectionArgs>(r#"{"provider":"gemini","extra":1}"#).is_err()
    );
    assert!(serde_json::from_str::<TestConnectionArgs>(r#"{"provider":"unknown"}"#).is_err());
    assert_eq!(
        serde_json::from_str::<TestConnectionArgs>(r#"{}"#).expect("default provider"),
        TestConnectionArgs {
            provider: TestConnectionProvider::Gemini
        }
    );
    assert_eq!(
        serde_json::from_str::<TestConnectionArgs>(r#"{"provider":"codex"}"#).expect("codex"),
        TestConnectionArgs {
            provider: TestConnectionProvider::Codex
        }
    );
    assert_eq!(
        serde_json::from_str::<TestConnectionArgs>(r#"{"provider":"ollama"}"#).expect("ollama"),
        TestConnectionArgs {
            provider: TestConnectionProvider::Ollama
        }
    );
    assert!(
        serde_json::from_str::<CompleteCodexLoginArgs>(r#"{"callback_input":"code","extra":1}"#)
            .is_err()
    );
}

#[tokio::test]
async fn concurrent_save_settings_calls_preserve_disjoint_updates() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save");
    let server = Arc::new(isolated_ui_server(&tmp, cfg_path.clone()));

    let s1 = Arc::clone(&server);
    let s2 = Arc::clone(&server);
    let (r1, r2) = tokio::join!(
        s1.save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("test-concurrent-key-1111".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        ),
        s2.save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        default_model: Some("gemini-4-carbon".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        ),
    );
    r1.expect("r1");
    r2.expect("r2");

    let final_cfg = Config::load_or_default(&cfg_path).expect("reload");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    assert_eq!(
        auth_store
            .load_gemini()
            .expect("reload auth")
            .map(|c| c.api_key.expose().to_string())
            .as_deref(),
        Some("test-concurrent-key-1111")
    );
    assert_eq!(final_cfg.providers.gemini.default_model, "gemini-4-carbon");
}

#[tokio::test]
async fn get_settings_detects_proxy_health_version_skew_stats_and_rss() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let router = Router::new()
        .route(
            "/health",
            get(|| async {
                axum::Json(json!({
                    "status": "ok",
                    "version": "9.9.9",
                    "protocol_version": 1
                }))
            }),
        )
        .route(
            "/api/stats",
            get(|| async {
                axum::Json(json!({
                    "usage": {
                        "requests": 2,
                        "prompt_tokens": 3000,
                        "cached_tokens": 1500,
                        "output_tokens": 400,
                        "reasoning_tokens": 50,
                        "cache_hit_ratio": 0.5
                    },
                    "cloudcode": {
                        "mode": "auto",
                        "resolved_upstream": "https://cloudcode-pa.googleapis.com",
                        "last_catalog_refresh_at_ms": 1700000000000_u64,
                        "last_catalog_included_proxy_models": true
                    },
                    "proxy_rss_bytes": 26214400_u64,
                    "recent_calls": [],
                    "by_model": []
                }))
            }),
        );
    let (port, handle) = spawn_mock_http(router).await;
    config_with_port(port).save_secure(&cfg_path).expect("save");

    let server = isolated_ui_server(&tmp, cfg_path);
    let snap = server.get_settings_snapshot(None).await.expect("snapshot");
    handle.abort();

    assert!(snap.proxy.reachable);
    assert!(snap.version_skew);
    assert_eq!(snap.proxy_rss_bytes, Some(26_214_400));
    assert_eq!(snap.last_catalog_refresh_at_ms, Some(1_700_000_000_000));
    assert_eq!(snap.account_plan.mode, AccountPlanMode::Auto);
    assert_eq!(
        snap.account_plan.resolved,
        Some(ResolvedAccountPlan::Organization)
    );
    assert!(snap.launcher_integration.hybrid_active);
}

#[tokio::test]
async fn test_connection_handles_ok_invalid_key_missing_key_and_corrupt_config() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let secret = "test-conn-secret-4321";

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let router = Router::new().route(
        "/v1beta/models",
        get(move |headers: axum::http::HeaderMap| {
            let hits = Arc::clone(&hits_clone);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let provided = headers
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if provided == secret {
                    (StatusCode::OK, axum::Json(json!({ "models": [] })))
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        axum::Json(json!({ "error": { "message": "invalid key" } })),
                    )
                }
            }
        }),
    );
    let (port, handle) = spawn_mock_http(router).await;

    let mut cfg = config_with_port(free_closed_port().await);
    cfg.providers.gemini.base_url = format!("http://127.0.0.1:{port}");
    cfg.save_secure(&cfg_path).expect("save");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    auth_store
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict(secret).expect("key"),
        ))
        .expect("save gemini auth");

    let server = isolated_ui_server(&tmp, cfg_path.clone());
    let ok = server
        .test_connection_payload(TestConnectionProvider::Gemini)
        .await
        .expect("ok payload");
    assert!(ok.ok);
    assert_eq!(ok.message, "Connected \u{00b7} Google AI Studio");
    assert!(!ok.message.contains("http://") && !ok.message.contains("https://"));
    assert!(!ok.message.contains(secret));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Missing key returns ok=false without contacting upstream.
    auth_store.clear_gemini().expect("clear key");
    let missing = server
        .test_connection_payload(TestConnectionProvider::Gemini)
        .await
        .expect("missing key payload");
    assert!(!missing.ok);

    // Corrupt config returns Err(String).
    write_raw_secure(&cfg_path, "{corrupt json");
    assert!(
        server
            .test_connection_payload(TestConnectionProvider::Gemini)
            .await
            .is_err()
    );

    handle.abort();
}

#[tokio::test]
async fn ui_html_override_handles_embedded_dynamic_missing_oversized_and_fifo() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");

    // 1. Default embedded HTML is non-empty and matches EMBEDDED_UI_HTML.
    let embedded_server = isolated_ui_server(&tmp, cfg_path.clone());
    let html = embedded_server.load_ui_html().await.expect("embedded");
    assert_eq!(html, EMBEDDED_UI_HTML);
    assert!(html.contains("Antigravity Companion"));

    // 2. Dynamic file reload works without recreating server.
    let override_file = tmp.path().join("override.html");
    fs::write(&override_file, "<!doctype html><html>v1</html>").expect("write v1");
    let dyn_server = isolated_ui_server_with(&tmp, cfg_path.clone(), |o| {
        o.ui_html_source = UiHtmlSource::Fixed(Some(override_file.clone()));
    });
    assert!(dyn_server.load_ui_html().await.expect("v1").contains("v1"));
    fs::write(&override_file, "<!doctype html><html>v2</html>").expect("write v2");
    assert!(dyn_server.load_ui_html().await.expect("v2").contains("v2"));

    // 3. Missing file fails cleanly.
    let missing_server = isolated_ui_server_with(&tmp, cfg_path.clone(), |o| {
        o.ui_html_source = UiHtmlSource::Fixed(Some(tmp.path().join("does-not-exist.html")));
    });
    assert!(missing_server.load_ui_html().await.is_err());

    // 4. Oversized file (> MAX_UI_HTML_BYTES) fails cleanly.
    let big_file = tmp.path().join("too-big.html");
    fs::File::create(&big_file)
        .expect("create big")
        .set_len(MAX_UI_HTML_BYTES + 1)
        .expect("set_len");
    let big_server = isolated_ui_server_with(&tmp, cfg_path.clone(), |o| {
        o.ui_html_source = UiHtmlSource::Fixed(Some(big_file));
    });
    assert!(big_server.load_ui_html().await.is_err());

    // 5. Unix FIFO fails closed without hanging.
    #[cfg(unix)]
    {
        let fifo = tmp.path().join("override.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(status.success());
        let fifo_server = isolated_ui_server_with(&tmp, cfg_path, |o| {
            o.ui_html_source = UiHtmlSource::Fixed(Some(fifo));
        });
        let res = tokio::time::timeout(Duration::from_secs(3), fifo_server.load_ui_html())
            .await
            .expect("FIFO load_ui_html must not hang");
        assert!(res.is_err());
    }
}

#[tokio::test]
async fn ui_resource_reads_process_env_var_dynamically() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let server = isolated_ui_server_with(&tmp, cfg_path, |o| {
        o.ui_html_source = UiHtmlSource::ProcessEnv;
    });
    // Exercise default ProcessEnv resolution without mutating ambient env.
    if std::env::var_os(UI_HTML_ENV_VAR).is_none() {
        let html = server.load_ui_html().await.expect("embedded fallback");
        assert_eq!(html, EMBEDDED_UI_HTML);
    }
}

#[tokio::test]
async fn set_launcher_integration_never_follows_rc_symlink_and_fails_closed_on_corrupt_config() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save");

    let server = isolated_ui_server(&tmp, cfg_path.clone());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real_rc = tmp.path().join("dotfiles-zlogin");
        fs::write(&real_rc, "# managed by stow\n").expect("write real rc");
        symlink(&real_rc, tmp.path().join(".zlogin")).expect("symlink rc");

        let snap = server
            .set_launcher_integration_snapshot(true, None)
            .await
            .expect("manual_required snapshot");
        assert_eq!(
            snap.launcher_integration.state(),
            IntegrationState::ManualRequired
        );
        assert_eq!(
            fs::read_to_string(&real_rc).expect("read real rc"),
            "# managed by stow\n"
        );
    }

    // Corrupt config must fail closed before mutating dotfiles on ALL platforms.
    write_raw_secure(&cfg_path, "{invalid");
    assert!(
        server
            .set_launcher_integration_snapshot(true, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn get_usage_queries_empty_and_seeded_sqlite() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.save_secure(&cfg_path).expect("save");

    let server = isolated_ui_server(&tmp, cfg_path);
    let empty = server
        .get_usage_summary(companion_core::UsageRange::Days7)
        .await
        .expect("empty usage");
    assert_eq!(empty.totals.requests, 0);

    #[cfg(feature = "sqlite")]
    {
        use companion_core::usage::{GeminiUsageMetadata, SqliteUsageSink, UsageEvent, UsageSink};
        let sink = SqliteUsageSink::new(&usage_dir).expect("open sink");
        let event = UsageEvent::from_gemini(
            "gemini-4-neon",
            &GeminiUsageMetadata {
                prompt_token_count: 1000,
                candidates_token_count: 120,
                cached_content_token_count: 500,
                thoughts_token_count: 20,
            },
            250,
        );
        sink.record(event);
        drop(sink);

        let seeded = server
            .get_usage_summary(companion_core::UsageRange::Days7)
            .await
            .expect("seeded usage");
        assert_eq!(seeded.totals.requests, 1);
        assert_eq!(seeded.totals.input_tokens, 1000);
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn get_usage_summary_caches_summaries_db_attribution_within_ttl_and_refreshes_on_expiry() {
    use companion_core::usage::{GeminiUsageMetadata, SqliteUsageSink, UsageEvent};
    use rusqlite::Connection;

    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let usage_dir = tmp.path().join("usage");
    let projects_dir = tmp.path().join("projects");
    fs::create_dir_all(&projects_dir).expect("mkdir projects");
    fs::write(
        projects_dir.join("proj-one.json"),
        r#"{"id":"proj-one","name":"Project One"}"#,
    )
    .expect("write p1");
    fs::write(
        projects_dir.join("proj-two.json"),
        r#"{"id":"proj-two","name":"Project Two"}"#,
    )
    .expect("write p2");

    let summaries_db = tmp.path().join("cli_summaries.db");
    {
        let conn = Connection::open(&summaries_db).expect("open summaries");
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, project_id TEXT NOT NULL);
             INSERT INTO conversation_summaries VALUES ('conv_cached_01', 'proj-one');",
        )
        .expect("seed summaries");
    }

    let sink = SqliteUsageSink::new(&usage_dir).expect("open sink");
    let mut ev1 = UsageEvent::from_gemini(
        "gemini-4-neon",
        &GeminiUsageMetadata {
            prompt_token_count: 100,
            candidates_token_count: 20,
            cached_content_token_count: 0,
            thoughts_token_count: 0,
        },
        100,
    );
    ev1.conversation_id = Some("conv_cached_01".to_string());
    let mut ev2 = UsageEvent::from_gemini(
        "gemini-4-neon",
        &GeminiUsageMetadata {
            prompt_token_count: 200,
            candidates_token_count: 30,
            cached_content_token_count: 0,
            thoughts_token_count: 0,
        },
        100,
    );
    ev2.conversation_id = Some("conv_sub_02".to_string());
    ev2.root_conversation_id = Some("conv_root_02".to_string());
    sink.record_batch_checked(&[ev1, ev2], None)
        .expect("record events");
    drop(sink);

    let mut cfg = config_with_port(free_closed_port().await);
    cfg.usage_dir = Some(usage_dir.clone());
    cfg.save_secure(&cfg_path).expect("save");

    let server = isolated_ui_server_with(&tmp, cfg_path, |opts| {
        opts.agy_projects_dir = Some(projects_dir.clone());
        opts.agy_summaries_dbs = vec![summaries_db.clone()];
        opts.agy_summaries_cache_ttl_override = Some(Duration::from_secs(30));
    });

    // 1. Cold read loads summaries_db and attributes conv_cached_01 -> agy:proj-one.
    let first = server
        .get_usage_summary(companion_core::UsageRange::Today)
        .await
        .expect("first query");
    assert_eq!(
        first
            .by_project
            .iter()
            .find(|r| r.key == "agy:proj-one")
            .and_then(|r| r.project_display_name.as_deref()),
        Some("Project One")
    );
    assert!(first.by_project.iter().all(|r| r.key != "agy:proj-two"));

    // 2. Add conv_root_02 -> proj-two to summaries_db; immediate poll stays cached (zero DB contention).
    {
        let conn = Connection::open(&summaries_db).expect("reopen summaries");
        conn.execute(
            "INSERT INTO conversation_summaries VALUES ('conv_root_02', 'proj-two')",
            [],
        )
        .expect("insert second mapping");
    }
    let second = server
        .get_usage_summary(companion_core::UsageRange::Today)
        .await
        .expect("cached query");
    assert!(second.by_project.iter().all(|r| r.key != "agy:proj-two"));

    // 3. Backdate cached fetched_at past the TTL so the real `elapsed() < ttl` check expires
    //    deterministically without sleeping on the wall clock.
    {
        let mut guard = server
            .agy_summaries_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.as_mut().expect("summaries cache populated");
        entry.fetched_at = entry
            .fetched_at
            .checked_sub(Duration::from_secs(31))
            .expect("backdate fetched_at past 30s TTL");
    }
    let third = server
        .get_usage_summary(companion_core::UsageRange::Today)
        .await
        .expect("refreshed query");
    assert_eq!(
        third
            .by_project
            .iter()
            .find(|r| r.key == "agy:proj-two")
            .and_then(|r| r.project_display_name.as_deref()),
        Some("Project Two")
    );
}

#[test]
fn golden_wire_fixtures_match_rust_serialization_verbatim() {
    use companion_core::{
        CloudCodeConfig, CloudCodeStatsSnapshot, CloudCodeUpstream, Config,
        DEFAULT_LISTEN_PORT_NONZERO, IntegrationStatus, ModelSessionStats, ProxyConfig,
        RecentCallSnapshot, RedactedCodexConfig, RedactedConfig, RedactedGeminiConfig,
        RedactedOllamaConfig, RedactedProvidersConfig, ShellKind, UsageBreakdownRow, UsageBucket,
        UsageRange, UsageStatsSnapshot, UsageSummary, curated_ollama_model_presets,
        default_enabled_gemini_models,
    };

    // 1. settings_snapshot_active.json
    const ACTIVE_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/settings_snapshot_active.json");
    let active_snapshot = SettingsSnapshot {
        config: RedactedConfig {
            schema_version: 1,
            proxy: ProxyConfig {
                host: LoopbackHost::Ipv4Loopback,
                port: DEFAULT_LISTEN_PORT_NONZERO,
            },
            cloudcode: CloudCodeConfig {
                upstream: CloudCodeUpstream::Auto,
            },
            providers: RedactedProvidersConfig {
                opencode_go: Default::default(),
                gemini: RedactedGeminiConfig {
                    base_url: "https://generativelanguage.googleapis.com".to_string(),
                    default_model: "gemini-helium".to_string(),
                    enabled_models: default_enabled_gemini_models(),
                    timeout_secs: 900,
                    api_key_configured: true,
                    api_key_hint: Some("AIza...1234".to_string()),
                },
                codex: RedactedCodexConfig::default(),
                ollama: RedactedOllamaConfig::default(),
                ollama_local: companion_core::RedactedOllamaLocalConfig::default(),
                openrouter: companion_core::RedactedOpenRouterConfig::default(),
                custom_endpoints: Vec::new(),
            },
            launcher_auto_start: Some(true),
            check_for_updates: None,
        },
        binary_version: "0.1.0".to_string(),
        proxy: ProxyHealthSummary {
            reachable: true,
            status: Some("ok".to_string()),
            version: Some("0.1.0".to_string()),
            protocol_version: Some(1),
            error: None,
        },
        version_skew: false,
        stats: Some(StatsSnapshot {
            usage: UsageStatsSnapshot {
                requests: 2,
                prompt_tokens: 4000,
                cached_tokens: 2500,
                cache_write_tokens: 0,
                output_tokens: 800,
                reasoning_tokens: 160,
                cache_hit_ratio: 0.625,
            },
            cloudcode: CloudCodeStatsSnapshot {
                mode: "auto".to_string(),
                resolved_upstream: Some("https://cloudcode-pa.googleapis.com".to_string()),
                last_catalog_refresh_at_ms: Some(1_747_299_990_000),
                last_catalog_included_proxy_models: Some(true),
            },
            proxy_rss_bytes: Some(25_165_824),
            max_context_tokens: Some(512_000),
            recent_calls: vec![
                RecentCallSnapshot {
                    timestamp_ms: 1_747_300_000_000,
                    provider: "antigravity".to_string(),
                    source: "builtin".to_string(),
                    model: "gemini-3.8-pro".to_string(),
                    input_tokens: 1000,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                    output_tokens: 200,
                    reasoning_tokens: 40,
                    latency_ms: 320,
                    cold_start: true,
                    cache_break: false,
                },
                RecentCallSnapshot {
                    timestamp_ms: 1_747_300_060_000,
                    provider: "gemini".to_string(),
                    source: "proxy".to_string(),
                    model: "gemini-4-carbon".to_string(),
                    input_tokens: 3000,
                    cached_tokens: 2500,
                    cache_write_tokens: 0,
                    output_tokens: 600,
                    reasoning_tokens: 120,
                    latency_ms: 480,
                    cold_start: false,
                    cache_break: false,
                },
            ],
            by_model: vec![
                ModelSessionStats {
                    provider: "gemini".to_string(),
                    source: "proxy".to_string(),
                    model: "gemini-4-carbon".to_string(),
                    model_display_name: None,
                    requests: 1,
                    input_tokens: 3000,
                    cached_tokens: 2500,
                    cache_write_tokens: 0,
                    output_tokens: 600,
                    reasoning_tokens: 120,
                    total_latency_ms: 480,
                    subagent: None,
                },
                ModelSessionStats {
                    provider: "antigravity".to_string(),
                    source: "builtin".to_string(),
                    model: "gemini-3.8-pro".to_string(),
                    model_display_name: None,
                    requests: 1,
                    input_tokens: 1000,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                    output_tokens: 200,
                    reasoning_tokens: 40,
                    total_latency_ms: 320,
                    subagent: None,
                },
            ],
            active_conversation_id: None,
        }),
        session_usage: None,
        launcher_integration: IntegrationStatus {
            state: IntegrationState::Active,
            enabled: true,
            hybrid_active: true,
            shell: Some(ShellKind::Zsh),
            rc_path: Some(PathBuf::from("/Users/dev/.zlogin")),
            env_script_path: Some(PathBuf::from(
                "/Users/dev/.local/share/agy-companion/env.sh",
            )),
            binary_path: Some(PathBuf::from(
                "/Users/dev/.local/share/agy-companion/bin/agy-companion",
            )),
            symlink_target: None,
            manual_snippet: None,
            message: None,
        },
        cloudcode: CloudCodeStatus {
            mode: "auto".to_string(),
            configured_upstream: "auto".to_string(),
            resolved_upstream: Some("https://cloudcode-pa.googleapis.com".to_string()),
        },
        supported_models: curated_model_presets(),
        supported_codex_models: curated_codex_model_presets(),
        supported_ollama_models: curated_ollama_model_presets(),
        custom_endpoint_presets: Vec::new(),
        codex_login_pending: false,
        reopen_pending: false,
        codex_usage_limits: None,
        ollama_balance: None,
        openrouter_key_status: None,
        opencode_go_usage: None,
        deepseek_balance: None,
        antigravity_subscription: None,
        antigravity_subscription_state: None,
        platform: HostPlatform::Macos,
        host_surface: crate::types::HostSurface::DesktopSidecar,
        account_plan: AccountPlanStatus {
            mode: AccountPlanMode::Auto,
            resolved: Some(ResolvedAccountPlan::Organization),
        },
        proxy_rss_bytes: Some(25_165_824),
        ls_telemetry_active: false,
        last_catalog_refresh_at_ms: Some(1_747_299_990_000),
        ls_catalog_refreshed: false,
        update: None,
    };
    let expected_active: Value =
        serde_json::from_str(ACTIVE_FIXTURE).expect("parse active fixture");
    assert!(
        expected_active["config"]["providers"]["codex"]
            .get("compaction_window")
            .is_none(),
        "active fixture must omit default codex compaction_window"
    );
    assert_eq!(
        serde_json::to_value(&active_snapshot).expect("serialize active snapshot"),
        expected_active
    );
    assert_eq!(
        serde_json::from_str::<SettingsSnapshot>(ACTIVE_FIXTURE).expect("roundtrip active"),
        active_snapshot
    );

    // 1a. Optional quota payload: reuse the active snapshot without changing signed-out consumers.
    let mut with_quota = expected_active.clone();
    with_quota["config"]["providers"]["codex"]["authenticated"] = json!(true);
    with_quota["codex_usage_limits"] = serde_json::from_str(include_str!(
        "../../../../ui/tests/fixtures/settings_codex_usage_limits.json"
    ))
    .expect("parse Codex quota fixture");
    let snapshot_with_quota: SettingsSnapshot =
        serde_json::from_value(with_quota.clone()).expect("deserialize quota snapshot");
    assert_eq!(
        serde_json::to_value(snapshot_with_quota).expect("serialize quota snapshot"),
        with_quota
    );

    // 1b. Optional Antigravity subscription payload round-trips on the snapshot wire.
    let mut with_subscription = expected_active.clone();
    with_subscription["antigravity_subscription"] = json!({
        "tier_name": "Google AI Pro",
        "email": null,
        "groups": [{"display_name": "Gemini Models", "buckets": [
            {"window": "5h", "remaining_fraction": 0.5, "resets_at_ms": null, "disabled": false}]}]
    });
    let snapshot_with_subscription: SettingsSnapshot =
        serde_json::from_value(with_subscription.clone()).expect("deserialize subscription");
    assert!(
        snapshot_with_subscription
            .antigravity_subscription
            .is_some()
    );
    assert_eq!(
        serde_json::to_value(snapshot_with_subscription).expect("serialize subscription"),
        with_subscription
    );

    // 1c. Optional Ollama balance status round-trips on the snapshot wire.
    let mut with_ollama_balance = expected_active.clone();
    with_ollama_balance["config"]["providers"]["ollama"]["api_key_configured"] = json!(true);
    with_ollama_balance["config"]["providers"]["ollama"]["api_key_hint"] = json!("ol_t...5678");
    with_ollama_balance["ollama_balance"] = serde_json::from_str(include_str!(
        "../../../../ui/tests/fixtures/settings_ollama_balance.json"
    ))
    .expect("parse Ollama balance fixture");
    let snapshot_with_ollama_balance: SettingsSnapshot =
        serde_json::from_value(with_ollama_balance.clone()).expect("deserialize ollama balance");
    assert!(snapshot_with_ollama_balance.ollama_balance.is_some());
    assert_eq!(
        serde_json::to_value(snapshot_with_ollama_balance).expect("serialize ollama balance"),
        with_ollama_balance
    );

    // 1d. Windows "Reopen with Companion" pending flag: omitted while false (fixtures above
    // stay verbatim), serialized as `true` while a helper waits, and missing reads as false.
    assert!(expected_active.get("reopen_pending").is_none());
    assert!(!active_snapshot.reopen_pending);
    let mut with_reopen = expected_active.clone();
    with_reopen["reopen_pending"] = json!(true);
    let snapshot_with_reopen: SettingsSnapshot =
        serde_json::from_value(with_reopen.clone()).expect("deserialize reopen pending");
    assert!(snapshot_with_reopen.reopen_pending);
    assert_eq!(
        serde_json::to_value(snapshot_with_reopen).expect("serialize reopen pending"),
        with_reopen
    );

    // 2. settings_snapshot_day0_offline.json
    const DAY0_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/settings_snapshot_day0_offline.json");
    let day0_snapshot = SettingsSnapshot {
        config: Config::default().redacted_with_auth(None, None, None),
        binary_version: "0.1.0".to_string(),
        proxy: ProxyHealthSummary::unreachable("connection refused"),
        version_skew: false,
        stats: None,
        session_usage: None,
        launcher_integration: IntegrationStatus {
            state: IntegrationState::ManualRequired,
            enabled: false,
            hybrid_active: false,
            shell: Some(ShellKind::Zsh),
            rc_path: Some(PathBuf::from("/Users/dev/.zlogin")),
            env_script_path: Some(PathBuf::from(
                "/Users/dev/.local/share/agy-companion/env.sh",
            )),
            binary_path: Some(PathBuf::from(
                "/Users/dev/.local/share/agy-companion/bin/agy-companion",
            )),
            symlink_target: Some(PathBuf::from("/Users/dev/dotfiles/.zlogin")),
            manual_snippet: Some(
                "# >>> agy-companion (Antigravity Dock/Launcher integration) >>>\n[ -r \"${XDG_DATA_HOME:-$HOME/.local/share}/agy-companion/env.sh\" ] && . \"${XDG_DATA_HOME:-$HOME/.local/share}/agy-companion/env.sh\"\n# <<< agy-companion <<<"
                    .to_string(),
            ),
            message: Some(
                "RC file is a symlink (likely managed by Nix, Stow, or Chezmoi); add the snippet manually."
                    .to_string(),
            ),
        },
        cloudcode: CloudCodeStatus::from_config_and_stats(&CloudCodeUpstream::Auto, None),
        supported_models: curated_model_presets(),
        supported_codex_models: curated_codex_model_presets(),
        supported_ollama_models: curated_ollama_model_presets(),
        custom_endpoint_presets: Vec::new(),
        codex_login_pending: false,
        reopen_pending: false,
        codex_usage_limits: None,
        ollama_balance: None,
        openrouter_key_status: None,
        opencode_go_usage: None,
        deepseek_balance: None,
        antigravity_subscription: None,
        antigravity_subscription_state: None,
        platform: HostPlatform::Macos,
        host_surface: crate::types::HostSurface::DesktopSidecar,
        account_plan: AccountPlanStatus::from_config_and_stats(&CloudCodeUpstream::Auto, None),
        proxy_rss_bytes: None,
        ls_telemetry_active: false,
        last_catalog_refresh_at_ms: None,
        ls_catalog_refreshed: false,
        update: None,
    };
    let expected_day0: Value = serde_json::from_str(DAY0_FIXTURE).expect("parse day0 fixture");
    assert!(
        expected_day0["config"]["providers"]["codex"]
            .get("compaction_window")
            .is_none(),
        "day0 fixture must omit default codex compaction_window"
    );
    assert_eq!(
        serde_json::to_value(&day0_snapshot).expect("serialize day0 snapshot"),
        expected_day0
    );
    assert_eq!(
        serde_json::from_str::<SettingsSnapshot>(DAY0_FIXTURE).expect("roundtrip day0"),
        day0_snapshot
    );

    // 3. usage_summary_7d.json
    const USAGE_FIXTURE: &str = include_str!("../../../../ui/tests/fixtures/usage_summary_7d.json");
    let zero_bucket = |label: &str| UsageBucket {
        label: label.to_string(),
        ..Default::default()
    };
    let usage_summary = UsageSummary {
        range: UsageRange::Days7,
        since_utc: "2026-05-09T00:00:00Z".to_string(),
        totals: UsageBucket {
            label: String::new(),
            requests: 3,
            input_tokens: 3500,
            cached_tokens: 2000,
            cache_write_tokens: 0,
            output_tokens: 850,
            reasoning_tokens: 170,
        },
        buckets: vec![
            zero_bucket("2026-05-09"),
            zero_bucket("2026-05-10"),
            zero_bucket("2026-05-11"),
            UsageBucket {
                label: "2026-05-12".to_string(),
                requests: 1,
                input_tokens: 500,
                cached_tokens: 100,
                cache_write_tokens: 0,
                output_tokens: 150,
                reasoning_tokens: 20,
            },
            zero_bucket("2026-05-13"),
            zero_bucket("2026-05-14"),
            UsageBucket {
                label: "2026-05-15".to_string(),
                requests: 2,
                input_tokens: 3000,
                cached_tokens: 1900,
                cache_write_tokens: 0,
                output_tokens: 700,
                reasoning_tokens: 150,
            },
        ],
        by_model: vec![
            UsageBreakdownRow {
                key: "gemini-4-carbon".to_string(),
                provider: "gemini".to_string(),
                source: Some("proxy".to_string()),
                model_display_name: None,
                project_display_name: None,
                model_count: None,
                requests: 1,
                input_tokens: 2000,
                cached_tokens: 1500,
                cache_write_tokens: 0,
                output_tokens: 500,
                reasoning_tokens: 100,
                avg_latency_ms: 500,
            },
            UsageBreakdownRow {
                key: "gemini-3.8-pro".to_string(),
                provider: "antigravity".to_string(),
                source: Some("builtin".to_string()),
                model_display_name: None,
                project_display_name: None,
                model_count: None,
                requests: 1,
                input_tokens: 1000,
                cached_tokens: 400,
                cache_write_tokens: 0,
                output_tokens: 200,
                reasoning_tokens: 50,
                avg_latency_ms: 300,
            },
            UsageBreakdownRow {
                key: "gemini-4-neon".to_string(),
                provider: "gemini".to_string(),
                source: Some("proxy".to_string()),
                model_display_name: None,
                project_display_name: None,
                model_count: None,
                requests: 1,
                input_tokens: 500,
                cached_tokens: 100,
                cache_write_tokens: 0,
                output_tokens: 150,
                reasoning_tokens: 20,
                avg_latency_ms: 100,
            },
        ],
        by_provider: vec![
            UsageBreakdownRow {
                key: "gemini".to_string(),
                provider: "gemini".to_string(),
                source: None,
                model_display_name: None,
                project_display_name: None,
                model_count: Some(2),
                requests: 2,
                input_tokens: 2500,
                cached_tokens: 1600,
                cache_write_tokens: 0,
                output_tokens: 650,
                reasoning_tokens: 120,
                avg_latency_ms: 300,
            },
            UsageBreakdownRow {
                key: "antigravity".to_string(),
                provider: "antigravity".to_string(),
                source: None,
                model_display_name: None,
                project_display_name: None,
                model_count: Some(1),
                requests: 1,
                input_tokens: 1000,
                cached_tokens: 400,
                cache_write_tokens: 0,
                output_tokens: 200,
                reasoning_tokens: 50,
                avg_latency_ms: 300,
            },
        ],
        by_project: vec![
            UsageBreakdownRow {
                key: "agy:proj-acme-web".to_string(),
                provider: String::new(),
                source: None,
                model_display_name: None,
                project_display_name: Some("acme-web".to_string()),
                model_count: Some(1),
                requests: 1,
                input_tokens: 2000,
                cached_tokens: 1500,
                cache_write_tokens: 0,
                output_tokens: 500,
                reasoning_tokens: 100,
                avg_latency_ms: 500,
            },
            UsageBreakdownRow {
                key: "agy:proj-acme-cloud".to_string(),
                provider: String::new(),
                source: None,
                model_display_name: None,
                project_display_name: Some("acme-org/cloud-app".to_string()),
                model_count: Some(1),
                requests: 1,
                input_tokens: 1000,
                cached_tokens: 400,
                cache_write_tokens: 0,
                output_tokens: 200,
                reasoning_tokens: 50,
                avg_latency_ms: 300,
            },
            UsageBreakdownRow {
                key: String::new(),
                provider: String::new(),
                source: None,
                model_display_name: None,
                project_display_name: None,
                model_count: Some(1),
                requests: 1,
                input_tokens: 500,
                cached_tokens: 100,
                cache_write_tokens: 0,
                output_tokens: 150,
                reasoning_tokens: 20,
                avg_latency_ms: 100,
            },
        ],
        by_project_models: vec![
            companion_core::UsageProjectModelRow {
                project: "agy:proj-acme-web".to_string(),
                provider: "gemini".to_string(),
                source: "proxy".to_string(),
                model: "gemini-4-carbon".to_string(),
                input_tokens: 2000,
                cached_tokens: 1500,
                cache_write_tokens: 0,
                output_tokens: 500,
                reasoning_tokens: 100,
            },
            companion_core::UsageProjectModelRow {
                project: "agy:proj-acme-cloud".to_string(),
                provider: "antigravity".to_string(),
                source: "builtin".to_string(),
                model: "gemini-3.8-pro".to_string(),
                input_tokens: 1000,
                cached_tokens: 400,
                cache_write_tokens: 0,
                output_tokens: 200,
                reasoning_tokens: 50,
            },
            companion_core::UsageProjectModelRow {
                project: String::new(),
                provider: "gemini".to_string(),
                source: "proxy".to_string(),
                model: "gemini-4-neon".to_string(),
                input_tokens: 500,
                cached_tokens: 100,
                cache_write_tokens: 0,
                output_tokens: 150,
                reasoning_tokens: 20,
            },
        ],
    };
    let expected_usage: Value = serde_json::from_str(USAGE_FIXTURE).expect("parse usage fixture");
    assert_eq!(
        serde_json::to_value(&usage_summary).expect("serialize usage summary"),
        expected_usage
    );
    assert_eq!(
        serde_json::from_str::<UsageSummary>(USAGE_FIXTURE).expect("roundtrip usage"),
        usage_summary
    );
    // Backward compatibility: older payloads omitting `by_project` / `by_project_models` default to empty.
    let mut legacy_usage_json = expected_usage.clone();
    legacy_usage_json
        .as_object_mut()
        .expect("object")
        .remove("by_project");
    legacy_usage_json
        .as_object_mut()
        .expect("object")
        .remove("by_project_models");
    let legacy_parsed: UsageSummary =
        serde_json::from_value(legacy_usage_json).expect("legacy usage deserialization");
    assert!(legacy_parsed.by_project.is_empty());
    assert!(legacy_parsed.by_project_models.is_empty());

    // 4. test_connection_ok.json
    const TEST_CONN_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/test_connection_ok.json");
    let test_conn = TestConnectionPayload {
        ok: true,
        message: "Connected \u{00b7} Google AI Studio".to_string(),
    };
    let expected_conn: Value =
        serde_json::from_str(TEST_CONN_FIXTURE).expect("parse test_connection fixture");
    assert_eq!(
        serde_json::to_value(&test_conn).expect("serialize test_connection"),
        expected_conn
    );
    assert_eq!(
        serde_json::from_str::<TestConnectionPayload>(TEST_CONN_FIXTURE).expect("roundtrip conn"),
        test_conn
    );

    // 5. start_codex_login.json
    const START_CODEX_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/start_codex_login.json");
    let start_codex = StartCodexLoginPayload {
        authorize_url: "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hrann".to_string(),
        callback_listening: true,
        manual_fallback: false,
    };
    let expected_start_codex: Value =
        serde_json::from_str(START_CODEX_FIXTURE).expect("parse start_codex_login fixture");
    assert_eq!(
        serde_json::to_value(&start_codex).expect("serialize start_codex_login"),
        expected_start_codex
    );
    assert_eq!(
        serde_json::from_str::<StartCodexLoginPayload>(START_CODEX_FIXTURE)
            .expect("roundtrip start_codex_login"),
        start_codex
    );

    // 6. update_status_available.json
    const UPDATE_STATUS_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/update_status_available.json");
    let update_status = UpdateStatusSnapshot {
        state: UpdateLifecycleState::Available,
        channel: companion_core::InstallChannel::Npx,
        current_version: "0.1.3-dev.2".to_string(),
        latest_version: Some("0.2.0".to_string()),
        can_one_click_upgrade: true,
        fallback_command: companion_core::InstallChannel::Npx
            .fallback_command()
            .to_string(),
        checked_at_ms: Some(1_760_000_000_000),
        error: None,
        checking: false,
        check_error: None,
        last_attempt_at_ms: Some(1_760_000_000_000),
        manual_cooldown_remaining_secs: None,
        auto_check_enabled: true,
        auto_check_disabled_by_env: false,
    };
    let expected_update_status: Value =
        serde_json::from_str(UPDATE_STATUS_FIXTURE).expect("parse update_status fixture");
    assert_eq!(
        serde_json::to_value(&update_status).expect("serialize update_status"),
        expected_update_status
    );
    assert_eq!(
        serde_json::from_str::<UpdateStatusSnapshot>(UPDATE_STATUS_FIXTURE)
            .expect("roundtrip update_status"),
        update_status
    );
}

#[tokio::test]
async fn save_settings_atomic_rejection_and_key_only_write_without_creating_config_json() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    // 1. Valid api_key + invalid base_url -> writes NEITHER config.json NOR auth/gemini.json
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set("AIzaSyShouldNotWrite01".to_string())),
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
        !cfg_path.exists(),
        "config.json must not be created on error"
    );
    assert!(
        !auth_store.gemini_path().exists(),
        "auth/gemini.json must not be created on config patch error"
    );

    // 2. Invalid api_key (placeholder) + valid default_model -> writes NEITHER
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set(
                                companion_core::PROXY_PLACEHOLDER_API_KEY.to_string(),
                            )),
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
    assert!(!cfg_path.exists());
    assert!(!auth_store.gemini_path().exists());

    // 3. Key-only save when config.json absent -> creates auth/gemini.json (0700/0600) WITHOUT creating config.json
    let key_only_snap = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("AIzaSyKeyOnlyNoCfg0001".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("key-only save");
    assert!(key_only_snap.config.providers.gemini.api_key_configured);
    assert!(
        !cfg_path.exists(),
        "key-only save must not needlessly create config.json"
    );
    assert!(auth_store.gemini_path().is_file());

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
            fs::metadata(auth_store.gemini_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    let snap = server
        .get_settings_snapshot(None)
        .await
        .expect("get_settings");
    assert!(snap.config.providers.gemini.api_key_configured);
    assert_eq!(
        snap.config.providers.gemini.api_key_hint.as_deref(),
        Some("AIza...0001")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn ui_service_fails_closed_on_symlinked_auth_dir_and_gemini_file() {
    use std::os::unix::fs::symlink;

    use companion_core::GEMINI_AUTH_FILENAME;

    let tmp = TempDir::new().expect("tempdir");
    let victim_dir = tmp.path().join("victim_dir");
    fs::create_dir_all(&victim_dir).unwrap();
    let victim_file = victim_dir.join(GEMINI_AUTH_FILENAME);
    let victim_sentinel = r#"{"schema_version":1,"api_key":"AIzaSyVictimStayIntact"}"#;
    fs::write(&victim_file, victim_sentinel).unwrap();

    for case in ["symlink_auth_dir", "symlink_gemini_file"] {
        let case_root = tmp.path().join(case);
        fs::create_dir_all(&case_root).unwrap();
        let cfg_path = case_root.join("config.json");
        let auth_dir = case_root.join(AUTH_DIR_NAME);
        if case == "symlink_auth_dir" {
            symlink(&victim_dir, &auth_dir).unwrap();
        } else {
            fs::create_dir_all(&auth_dir).unwrap();
            symlink(&victim_file, auth_dir.join(GEMINI_AUTH_FILENAME)).unwrap();
        }

        let server = isolated_ui_server(&tmp, cfg_path.clone());
        assert!(
            server.get_settings_snapshot(None).await.is_err(),
            "{case}: get_settings_snapshot must fail closed"
        );
        assert!(
            server
                .test_connection_payload(TestConnectionProvider::Gemini)
                .await
                .is_err(),
            "{case}: test_connection_payload must fail closed"
        );
        assert!(
            server
                .save_settings_snapshot(
                    SaveSettingsArgs {
                        providers: Some(ProvidersSettingsPatch {
                            gemini: Some(GeminiSettingsPatch {
                                api_key: Some(ApiKeyPatch::Set(
                                    "AIzaSyShouldNotWrite02".to_string(),
                                )),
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
                .is_err(),
            "{case}: save_settings_snapshot must fail closed"
        );
        assert!(
            server
                .set_launcher_integration_snapshot(true, None)
                .await
                .is_err(),
            "{case}: set_launcher_integration_snapshot must fail closed"
        );
        assert!(
            !cfg_path.exists(),
            "{case}: failed save_settings must not create config.json"
        );
        assert_eq!(
            fs::read_to_string(&victim_file).unwrap(),
            victim_sentinel,
            "{case}: symlink victim must remain untouched"
        );
    }
}

#[tokio::test]
async fn ui_server_options_auth_store_override_uses_memory_store_without_disk_auth_dir() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let mem_store = Arc::new(MemoryAuthStore::with_gemini_key(
        ApiKey::parse_strict("AIzaSyMemOverrideKey01").unwrap(),
    ));
    let mem_store_dyn: Arc<dyn AuthStore> = mem_store.clone();
    let server = isolated_ui_server_with(&tmp, cfg_path.clone(), |o| {
        o.auth_store_override = Some(mem_store_dyn);
    });

    let snap = server
        .get_settings_snapshot(None)
        .await
        .expect("get_settings");
    assert!(snap.config.providers.gemini.api_key_configured);
    assert_eq!(
        snap.config.providers.gemini.api_key_hint.as_deref(),
        Some("AIza...ey01")
    );
    assert!(!tmp.path().join(AUTH_DIR_NAME).exists());

    // Saving a rotated key updates MemoryAuthStore with zero disk auth/ creation
    let saved = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set("AIzaSyMemOverrideKey02".to_string())),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save rotated");
    assert!(saved.config.providers.gemini.api_key_configured);
    assert_eq!(
        mem_store.load_gemini().unwrap().unwrap().api_key.expose(),
        "AIzaSyMemOverrideKey02"
    );
    assert!(!tmp.path().join(AUTH_DIR_NAME).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn save_settings_rolls_back_gemini_auth_when_config_save_fails_on_read_only_dir() {
    struct RestoreDirMode(PathBuf);
    impl Drop for RestoreDirMode {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let cfg_dir = tmp.path().join("ro_cfg_dir");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg_dir");
    let cfg_path = cfg_dir.join("config.json");
    Config::default()
        .save_secure(&cfg_path)
        .expect("seed config.json");

    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let original_key = "AIzaSyOrigBeforeFail01";
    auth_store
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict(original_key).unwrap(),
        ))
        .expect("seed gemini auth");

    // Make <config_dir> read-only (0500) while keeping <config_dir>/auth writable (0700).
    let _restore_guard = RestoreDirMode(cfg_dir.clone());
    fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o500)).expect("chmod cfg_dir 0500");

    let server = isolated_ui_server_with(&tmp, cfg_path.clone(), |_| {});

    // 1. Combined Set(new_key) + default_model must fail and roll back auth/gemini.json to original_key.
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set("AIzaSyMutatedKey9999".to_string())),
                            default_model: Some("gemini-3.8-flash".to_string()),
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
            .load_gemini()
            .expect("reload auth after set rollback")
            .expect("original creds restored")
            .api_key
            .expose(),
        original_key
    );

    // 2. Combined Clear + default_model must also fail and restore original_key.
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Clear),
                            default_model: Some("gemini-3.8-flash".to_string()),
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
            .load_gemini()
            .expect("reload auth after clear rollback")
            .expect("original creds restored after clear")
            .api_key
            .expose(),
        original_key
    );

    // 3. When no prior key existed, combined Set + default_model failure must roll back by clearing.
    auth_store.clear_gemini().expect("clear prior key");
    assert!(auth_store.load_gemini().expect("verify cleared").is_none());
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set("AIzaSyDay0Mutated9999".to_string())),
                            default_model: Some("gemini-3.8-flash".to_string()),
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
        auth_store
            .load_gemini()
            .expect("reload auth after day0 rollback")
            .is_none()
    );
    assert!(!auth_store.gemini_path().exists());

    // Explicitly restore 0700 before TempDir drops (RestoreDirMode also handles panics).
    drop(_restore_guard);
}

#[tokio::test]
async fn get_settings_latches_hybrid_active_in_production_and_respects_override() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let stats_hits = Arc::new(AtomicUsize::new(0));
    let stats_hits_clone = Arc::clone(&stats_hits);

    let router = Router::new()
        .route(
            "/health",
            get(|| async {
                axum::Json(json!({
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION"),
                    "protocol_version": 1
                }))
            }),
        )
        .route(
            "/api/stats",
            get(move || {
                let hits = Arc::clone(&stats_hits_clone);
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    // Calls 0 and 2 return Some(ts); calls 1 and 3 return None (simulating proxy restart).
                    let refresh_ts = if n.is_multiple_of(2) {
                        json!(1700000000000_u64)
                    } else {
                        Value::Null
                    };
                    axum::Json(json!({
                        "usage": {
                            "requests": 0,
                            "prompt_tokens": 0,
                            "cached_tokens": 0,
                            "output_tokens": 0,
                            "reasoning_tokens": 0,
                            "cache_hit_ratio": 0.0
                        },
                        "cloudcode": {
                            "mode": "auto",
                            "resolved_upstream": "https://cloudcode-pa.googleapis.com",
                            "last_catalog_refresh_at_ms": refresh_ts,
                            "last_catalog_included_proxy_models": false
                        },
                        "proxy_rss_bytes": 1048576_u64,
                        "recent_calls": [],
                        "by_model": []
                    }))
                }
            }),
        );

    let (port, handle) = spawn_mock_http(router).await;
    let cfg = config_with_port(port);
    cfg.save_secure(&cfg_path).expect("save");

    // Pass an explicit Enabled + hybrid_active=false IntegrationStatus to
    // build_snapshot_with_session so the test is 100% hermetic even when cargo
    // runs inside a Hybrid-Mode terminal with CLOUD_CODE_URL / HOOK_ACTIVE set.
    let make_non_hybrid_enabled = || {
        companion_core::integration::IntegrationStatus::enabled(
            companion_core::integration::IntegrationPaths {
                shell: companion_core::ShellKind::Zsh,
                rc_path: tmp.path().join(".zlogin"),
                env_script_path: Some(tmp.path().join("data/env.sh")),
                binary_path: tmp.path().join("agy-companion"),
            },
            None,
            false,
        )
    };

    // 1. Production mode (`hybrid_active_override: None`): latch survives proxy restart
    //    when `last_catalog_refresh_at_ms` drops back to `None`.
    let prod_server = isolated_ui_server_with(&tmp, cfg_path.clone(), |opts| {
        opts.hybrid_active_override = None;
    });
    let snap1 = prod_server
        .build_snapshot_with_session(
            &cfg,
            None,
            None,
            None,
            None,
            Some(make_non_hybrid_enabled()),
            None,
        )
        .await;
    assert_eq!(snap1.last_catalog_refresh_at_ms, Some(1_700_000_000_000));
    assert!(snap1.launcher_integration.hybrid_active);
    assert_eq!(snap1.launcher_integration.state, IntegrationState::Active);

    let snap2 = prod_server
        .build_snapshot_with_session(
            &cfg,
            None,
            None,
            None,
            None,
            Some(make_non_hybrid_enabled()),
            None,
        )
        .await;
    assert_eq!(snap2.last_catalog_refresh_at_ms, None);
    assert!(
        snap2.launcher_integration.hybrid_active,
        "latched_hybrid_active must persist after last_catalog_refresh_at_ms drops to None"
    );
    assert_eq!(snap2.launcher_integration.state, IntegrationState::Active);

    // 2. Test-override mode (`hybrid_active_override: Some(false)`): latch is bypassed
    //    so deterministic tests stay unaffected across snapshots.
    let override_server = isolated_ui_server_with(&tmp, cfg_path, |opts| {
        opts.hybrid_active_override = Some(false);
    });
    let ov1 = override_server
        .build_snapshot_with_session(
            &cfg,
            None,
            None,
            None,
            None,
            Some(make_non_hybrid_enabled()),
            None,
        )
        .await;
    assert_eq!(ov1.last_catalog_refresh_at_ms, Some(1_700_000_000_000));
    assert!(ov1.launcher_integration.hybrid_active);
    assert_eq!(ov1.launcher_integration.state, IntegrationState::Active);

    let ov2 = override_server
        .build_snapshot_with_session(
            &cfg,
            None,
            None,
            None,
            None,
            Some(make_non_hybrid_enabled()),
            None,
        )
        .await;
    assert_eq!(ov2.last_catalog_refresh_at_ms, None);
    assert!(
        !ov2.launcher_integration.hybrid_active,
        "hybrid_active_override must bypass latch reads/writes for test determinism"
    );
    assert_eq!(ov2.launcher_integration.state, IntegrationState::Enabled);

    handle.abort();
}

#[tokio::test]
async fn settings_snapshot_omits_update_when_none_and_includes_when_provider_set() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let cfg = config_with_port(free_closed_port().await);
    cfg.save_secure(&cfg_path).expect("save");

    // Default (no provider): `update` is None and omitted from serialized JSON.
    let default_server = isolated_ui_server(&tmp, cfg_path.clone());
    let default_snap = default_server
        .get_settings_snapshot(None)
        .await
        .expect("default snapshot");
    assert_eq!(default_snap.update, None);
    let default_json: Value = serde_json::to_value(&default_snap).expect("to value");
    assert!(
        default_json.get("update").is_none(),
        "update key must be omitted when None to preserve golden fixture compatibility"
    );

    // With provider: `update` is populated with exact wire schema.
    let expected_update = UpdateStatusSnapshot {
        state: UpdateLifecycleState::Available,
        channel: companion_core::InstallChannel::Npx,
        current_version: "0.1.3-dev.2".to_string(),
        latest_version: Some("0.1.3".to_string()),
        can_one_click_upgrade: true,
        fallback_command: companion_core::InstallChannel::Npx
            .fallback_command()
            .to_string(),
        checked_at_ms: Some(1_760_000_000_000),
        error: None,
        checking: false,
        check_error: Some("registry request failed".to_string()),
        last_attempt_at_ms: Some(1_760_000_060_000),
        manual_cooldown_remaining_secs: Some(35),
        auto_check_enabled: false,
        auto_check_disabled_by_env: false,
    };
    let expected_clone = expected_update.clone();
    let provider_server = isolated_ui_server_with(&tmp, cfg_path, move |opts| {
        opts.update_status_provider = Some(Arc::new(move |_| Some(expected_clone.clone())));
    });
    let snap = provider_server
        .get_settings_snapshot(None)
        .await
        .expect("snapshot with update");
    assert_eq!(snap.update.as_ref(), Some(&expected_update));

    let raw = serde_json::to_value(&snap).expect("serialize");
    let upd = raw.get("update").expect("update field");
    assert_eq!(upd["state"], "available");
    assert_eq!(upd["channel"], "npx");
    assert_eq!(upd["current_version"], "0.1.3-dev.2");
    assert_eq!(upd["latest_version"], "0.1.3");
    assert_eq!(upd["can_one_click_upgrade"], true);
    assert_eq!(
        upd["fallback_command"],
        "npx -y agy-companion@latest install"
    );
    assert_eq!(upd["checked_at_ms"], 1_760_000_000_000u64);
    assert!(upd.get("error").is_none());
    assert_eq!(upd["checking"], false);
    assert_eq!(upd["check_error"], "registry request failed");
    assert_eq!(upd["last_attempt_at_ms"], 1_760_000_060_000u64);
    assert_eq!(upd["manual_cooldown_remaining_secs"], 35u64);
    assert_eq!(upd["auto_check_enabled"], false);
    assert_eq!(upd["auto_check_disabled_by_env"], false);

    // Backward-compatible deserialization when additive fields are omitted from legacy wire JSON.
    let legacy_json = r#"{
        "state": "up_to_date",
        "channel": "direct",
        "current_version": "0.2.0",
        "can_one_click_upgrade": false,
        "fallback_command": "https://github.com/Jacksunwei/agy-companion/releases/latest"
    }"#;
    let legacy: UpdateStatusSnapshot =
        serde_json::from_str(legacy_json).expect("legacy update snapshot");
    assert_eq!(legacy.channel, companion_core::InstallChannel::Direct);
    assert!(!legacy.checking);
    assert_eq!(legacy.check_error, None);
    assert_eq!(legacy.last_attempt_at_ms, None);
    assert_eq!(legacy.manual_cooldown_remaining_secs, None);
    assert!(legacy.auto_check_enabled);
    assert!(!legacy.auto_check_disabled_by_env);
}

#[tokio::test]
async fn save_settings_check_for_updates_only_marks_config_changes_and_persists() {
    let args = SaveSettingsArgs {
        check_for_updates: Some(false),
        ..Default::default()
    };
    let split = args
        .clone()
        .into_config_and_auth_patches()
        .expect("patch split");
    assert!(
        split.has_config_changes,
        "SaveSettingsArgs with ONLY check_for_updates must mark has_config_changes == true"
    );
    assert!(split.gemini_api_key.is_none());
    assert!(split.ollama_api_key.is_none());
    assert_eq!(split.config_patch.check_for_updates, Some(Some(false)));

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let server = isolated_ui_server(&tmp, cfg_path.clone());
    assert!(!cfg_path.exists());

    // Saving ONLY check_for_updates: false creates config.json (0600) and updates snapshot.
    let disabled_snap = server
        .save_settings_snapshot(args, None)
        .await
        .expect("save check_for_updates=false");
    assert_eq!(disabled_snap.config.check_for_updates, Some(false));
    assert!(
        cfg_path.is_file(),
        "saving ONLY check_for_updates must persist config.json"
    );
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&cfg_path)
            .expect("cfg metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let persisted = Config::load_or_default(&cfg_path).expect("reload config");
    assert_eq!(persisted.check_for_updates, Some(false));
    assert!(!persisted.updates_enabled());

    // Saving ONLY check_for_updates: true re-enables and persists cleanly.
    let reenabled_snap = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                check_for_updates: Some(true),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save check_for_updates=true");
    assert_eq!(reenabled_snap.config.check_for_updates, Some(true));
    let reloaded = Config::load_or_default(&cfg_path).expect("reload config after true");
    assert_eq!(reloaded.check_for_updates, Some(true));
    assert!(reloaded.updates_enabled());
}

#[test]
fn settings_payload_carries_session_usage_only_when_the_log_was_readable() {
    use companion_core::{SessionUsage, SessionUsageScope, SessionUsageTotals};

    const ACTIVE_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/settings_snapshot_active.json");
    let base: SettingsSnapshot = serde_json::from_str(ACTIVE_FIXTURE).expect("deserialize fixture");

    let without = serde_json::to_value(&base).expect("serialize");
    assert!(
        without.get("session_usage").is_none(),
        "an unavailable log must omit the block, never ship zeros"
    );

    let mut scoped = base;
    scoped.session_usage = Some(SessionUsage {
        scope: Some(SessionUsageScope {
            conversation_id: "00000000-0000-0000-0000-000000000001".to_string(),
            root_conversation_id: "00000000-0000-0000-0000-000000000001".to_string(),
            is_subagent: false,
            conversation_count: 9,
            since_utc: None,
        }),
        totals: SessionUsageTotals {
            requests: 2,
            input: 4_000,
            cached: 2_500,
            cache_write: 0,
            output: 800,
            reasoning: 160,
            cache_hit_ratio: 0.625,
        },
        by_model: Vec::new(),
        generated_at_utc: "2026-12-03T05:58:14Z".to_string(),
        last_persisted_at_utc: Some("2026-12-03T05:58:12Z".to_string()),
    });

    let with = serde_json::to_value(&scoped).expect("serialize");
    let block = with.get("session_usage").expect("session_usage present");
    assert_eq!(block["totals"]["requests"], 2);
    assert_eq!(block["totals"]["input"], 4_000);
    assert_eq!(
        block["scope"]["conversation_id"],
        "00000000-0000-0000-0000-000000000001"
    );
    assert_eq!(block["scope"]["since_utc"], serde_json::Value::Null);
    assert_eq!(block["last_persisted_at_utc"], "2026-12-03T05:58:12Z");
    assert_eq!(block["generated_at_utc"], "2026-12-03T05:58:14Z");
}

#[tokio::test]
async fn settings_snapshot_omits_ls_catalog_refreshed_when_false_and_serializes_when_true() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    config_with_port(free_closed_port().await)
        .save_secure(&cfg_path)
        .expect("save");

    let server = isolated_ui_server(&tmp, cfg_path);
    let mut snap = server.get_settings_snapshot(None).await.expect("snapshot");
    assert!(!snap.ls_catalog_refreshed);

    let when_false = serde_json::to_value(&snap).expect("serialize false");
    assert!(
        when_false.get("ls_catalog_refreshed").is_none(),
        "ls_catalog_refreshed must be omitted when false for golden parity: {when_false}"
    );

    let round_tripped_false: SettingsSnapshot =
        serde_json::from_value(when_false).expect("deserialize omitted");
    assert!(!round_tripped_false.ls_catalog_refreshed);

    snap.ls_catalog_refreshed = true;
    let when_true = serde_json::to_value(&snap).expect("serialize true");
    assert_eq!(
        when_true.get("ls_catalog_refreshed"),
        Some(&Value::Bool(true))
    );

    let round_tripped_true: SettingsSnapshot =
        serde_json::from_value(when_true).expect("deserialize true");
    assert!(round_tripped_true.ls_catalog_refreshed);
}

#[test]
fn antigravity_subscription_state_round_trips_and_omits_when_none() {
    use crate::AntigravitySubscriptionState;

    const ACTIVE_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/settings_snapshot_active.json");
    let base: SettingsSnapshot = serde_json::from_str(ACTIVE_FIXTURE).expect("deserialize fixture");
    assert_eq!(base.antigravity_subscription_state, None);

    let base_json = serde_json::to_value(&base).expect("serialize base");
    assert!(
        base_json.get("antigravity_subscription_state").is_none(),
        "antigravity_subscription_state must be omitted when None: {base_json}"
    );

    for (variant, wire) in [
        (AntigravitySubscriptionState::Loading, "loading"),
        (AntigravitySubscriptionState::Ready, "ready"),
        (AntigravitySubscriptionState::Unavailable, "unavailable"),
    ] {
        let mut snap = base.clone();
        snap.antigravity_subscription_state = Some(variant);
        let serialized = serde_json::to_value(&snap).expect("serialize state");
        assert_eq!(serialized["antigravity_subscription_state"], json!(wire));
        let round_tripped: SettingsSnapshot =
            serde_json::from_value(serialized).expect("deserialize state");
        assert_eq!(round_tripped.antigravity_subscription_state, Some(variant));
    }
}

#[test]
fn host_surface_round_trips_and_omits_desktop_sidecar_default() {
    use crate::types::HostSurface;

    const ACTIVE_FIXTURE: &str =
        include_str!("../../../../ui/tests/fixtures/settings_snapshot_active.json");
    let base: SettingsSnapshot = serde_json::from_str(ACTIVE_FIXTURE).expect("deserialize fixture");
    assert_eq!(base.host_surface, HostSurface::DesktopSidecar);

    let base_json = serde_json::to_value(&base).expect("serialize base");
    assert!(
        base_json.get("host_surface").is_none(),
        "host_surface must be omitted when desktop_sidecar for golden parity: {base_json}"
    );

    let round_tripped_default: SettingsSnapshot =
        serde_json::from_value(base_json).expect("deserialize omitted host_surface");
    assert_eq!(
        round_tripped_default.host_surface,
        HostSurface::DesktopSidecar
    );

    for (variant, wire) in [
        (HostSurface::HubSidecar, "hub_sidecar"),
        (HostSurface::StandaloneBrowser, "standalone_browser"),
    ] {
        let mut snap = base.clone();
        snap.host_surface = variant;
        let serialized = serde_json::to_value(&snap).expect("serialize host_surface");
        assert_eq!(serialized["host_surface"], json!(wire));
        let round_tripped: SettingsSnapshot =
            serde_json::from_value(serialized).expect("deserialize host_surface");
        assert_eq!(round_tripped.host_surface, variant);
    }
}

#[test]
fn golden_wire_fixtures_round_trip() {
    use crate::opencode_go::{OpenCodeGoStatus, OpenCodeGoTestPayload};
    use crate::types::{GetOpenRouterKeyResult, GetOpenRouterModelsResult};
    use companion_core::SessionUsage;

    fn assert_round_trip<T>(name: &str, raw: &str) -> T
    where
        T: serde::de::DeserializeOwned + serde::Serialize,
    {
        let expected: Value =
            serde_json::from_str(raw).unwrap_or_else(|e| panic!("parse {name} JSON: {e}"));
        let parsed: T = serde_json::from_value(expected.clone())
            .unwrap_or_else(|e| panic!("deserialize {name}: {e}"));
        let actual =
            serde_json::to_value(&parsed).unwrap_or_else(|e| panic!("serialize {name}: {e}"));
        assert_eq!(actual, expected, "{name} must round-trip identically");
        parsed
    }

    let ag_sub: AntigravitySubscription = assert_round_trip(
        "settings_antigravity_subscription.json",
        include_str!("../../../../ui/tests/fixtures/settings_antigravity_subscription.json"),
    );
    assert_eq!(ag_sub.tier_name, "Google AI Pro");
    assert_eq!(ag_sub.groups.len(), 2);

    let ocgo_status: OpenCodeGoStatus = assert_round_trip(
        "opencode_go_status.json",
        include_str!("../../../../ui/tests/fixtures/opencode_go_status.json"),
    );
    assert!(ocgo_status.api_key_configured);
    assert_eq!(ocgo_status.enabled_models, ["glm-5.4", "kimi-k3.1-pro"]);

    let ocgo_test: OpenCodeGoTestPayload = assert_round_trip(
        "opencode_go_test.json",
        include_str!("../../../../ui/tests/fixtures/opencode_go_test.json"),
    );
    assert!(ocgo_test.ok);
    let usage = ocgo_test.usage.as_ref().expect("usage windows");
    assert_eq!(usage.rolling.as_ref().map(|w| w.percent), Some(25));
    assert_eq!(usage.weekly.as_ref().map(|w| w.percent), Some(48));
    assert_eq!(usage.monthly.as_ref().map(|w| w.percent), Some(100));

    let session_usage: SessionUsage = assert_round_trip(
        "session_usage.json",
        include_str!("../../../../ui/tests/fixtures/session_usage.json"),
    );
    assert_eq!(session_usage.totals.requests, 4);
    assert!(session_usage.by_model[0].subagent.is_some());

    let reopen_snap: SettingsSnapshot = assert_round_trip(
        "reopen_with_companion.json",
        include_str!("../../../../ui/tests/fixtures/reopen_with_companion.json"),
    );
    assert_eq!(reopen_snap.platform, HostPlatform::Windows);
    assert!(reopen_snap.reopen_pending);
    assert!(!reopen_snap.launcher_integration.hybrid_active);

    let zdr_outage: GetOpenRouterModelsResult = assert_round_trip(
        "openrouter_models_zdr_outage.json",
        include_str!("../../../../ui/tests/fixtures/openrouter_models_zdr_outage.json"),
    );
    assert!(!zdr_outage.zdr_fetched);
    assert!(zdr_outage.zdr_error.is_some());

    let key_error: GetOpenRouterKeyResult = assert_round_trip(
        "openrouter_key_error.json",
        include_str!("../../../../ui/tests/fixtures/openrouter_key_error.json"),
    );
    assert!(key_error.configured);
    assert!(key_error.stale);
    assert!(key_error.key_status.is_some());
    assert!(key_error.last_error.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ls_refresh_readiness_probes_and_latches_hybrid_active() {
    let tmp = TempDir::new().expect("tmp");
    let closed_port = free_closed_port().await;
    let env_hybrid = companion_core::integration::detect_hybrid_active();

    // 1. Unreachable proxy + unlatched production mode -> (current, false, env_hybrid)
    let unreachable_cfg = tmp.path().join("unreachable-config.json");
    config_with_port(closed_port)
        .save_secure(&unreachable_cfg)
        .expect("save unreachable config");
    let unreachable_server = isolated_ui_server_with(&tmp, unreachable_cfg, |opts| {
        opts.hybrid_active_override = None;
    });
    assert_eq!(
        unreachable_server.ls_refresh_readiness().await,
        (HostPlatform::current(), false, env_hybrid)
    );

    // 2. Cold-start proxy returning last_catalog_refresh_at_ms once then null ->
    //    sets hybrid_active = true, latches latched_hybrid_active, and skips /api/stats on subsequent calls.
    let stats_hits = Arc::new(AtomicUsize::new(0));
    let stats_hits_clone = Arc::clone(&stats_hits);
    let return_refresh_ts = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let return_refresh_ts_clone = Arc::clone(&return_refresh_ts);
    let router = Router::new()
        .route(
            "/health",
            get(|| async {
                axum::Json(json!({
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION"),
                    "protocol_version": 1
                }))
            }),
        )
        .route(
            "/api/stats",
            get(move || {
                let hits = Arc::clone(&stats_hits_clone);
                let has_ts = Arc::clone(&return_refresh_ts_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let refresh_ts = if has_ts.load(Ordering::SeqCst) {
                        json!(1_700_000_000_000_u64)
                    } else {
                        Value::Null
                    };
                    axum::Json(json!({
                        "usage": {
                            "requests": 0,
                            "prompt_tokens": 0,
                            "cached_tokens": 0,
                            "output_tokens": 0,
                            "reasoning_tokens": 0,
                            "cache_hit_ratio": 0.0
                        },
                        "cloudcode": {
                            "mode": "auto",
                            "resolved_upstream": "https://cloudcode-pa.googleapis.com",
                            "last_catalog_refresh_at_ms": refresh_ts,
                            "last_catalog_included_proxy_models": false
                        },
                        "proxy_rss_bytes": 1_048_576_u64,
                        "recent_calls": [],
                        "by_model": []
                    }))
                }
            }),
        );
    let (port, handle) = spawn_mock_http(router).await;
    let cfg_path = tmp.path().join("config.json");
    config_with_port(port).save_secure(&cfg_path).expect("save");

    let prod_server = isolated_ui_server_with(&tmp, cfg_path.clone(), |opts| {
        opts.hybrid_active_override = None;
    });
    assert_eq!(
        prod_server.ls_refresh_readiness().await,
        (HostPlatform::current(), true, true)
    );
    let expected_stats_hits = usize::from(!env_hybrid);
    assert_eq!(stats_hits.load(Ordering::SeqCst), expected_stats_hits);
    if !env_hybrid {
        assert!(prod_server.latched_hybrid_active.load(Ordering::Relaxed));
    }

    // Drop refresh timestamp in /api/stats; prod_server stays true without hitting /api/stats again.
    return_refresh_ts.store(false, Ordering::SeqCst);
    assert_eq!(
        prod_server.ls_refresh_readiness().await,
        (HostPlatform::current(), true, true)
    );
    assert_eq!(stats_hits.load(Ordering::SeqCst), expected_stats_hits);

    // 3. Test-override modes (`Some(false)` and `Some(true)`) bypass latch cleanly.
    let override_false = isolated_ui_server_with(&tmp, cfg_path.clone(), |opts| {
        opts.hybrid_active_override = Some(false);
    });
    assert_eq!(
        override_false.ls_refresh_readiness().await,
        (HostPlatform::current(), true, false)
    );

    let hits_before_override_true = stats_hits.load(Ordering::SeqCst);
    let override_true = isolated_ui_server_with(&tmp, cfg_path.clone(), |opts| {
        opts.hybrid_active_override = Some(true);
    });
    assert_eq!(
        override_true.ls_refresh_readiness().await,
        (HostPlatform::current(), true, true)
    );
    assert_eq!(stats_hits.load(Ordering::SeqCst), hits_before_override_true);

    // Once mock proxy stops, prod_server reports proxy_reachable = false while preserving true.
    handle.abort();
    let _ = handle.await;
    assert_eq!(
        prod_server.ls_refresh_readiness().await,
        (HostPlatform::current(), false, true)
    );
    assert_eq!(
        override_false.ls_refresh_readiness().await,
        (HostPlatform::current(), false, false)
    );

    // 4. Corrupt config fails closed without probing any port.
    write_raw_secure(&cfg_path, "{corrupt json");
    assert_eq!(
        override_false.ls_refresh_readiness().await,
        (HostPlatform::current(), false, false)
    );
}

#[tokio::test]
async fn save_settings_migrates_existing_legacy_deepseek_config_on_key_only_save() {
    let tmp = TempDir::new().expect("tempdir");
    let cfg_path = tmp.path().join("config.json");
    let legacy_json = r#"{
        "schema_version": 1,
        "providers": {
            "ollama": {
                "default_model": "deepseek-v4.1-flash:1017",
                "enabled_models": [
                    "deepseek-v4.1-flash:1017",
                    "deepseek-v4.1-flash:1214",
                    "gemma4:31b"
                ]
            },
            "openrouter": {
                "enabled_models": [
                    "deepseek/deepseek-v4.1-flash",
                    "deepseek/deepseek-v4.1-flash-1214",
                    "deepseek/deepseek-v4.1-flash:tee"
                ]
            }
        }
    }"#;
    write_raw_secure(&cfg_path, legacy_json);

    let server = isolated_ui_server(&tmp, cfg_path.clone());
    let snap = server
        .save_settings_snapshot(
            SaveSettingsArgs {
                providers: Some(ProvidersSettingsPatch {
                    gemini: Some(GeminiSettingsPatch {
                        api_key: Some(ApiKeyPatch::Set(
                            "test-gemini-migration-key-12345".to_string(),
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
        .expect("key-only save on legacy config should succeed");

    assert_eq!(
        snap.config.providers.ollama.default_model,
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        snap.config.providers.ollama.enabled_models,
        vec!["deepseek-v4.1-flash".to_string(), "gemma4:31b".to_string()]
    );
    assert_eq!(
        snap.config.providers.openrouter.enabled_models,
        vec![
            "deepseek-v4.1-flash".to_string(),
            "deepseek/deepseek-v4.1-flash:tee".to_string()
        ]
    );

    let persisted: Value =
        serde_json::from_str(&fs::read_to_string(&cfg_path).expect("read migrated config"))
            .expect("valid json");
    assert_eq!(
        persisted["providers"]["ollama"]["default_model"],
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        persisted["providers"]["ollama"]["enabled_models"],
        serde_json::json!(["deepseek-v4.1-flash", "gemma4:31b"])
    );
    assert_eq!(
        persisted["providers"]["openrouter"]["enabled_models"],
        serde_json::json!(["deepseek-v4.1-flash", "deepseek/deepseek-v4.1-flash:tee"])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn save_settings_rolls_back_gemini_auth_when_migration_save_fails_on_read_only_dir() {
    struct RestoreDirMode(PathBuf);
    impl Drop for RestoreDirMode {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let cfg_dir = tmp.path().join("ro_migration_cfg_dir");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg_dir");
    let cfg_path = cfg_dir.join("config.json");
    let legacy_json = r#"{
        "schema_version": 1,
        "providers": {
            "ollama": {
                "enabled_models": ["deepseek-v4.1-flash:1017", "gemma4:31b"]
            }
        }
    }"#;
    write_raw_secure(&cfg_path, legacy_json);

    let auth_store = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    let original_key = "test-orig-gemini-key-01";
    auth_store
        .save_gemini(&GeminiCredentials::new(
            ApiKey::parse_strict(original_key).unwrap(),
        ))
        .expect("seed gemini auth");

    // Make <config_dir> read-only (0500) while keeping <config_dir>/auth writable (0700).
    let _restore_guard = RestoreDirMode(cfg_dir.clone());
    fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o500)).expect("chmod cfg_dir 0500");

    let server = isolated_ui_server_with(&tmp, cfg_path.clone(), |_| {});

    // 1. Gemini-key-only Set on a legacy config (has_config_changes == false, migrated == true)
    //    must fail when config.json write fails and roll back auth/gemini.json to original_key.
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
                            api_key: Some(ApiKeyPatch::Set(
                                "test-mutated-gemini-key-99".to_string()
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
    assert_eq!(
        auth_store
            .load_gemini()
            .expect("reload auth after set rollback")
            .expect("original creds restored")
            .api_key
            .expose(),
        original_key
    );

    // 2. Gemini-key-only Clear on a legacy config must also fail and restore original_key.
    assert!(
        server
            .save_settings_snapshot(
                SaveSettingsArgs {
                    providers: Some(ProvidersSettingsPatch {
                        gemini: Some(GeminiSettingsPatch {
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
            .is_err()
    );
    assert_eq!(
        auth_store
            .load_gemini()
            .expect("reload auth after clear rollback")
            .expect("original creds restored")
            .api_key
            .expose(),
        original_key
    );
}

#[tokio::test]
async fn probe_proxy_sends_scope_active_when_unscoped_and_conversation_id_when_scoped() {
    use axum::extract::RawQuery;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let seen_queries = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let seen_clone = Arc::clone(&seen_queries);

    let router = Router::new()
        .route(
            "/health",
            get(|| async {
                axum::Json(json!({
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION"),
                    "protocol_version": 1
                }))
            }),
        )
        .route(
            "/api/stats",
            get(move |RawQuery(q): RawQuery| {
                let queries = Arc::clone(&seen_clone);
                async move {
                    queries.lock().unwrap().push(q);
                    axum::Json(json!({
                        "usage": {
                            "requests": 1,
                            "prompt_tokens": 100,
                            "cached_tokens": 50,
                            "output_tokens": 10,
                            "reasoning_tokens": 0,
                            "cache_hit_ratio": 0.5
                        },
                        "active_conversation_id": "conv-active-probe-1"
                    }))
                }
            }),
        );
    let (port, handle) = spawn_mock_http(router).await;
    config_with_port(port).save_secure(&cfg_path).expect("save");

    let server = isolated_ui_server(&tmp, cfg_path);
    let unscoped = server.get_settings_snapshot(None).await.expect("unscoped");
    assert_eq!(
        unscoped
            .stats
            .as_ref()
            .and_then(|s| s.active_conversation_id.as_deref()),
        Some("conv-active-probe-1")
    );
    let _scoped = server
        .get_settings_snapshot(Some("conv-scoped-probe-2"))
        .await
        .expect("scoped");

    handle.abort();

    let queries = seen_queries.lock().unwrap().clone();
    assert_eq!(
        queries,
        vec![
            Some("scope=active".to_string()),
            Some("conversation_id=conv-scoped-probe-2".to_string()),
        ]
    );
}
