use std::time::Duration;

#[allow(unused_imports)]
use axum::body::Body;
#[allow(unused_imports)]
use http::{HeaderValue, header};
#[allow(unused_imports)]
use tokio::net::TcpListener;

use super::*;
use companion_core::integration::IntegrationOptions;
use companion_ui::{SettingsSnapshot, UiHtmlSource};
use tempfile::TempDir;

mod auth;
mod core_routes;
mod custom_endpoints;
mod ls_refresh_and_opencode_go;
mod ls_snapshot;
mod ollama_local;
mod surface;
mod update_and_ollama;

fn isolated_ui_server(tmp: &TempDir) -> Arc<CompanionUiServer> {
    let cfg_path = tmp.path().join("config.json");
    let opts = UiServerOptions {
        ui_html_source: UiHtmlSource::Fixed(None),
        env_api_key_fallback: false,
        integration_options_override: Some(IntegrationOptions {
            shell: None,
            rc_file: Some(tmp.path().join(".zlogin")),
            binary_path: Some(tmp.path().join("agy-companion")),
            data_dir: Some(tmp.path().join("data")),
            follow_rc_symlink: false,
        }),
        hybrid_active_override: Some(true),
        ..UiServerOptions::default()
    };
    Arc::new(CompanionUiServer::with_options(cfg_path, opts).expect("ui server"))
}

fn write_usage_config(tmp: &TempDir, usage_dir: &std::path::Path) {
    let cfg_path = tmp.path().join("config.json");
    let value = serde_json::json!({ "schema_version": 1, "usage_dir": usage_dir });
    std::fs::write(&cfg_path, serde_json::to_vec(&value).expect("config json"))
        .expect("write config.json");
}

fn seed_usage_rows(usage_dir: &std::path::Path, conversation_id: &str, requests: u64) {
    std::fs::create_dir_all(usage_dir).expect("usage dir");
    let sink = companion_core::SqliteUsageSink::new(usage_dir).expect("sink");
    for index in 0..requests {
        let event = companion_core::UsageEvent {
            timestamp_utc: format!("2026-05-15T10:00:{index:02}Z"),
            request_id: format!("req-{index}"),
            provider: "ollama".to_string(),
            model: "deepseek-v4.1-flash:1017".to_string(),
            input_tokens: 1_000,
            output_tokens: 10,
            cached_tokens: 900,
            reasoning_tokens: 0,
            latency_ms: 1_000,
            source: "proxy".to_string(),
            response_id: None,
            conversation_id: Some(conversation_id.to_string()),
            root_conversation_id: Some(conversation_id.to_string()),
            parent_conversation_id: None,
            cache_write_tokens: 0,
            ttft_ms: None,
            model_display_name: None,
            telemetry_source: companion_core::TelemetrySource::Proxy,
            cascade_step_index: None,
            project: None,
        };
        sink.record_checked(&event).expect("record usage event");
    }
}

const SESSION_USAGE_TEST_CONV: &str = "00000000-0000-0000-0000-000000000001";

fn fixture_settings_snapshot() -> SettingsSnapshot {
    const ACTIVE_FIXTURE: &str =
        include_str!("../../../../../ui/tests/fixtures/settings_snapshot_active.json");
    serde_json::from_str(ACTIVE_FIXTURE).expect("deserialize settings fixture")
}
