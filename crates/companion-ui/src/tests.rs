use std::fs;
use std::num::NonZeroU16;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use companion_core::integration::{IntegrationOptions, IntegrationState};
use companion_core::{
    AUTH_DIR_NAME, ApiKey, AuthStore, Config, FileAuthStore, GeminiCredentials, LoopbackHost,
    MemoryAuthStore, curated_codex_model_presets, curated_model_presets,
};
use companion_providers::{
    LsQuotaBucket, LsQuotaGroup, LsUserQuotaSummary, LsUserStatus, LsUserTier,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

use crate::*;

fn isolated_integration_options(tmp: &TempDir) -> IntegrationOptions {
    IntegrationOptions {
        shell: Some(companion_core::ShellKind::Zsh),
        rc_file: Some(tmp.path().join(".zlogin")),
        binary_path: Some(tmp.path().join("agy-companion")),
        data_dir: Some(tmp.path().join("data")),
        follow_rc_symlink: false,
    }
}

fn isolated_ui_server_options(tmp: &TempDir) -> UiServerOptions {
    UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        test_connection_timeout_override: None,
        integration_options_override: Some(isolated_integration_options(tmp)),
        hybrid_active_override: Some(false),
        probe_timeout: companion_providers::DEFAULT_PROBE_TIMEOUT,
        auth_store_override: None,
        codex_auth_override: None,
        update_status_provider: None,
        agy_projects_dir: None,
        openrouter_metadata_cache: None,
        #[cfg(feature = "sqlite")]
        trust_loopback_codex_quota_fixture: false,
    }
}

pub(crate) struct IsolatedUiOptionsProof(());

fn isolated_ui_server_with(
    tmp: &TempDir,
    config_path: PathBuf,
    customize: impl FnOnce(&mut UiServerOptions),
) -> CompanionUiServer {
    let mut opts = isolated_ui_server_options(tmp);
    customize(&mut opts);
    CompanionUiServer::with_isolated_options(IsolatedUiOptionsProof(()), config_path, opts)
        .expect("isolated server")
}

pub(crate) fn isolated_ui_server(tmp: &TempDir, config_path: PathBuf) -> CompanionUiServer {
    isolated_ui_server_with(tmp, config_path, |_| {})
}

fn config_with_port(port: u16) -> Config {
    let mut cfg = Config::default();
    cfg.proxy.port = NonZeroU16::new(port).expect("non-zero port");
    cfg
}

fn write_raw_secure(path: &Path, content: &str) {
    fs::write(path, content).expect("write raw config");
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
}

async fn free_closed_port() -> u16 {
    loop {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        if !(24140..=24160).contains(&port) {
            return port;
        }
    }
}

async fn spawn_mock_http(router: Router) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (port, handle)
}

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

fn ls_bucket(window: &str, fraction: f64, disabled: bool, reset: &str) -> LsQuotaBucket {
    LsQuotaBucket {
        window: Some(window.to_string()),
        remaining_fraction: fraction,
        disabled,
        reset_time: Some(reset.to_string()),
    }
}

fn ls_pro_user_status() -> LsUserStatus {
    LsUserStatus {
        email: Some("user@example.com".to_string()),
        user_tier: Some(LsUserTier {
            id: Some("g1-pro-tier".to_string()),
            name: Some("Google AI Pro".to_string()),
        }),
        plan_status: None,
    }
}

#[test]
fn antigravity_subscription_maps_ls_quota_to_contract_wire_json() {
    let quota = LsUserQuotaSummary {
        groups: vec![
            LsQuotaGroup {
                display_name: Some("Gemini Models".to_string()),
                buckets: vec![
                    ls_bucket("weekly", 0.0, false, "2025-12-03T07:02:57Z"),
                    ls_bucket("5h", 0.99998665, true, "2025-11-30T11:16:52Z"),
                ],
            },
            LsQuotaGroup {
                display_name: Some("Empty".to_string()),
                buckets: vec![],
            },
            LsQuotaGroup {
                display_name: Some("Claude and GPT models".to_string()),
                buckets: vec![
                    ls_bucket("weekly", 0.36778185, false, "2025-12-03T07:06:14Z"),
                    ls_bucket("5h", 1.0, false, "2025-11-30T12:09:19Z"),
                ],
            },
        ],
    };
    let sub = AntigravitySubscription::from_ls(&ls_pro_user_status(), &quota).expect("personal");
    assert_eq!(
        serde_json::to_value(&sub).expect("wire JSON"),
        json!({
            "tier_name": "Google AI Pro",
            "email": "user@example.com",
            "groups": [
                {"display_name": "Gemini Models", "buckets": [
                    {"window": "5h", "remaining_fraction": 0.0, "resets_at_ms": 1_764_501_412_000_u64, "disabled": true},
                    {"window": "weekly", "remaining_fraction": 0.0, "resets_at_ms": 1_764_745_377_000_u64, "disabled": false}]},
                {"display_name": "Claude and GPT models", "buckets": [
                    {"window": "5h", "remaining_fraction": 1.0, "resets_at_ms": 1_764_504_559_000_u64, "disabled": false},
                    {"window": "weekly", "remaining_fraction": 0.36778185, "resets_at_ms": 1_764_745_574_000_u64, "disabled": false}]}
            ]
        })
    );
    assert!(!format!("{sub:?}").contains("user@example.com"));
}

