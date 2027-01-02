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

mod codex;
mod custom_endpoints;
mod deepseek_balance;
mod ollama;
mod ollama_local;
mod openrouter;
mod settings_and_core;
mod subscription;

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
        agy_summaries_dbs: Vec::new(),
        openrouter_metadata_cache: None,
        local_ollama_catalog: None,
        #[cfg(feature = "sqlite")]
        trust_loopback_codex_quota_fixture: false,
        #[cfg(test)]
        agy_summaries_cache_ttl_override: None,
        #[cfg(test)]
        agy_summaries_clock_override: None,
        #[cfg(test)]
        deepseek_balance_url_override: None,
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
