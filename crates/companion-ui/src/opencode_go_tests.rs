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