#[test]
fn antigravity_subscription_caps_5h_window_only_when_same_group_weekly_is_zero() {
    let status = ls_pro_user_status();
    let quota = LsUserQuotaSummary {
        groups: vec![
            // weekly == 0.0 with 5h > 0 and disabled == false -> 5h forced to 0.0 and disabled = true
            LsQuotaGroup {
                display_name: Some("Weekly Zero Unflagged".to_string()),
                buckets: vec![
                    ls_bucket("5h", 0.8, false, "2025-11-30T11:16:52Z"),
                    ls_bucket("weekly", 0.0, false, "2025-12-03T07:02:57Z"),
                ],
            },
            // weekly == 0.0 with 5h already 0.0 and disabled == false -> preserves disabled = false
            LsQuotaGroup {
                display_name: Some("Both Zero".to_string()),
                buckets: vec![
                    ls_bucket("5h", 0.0, false, "2025-11-30T11:16:52Z"),
                    ls_bucket("weekly", 0.0, false, "2025-12-03T07:02:57Z"),
                ],
            },
            // <1% weekly (0.004) must NOT zero 5h
            LsQuotaGroup {
                display_name: Some("Weekly Under One Percent".to_string()),
                buckets: vec![
                    ls_bucket("5h", 0.75, false, "2025-11-30T11:16:52Z"),
                    ls_bucket("weekly", 0.004, false, "2025-12-03T07:02:57Z"),
                ],
            },
            // missing weekly leaves 5h untouched
            LsQuotaGroup {
                display_name: Some("Missing Weekly".to_string()),
                buckets: vec![ls_bucket("5h", 0.65, false, "2025-11-30T11:16:52Z")],
            },
            // multi-group isolation: unaffected group with healthy weekly keeps 5h intact
            LsQuotaGroup {
                display_name: Some("Healthy Group".to_string()),
                buckets: vec![
                    ls_bucket("5h", 1.0, false, "2025-11-30T12:09:19Z"),
                    ls_bucket("weekly", 0.37, false, "2025-12-03T07:06:14Z"),
                ],
            },
        ],
    };

    let sub = AntigravitySubscription::from_ls(&status, &quota).expect("subscription");
    assert_eq!(sub.groups.len(), 5);

    let g0 = &sub.groups[0];
    assert_eq!(g0.buckets[0].window, "5h");
    assert_eq!(g0.buckets[0].remaining_fraction, 0.0);
    assert!(g0.buckets[0].disabled);
    assert_eq!(g0.buckets[0].resets_at_ms, Some(1_764_501_412_000));

    let g1 = &sub.groups[1];
    assert_eq!(g1.buckets[0].remaining_fraction, 0.0);
    assert!(!g1.buckets[0].disabled);

    let g2 = &sub.groups[2];
    assert_eq!(g2.buckets[0].remaining_fraction, 0.75);
    assert!(!g2.buckets[0].disabled);

    let g3 = &sub.groups[3];
    assert_eq!(g3.buckets[0].remaining_fraction, 0.65);
    assert!(!g3.buckets[0].disabled);

    let g4 = &sub.groups[4];
    assert_eq!(g4.buckets[0].remaining_fraction, 1.0);
    assert!(!g4.buckets[0].disabled);
}

