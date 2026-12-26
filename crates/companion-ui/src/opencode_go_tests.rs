use std::fs;

use companion_core::{
    ApiKeyPatch, AuthStore, Config, DEFAULT_ENABLED_OPENCODE_GO_MODELS, FileAuthStore,
};
use tempfile::TempDir;

use super::SaveOpenCodeGoArgs;
use crate::tests::isolated_ui_server;

const KEY: &str = "sk-test-opencode-5678";

fn fresh_config(tmp: &TempDir) -> std::path::PathBuf {
    let cfg_path = tmp.path().join("config.json");
    Config::default()
        .save_secure(&cfg_path)
        .expect("save config");
    cfg_path
}

#[tokio::test]
async fn status_save_and_test_round_trip_without_exposing_the_key() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = fresh_config(&tmp);
    let server = isolated_ui_server(&tmp, cfg_path.clone());

    let status = server.get_opencode_go_status().await.expect("status");
    assert!(!status.api_key_configured);
    assert!(!status.supported_models.is_empty());

    let test = server.test_opencode_go().await.expect("test payload");
    assert!(!test.ok);
    assert!(test.message.contains("API key"), "{}", test.message);

    let saved = server
        .save_opencode_go(SaveOpenCodeGoArgs {
            api_key: Some(ApiKeyPatch::Set(KEY.to_string())),
            enabled_models: Some(vec!["glm-5.4".to_string()]),
        })
        .await
        .expect("save");
    assert!(saved.api_key_configured);
    assert_eq!(saved.enabled_models, ["glm-5.4"]);
    assert!(!serde_json::to_string(&saved).unwrap().contains(KEY));
    let reloaded = Config::load_or_default(&cfg_path).expect("reload");
    assert_eq!(reloaded.providers.opencode_go.enabled_models, ["glm-5.4"]);

    let cleared = server
        .save_opencode_go(SaveOpenCodeGoArgs {
            api_key: Some(ApiKeyPatch::Clear),
            enabled_models: None,
        })
        .await
        .expect("clear");
    assert!(!cleared.api_key_configured);
    assert_eq!(cleared.enabled_models, ["glm-5.4"], "models untouched");
}

#[tokio::test]
async fn failed_save_leaves_neither_models_nor_key_changed() {
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = fresh_config(&tmp);
    let server = isolated_ui_server(&tmp, cfg_path.clone());
    let defaults: Vec<String> = DEFAULT_ENABLED_OPENCODE_GO_MODELS
        .iter()
        .map(|m| (*m).to_string())
        .collect();

    // Invalid model list: rejected before the key is written.
    assert!(
        server
            .save_opencode_go(SaveOpenCodeGoArgs {
                api_key: Some(ApiKeyPatch::Set(KEY.to_string())),
                enabled_models: Some(vec!["Not A Model".to_string()]),
            })
            .await
            .is_err()
    );
    let auth = FileAuthStore::for_config_path(&cfg_path).expect("auth store");
    assert!(auth.load_opencode_go().expect("load").is_none());

    // Key write fails (a directory sits where the key file goes): models are not saved.
    fs::create_dir_all(auth.opencode_go_path()).expect("block key path");
    assert!(
        server
            .save_opencode_go(SaveOpenCodeGoArgs {
                api_key: Some(ApiKeyPatch::Set(KEY.to_string())),
                enabled_models: Some(vec!["kimi-k3".to_string()]),
            })
            .await
            .is_err()
    );
    let reloaded = Config::load_or_default(&cfg_path).expect("reload");
    assert_eq!(reloaded.providers.opencode_go.enabled_models, defaults);
}