#[test]
fn antigravity_subscription_normalizes_buckets_and_gates_on_tier_and_groups() {
    let named_group = |name: Option<&str>, buckets: Vec<LsQuotaBucket>| LsUserQuotaSummary {
        groups: vec![LsQuotaGroup {
            display_name: name.map(str::to_string),
            buckets,
        }],
    };
    let one_group = |buckets: Vec<LsQuotaBucket>| named_group(Some("Gemini Models "), buckets);
    let status = ls_pro_user_status();

    let sub = AntigravitySubscription::from_ls(
        &LsUserStatus {
            email: Some("  ".to_string()),
            ..status.clone()
        },
        &one_group(vec![
            ls_bucket("daily", 0.5, false, "2025-11-30T12:09:19Z"),
            ls_bucket("", 0.5, false, "2025-11-30T12:09:19Z"),
            LsQuotaBucket::default(),
            ls_bucket("weekly", 1.7, false, "garbage"),
            ls_bucket(" 5h ", -0.2, false, "2025-11-30T12:09:19+00:00"),
        ]),
    )
    .expect("subscription");
    assert_eq!(sub.email, None, "blank email serializes as null");
    let group = &sub.groups[0];
    assert_eq!(group.display_name, "Gemini Models ", "kept verbatim");
    let summary: Vec<(&str, f64, Option<u64>)> = group
        .buckets
        .iter()
        .map(|b| (b.window.as_str(), b.remaining_fraction, b.resets_at_ms))
        .collect();
    assert_eq!(
        summary,
        vec![("5h", 0.0, Some(1_764_504_559_000)), ("weekly", 1.0, None),]
    );

    let tier_id_only = LsUserStatus {
        user_tier: Some(LsUserTier {
            id: Some("g1-pro-tier".to_string()),
            name: Some(String::new()),
        }),
        ..status.clone()
    };
    let valid = one_group(vec![ls_bucket("5h", 1.0, false, "x")]);
    assert_eq!(
        AntigravitySubscription::from_ls(&tier_id_only, &valid).map(|s| s.tier_name),
        Some("g1-pro-tier".to_string())
    );

    let no_tier = LsUserStatus {
        user_tier: None,
        ..status.clone()
    };
    let blank_tier = LsUserStatus {
        user_tier: Some(LsUserTier::default()),
        ..status.clone()
    };
    let valid_buckets = || vec![ls_bucket("5h", 1.0, false, "x")];
    let unnamed = named_group(None, valid_buckets());
    let blank_named = named_group(Some("  "), valid_buckets());
    for (label, user, quota) in [
        ("no tier", &no_tier, &valid),
        ("blank tier", &blank_tier, &valid),
        ("no groups", &status, &LsUserQuotaSummary::default()),
        ("unnamed group", &status, &unnamed),
        ("blank group name", &status, &blank_named),
        (
            "only unknown or empty windows",
            &status,
            &one_group(vec![
                LsQuotaBucket::default(),
                ls_bucket("daily", 1.0, false, "x"),
            ]),
        ),
    ] {
        assert_eq!(
            AntigravitySubscription::from_ls(user, quota),
            None,
            "{label}"
        );
    }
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
        include_str!("../../../ui/tests/fixtures/settings_snapshot_active.json");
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
                    default_model: "gemini-4-hydrogen".to_string(),
                    enabled_models: default_enabled_gemini_models(),
                    timeout_secs: 900,
                    api_key_configured: true,
                    api_key_hint: Some("AIza...1234".to_string()),
                },
                codex: RedactedCodexConfig::default(),
                ollama: RedactedOllamaConfig::default(),
                openrouter: companion_core::RedactedOpenRouterConfig::default(),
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
                    output_tokens: 200,
                    reasoning_tokens: 40,
                    total_latency_ms: 320,
                    subagent: None,
                },
            ],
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
        codex_login_pending: false,
        reopen_pending: false,
        codex_usage_limits: None,
        ollama_balance: None,
        openrouter_key_status: None,
        antigravity_subscription: None,
        platform: HostPlatform::Macos,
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
        "../../../ui/tests/fixtures/settings_codex_usage_limits.json"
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
        "../../../ui/tests/fixtures/settings_ollama_balance.json"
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
        include_str!("../../../ui/tests/fixtures/settings_snapshot_day0_offline.json");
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
        codex_login_pending: false,
        reopen_pending: false,
        codex_usage_limits: None,
        ollama_balance: None,
        openrouter_key_status: None,
        antigravity_subscription: None,
        platform: HostPlatform::Macos,
        account_plan: AccountPlanStatus::from_config_and_stats(&CloudCodeUpstream::Auto, None),
        proxy_rss_bytes: None,
        ls_telemetry_active: false,
        last_catalog_refresh_at_ms: None,
        ls_catalog_refreshed: false,
        update: None,
    };
    let expected_day0: Value = serde_json::from_str(DAY0_FIXTURE).expect("parse day0 fixture");
    assert_eq!(
        serde_json::to_value(&day0_snapshot).expect("serialize day0 snapshot"),
        expected_day0
    );
    assert_eq!(
        serde_json::from_str::<SettingsSnapshot>(DAY0_FIXTURE).expect("roundtrip day0"),
        day0_snapshot
    );

    // 3. usage_summary_7d.json
    const USAGE_FIXTURE: &str = include_str!("../../../ui/tests/fixtures/usage_summary_7d.json");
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
        include_str!("../../../ui/tests/fixtures/test_connection_ok.json");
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
        include_str!("../../../ui/tests/fixtures/start_codex_login.json");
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
        include_str!("../../../ui/tests/fixtures/update_status_available.json");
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
        "../../../ui/tests/fixtures/settings_codex_usage_limits.json"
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
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("save codex settings");
    assert_eq!(saved.config.providers.codex.default_model, "gpt-6.2-astra");
    assert_eq!(
        saved.config.providers.codex.enabled_models,
        vec!["gpt-6.2-astra", "gpt-6.1-terra"]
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

    // 4. 401 records last_error while preserving stale snapshot.
    *mode.lock().unwrap() = "401";
    let unauth_401 = server
        .test_connection_payload(TestConnectionProvider::Ollama)
        .await
        .expect("401 payload");
    assert!(!unauth_401.ok);
    let snap_401 = server
        .get_settings_snapshot(None)
        .await
        .expect("snap after 401")
        .ollama_balance
        .expect("stale preserved on 401");
    assert_eq!(
        snap_401
            .snapshot
            .as_ref()
            .unwrap()
            .included
            .as_ref()
            .unwrap()
            .balance_usd,
        18.5
    );
    assert!(snap_401.last_error.is_some());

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
fn settings_payload_carries_session_usage_only_when_the_log_was_readable() {
    use companion_core::{SessionUsage, SessionUsageScope, SessionUsageTotals};

    const ACTIVE_FIXTURE: &str =
        include_str!("../../../ui/tests/fixtures/settings_snapshot_active.json");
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
        include_str!("../../../ui/tests/fixtures/openrouter_models_catalog.json");
    const KEY_FIXTURE: &str = include_str!("../../../ui/tests/fixtures/openrouter_key_status.json");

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
        include_str!("../../../ui/tests/fixtures/settings_antigravity_subscription.json"),
    );
    assert_eq!(ag_sub.tier_name, "Google AI Pro");
    assert_eq!(ag_sub.groups.len(), 2);

    let ocgo_status: OpenCodeGoStatus = assert_round_trip(
        "opencode_go_status.json",
        include_str!("../../../ui/tests/fixtures/opencode_go_status.json"),
    );
    assert!(ocgo_status.api_key_configured);
    assert_eq!(ocgo_status.enabled_models, ["glm-5.4", "kimi-k3.1-pro"]);

    let ocgo_test: OpenCodeGoTestPayload = assert_round_trip(
        "opencode_go_test.json",
        include_str!("../../../ui/tests/fixtures/opencode_go_test.json"),
    );
    assert!(ocgo_test.ok);
    let usage = ocgo_test.usage.as_ref().expect("usage windows");
    assert_eq!(usage.rolling.as_ref().map(|w| w.percent), Some(25));
    assert_eq!(usage.weekly.as_ref().map(|w| w.percent), Some(48));
    assert_eq!(usage.monthly.as_ref().map(|w| w.percent), Some(100));

    let session_usage: SessionUsage = assert_round_trip(
        "session_usage.json",
        include_str!("../../../ui/tests/fixtures/session_usage.json"),
    );
    assert_eq!(session_usage.totals.requests, 4);
    assert!(session_usage.by_model[0].subagent.is_some());

    let reopen_snap: SettingsSnapshot = assert_round_trip(
        "reopen_with_companion.json",
        include_str!("../../../ui/tests/fixtures/reopen_with_companion.json"),
    );
    assert_eq!(reopen_snap.platform, HostPlatform::Windows);
    assert!(reopen_snap.reopen_pending);
    assert!(!reopen_snap.launcher_integration.hybrid_active);

    let zdr_outage: GetOpenRouterModelsResult = assert_round_trip(
        "openrouter_models_zdr_outage.json",
        include_str!("../../../ui/tests/fixtures/openrouter_models_zdr_outage.json"),
    );
    assert!(!zdr_outage.zdr_fetched);
    assert!(zdr_outage.zdr_error.is_some());

    let key_error: GetOpenRouterKeyResult = assert_round_trip(
        "openrouter_key_error.json",
        include_str!("../../../ui/tests/fixtures/openrouter_key_error.json"),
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