#[test]
fn status_omits_ls_catalog_refreshed_when_false_and_serializes_when_true() {
    let mut status = super::OpenCodeGoStatus {
        api_key_configured: false,
        api_key_hint: None,
        enabled_models: vec!["glm-5.4".to_string()],
        supported_models: Vec::new(),
        ls_catalog_refreshed: false,
    };
    let val = serde_json::to_value(&status).expect("serialize false");
    assert!(
        val.get("ls_catalog_refreshed").is_none(),
        "false ls_catalog_refreshed must be omitted: {val}"
    );
    let round_trip: super::OpenCodeGoStatus =
        serde_json::from_value(val).expect("deserialize omitted");
    assert!(!round_trip.ls_catalog_refreshed);

    status.ls_catalog_refreshed = true;
    let val_true = serde_json::to_value(&status).expect("serialize true");
    assert_eq!(
        val_true
            .get("ls_catalog_refreshed")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
}

#[test]
fn model_item_serializes_tooltip_fields_and_omits_defaults() {
    let rich = super::OpenCodeGoModelItem {
        id: "glm-5.4".to_string(),
        display_name: "GLM-5.4".to_string(),
        publisher: Some("Z.ai".to_string()),
        description: Some("Flagship multimodal coding model.".to_string()),
        training: false,
        supports_vision: true,
        thinking: true,
        context_window: Some(1_000_000),
        input_per_m: Some(1.0),
        cached_per_m: Some(0.1),
        cache_write_per_m: Some(1.25),
        output_per_m: Some(3.0),
    };
    let val = serde_json::to_value(&rich).expect("serialize rich");
    assert_eq!(val.get("publisher").and_then(|v| v.as_str()), Some("Z.ai"));
    assert_eq!(
        val.get("description").and_then(|v| v.as_str()),
        Some("Flagship multimodal coding model.")
    );
    assert_eq!(
        val.get("supports_vision").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(val.get("thinking").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        val.get("cache_write_per_m").and_then(|v| v.as_f64()),
        Some(1.25)
    );
    assert!(val.get("training").is_none());

    let minimal = super::OpenCodeGoModelItem {
        id: "plain-chat".to_string(),
        display_name: "Plain Chat".to_string(),
        publisher: None,
        description: None,
        training: false,
        supports_vision: false,
        thinking: false,
        context_window: None,
        input_per_m: None,
        cached_per_m: None,
        cache_write_per_m: None,
        output_per_m: None,
    };
    let min_val = serde_json::to_value(&minimal).expect("serialize minimal");
    for omitted in [
        "publisher",
        "description",
        "training",
        "supports_vision",
        "thinking",
        "context_window",
        "input_per_m",
        "cached_per_m",
        "cache_write_per_m",
        "output_per_m",
    ] {
        assert!(
            min_val.get(omitted).is_none(),
            "{omitted} must be omitted when None/false: {min_val}"
        );
    }
    let round_trip: super::OpenCodeGoModelItem =
        serde_json::from_value(min_val).expect("deserialize minimal");
    assert_eq!(round_trip, minimal);
}

#[test]
fn status_from_populates_seed_tooltip_metadata() {
    let status = super::status_from(&Config::default(), None);
    let flash = status
        .supported_models
        .iter()
        .find(|m| m.id == "deepseek-v4.1-flash")
        .expect("deepseek-v4.1-flash");
    assert_eq!(flash.publisher.as_deref(), Some("DeepSeek"));
    assert!(flash.description.as_deref().is_some_and(|d| !d.is_empty()));
    assert!(flash.supports_vision);
    assert!(flash.thinking);

    let step = status
        .supported_models
        .iter()
        .find(|m| m.id == "step-5")
        .expect("step-5");
    assert_eq!(step.publisher.as_deref(), Some("StepFun"));
    assert!(step.supports_vision);
    assert!(step.thinking);

    let iceman = status
        .supported_models
        .iter()
        .find(|m| m.id == "iceman-contributor-free")
        .expect("iceman-contributor-free");
    assert!(
        iceman.thinking,
        "no-effort reasoning seed model still advertises thinking"
    );
}

#[test]
fn model_item_from_info_propagates_reasoning_supported_false_and_cache_write_per_m() {
    let info = companion_core::OpenCodeGoModelInfo {
        id: "plain-chat".to_string(),
        display_name: "Plain Chat".to_string(),
        publisher: None,
        description: None,
        context_window: 200_000,
        max_output_tokens: 32_768,
        supports_vision: false,
        reasoning_field: companion_core::OpenCodeGoReasoningField::None,
        reasoning_supported: false,
        api: companion_core::OpenCodeGoApi::Messages,
        reasoning_toggle: false,
        reasoning_budget_supported: false,
        reasoning_budget_max: None,
        supports_temperature: true,
        supports_top_p: true,
        supports_top_k: true,
        supports_pdf: false,
        supports_explicit_cache: true,
        efforts: Vec::new(),
        default_effort: None,
        tool_choices: None,
        featured: false,
        training: false,
        release_date: None,
        input_per_m: Some(1.5),
        cached_per_m: Some(0.075),
        cache_write_per_m: Some(1.875),
        output_per_m: Some(4.5),
    };
    let item = super::model_item_from_info(&info);
    assert!(!item.thinking);
    assert_eq!(item.cache_write_per_m, Some(1.875));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_opencode_go_updates_usage_cache_and_save_invalidates_on_key_change() {
    use std::net::{Ipv4Addr, SocketAddr};

    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::get;
    use tokio::net::TcpListener;

    let app = Router::new().route(
        "/v1/usage",
        get(|| async {
            (
                StatusCode::OK,
                r#"{"usage":{"rolling":{"status":"ok","percent":12}}}"#,
            )
        }),
    );
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind mock opencode-go");
    let port = listener.local_addr().expect("local addr").port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    tokio::task::yield_now().await;

    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("config.json");
    let mut cfg = Config::default();
    cfg.providers.opencode_go.base_url = format!("http://127.0.0.1:{port}");
    cfg.save_secure(&cfg_path).expect("save config");
    let server = isolated_ui_server(&tmp, cfg_path);

    server
        .save_opencode_go(SaveOpenCodeGoArgs {
            api_key: Some(ApiKeyPatch::Set(KEY.to_string())),
            enabled_models: None,
        })
        .await
        .expect("save key");

    let payload = server.test_opencode_go().await.expect("test opencode go");
    assert!(payload.ok);

    let cached = server.opencode_go_usage_cache().snapshot();
    assert!(!cached.stale);
    assert!(!cached.last_failed);
    assert_eq!(
        cached
            .usage
            .as_ref()
            .and_then(|u| u.rolling.as_ref())
            .map(|w| w.percent),
        Some(12)
    );

    // Changing enabled_models alone keeps valid usage cached.
    server
        .save_opencode_go(SaveOpenCodeGoArgs {
            api_key: None,
            enabled_models: Some(vec!["glm-5.4".to_string()]),
        })
        .await
        .expect("save models");
    assert!(server.opencode_go_usage_cache().snapshot().usage.is_some());
    let snap_with_ocgo = server
        .get_settings_snapshot(None)
        .await
        .expect("settings snapshot with ocgo usage");
    assert!(
        snap_with_ocgo
            .opencode_go_usage
            .as_ref()
            .and_then(|u| u.usage.as_ref())
            .is_some(),
        "SettingsSnapshot must surface cached opencode_go_usage non-blockingly"
    );

    // Clearing/changing key invalidates usage cache.
    server
        .save_opencode_go(SaveOpenCodeGoArgs {
            api_key: Some(ApiKeyPatch::Clear),
            enabled_models: None,
        })
        .await
        .expect("clear key");
    let cleared = server.opencode_go_usage_cache().snapshot();
    assert_eq!(cleared.usage, None);
    assert!(cleared.stale);
    let snap_cleared = server
        .get_settings_snapshot(None)
        .await
        .expect("settings snapshot after clear");
    assert!(
        snap_cleared.opencode_go_usage.is_none(),
        "SettingsSnapshot must omit opencode_go_usage when empty and not failed"
    );

    handle.abort();
}
