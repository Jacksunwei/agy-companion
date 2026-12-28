use std::collections::HashMap;
use std::io::ErrorKind;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use companion_core::{AuthStore, FileAuthStore, SqliteUsageSink, UsageSink, WakeDetector};
use companion_providers::{
    CodexAuth, CodexAuthManager, CodexAuthOptions, CodexQuotaPublisher,
    DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT, LocalOllamaCatalogCache, LoopbackProxyClient,
    OllamaProvider, OpenCodeGoUsageCache, OpenRouterCatalogPriceObserver, UsageCostObserver,
};
use companion_proxy::{
    OpenRouterMetadataCache, OpenRouterMetadataLoader, ProcessLivenessChecker, ProxyError,
    ProxyState, ProxyStateOptions, SidecarSnapshotFetcher, WatchClientKind, WatchEntry,
    WatchRegistry,
};

#[cfg(test)]
use crate::daemon::PortStartupLockGuard;
use crate::daemon::{
    MAX_PROXY_LOG_BYTES, PROXY_LOG_FILENAME, PROXY_LOG_ROTATED_FILENAME, PROXY_PID_FILENAME,
    ProxyPidGuard, ProxyPidInfo, RotatingFileWriter, ServeLogTarget, read_proxy_pid,
    reject_non_regular_target, resolve_runtime_data_dir, write_proxy_pid,
};
use crate::process::{GracefulStopOutcome, OsProcessLivenessChecker, PidVerifyResult};
use crate::{CliError, load_config_checked, precheck_existing_data_dir, resolve_cli_config_path};

mod adopt;
#[cfg(all(test, unix))]
mod adopt_tests;
mod codex_quota;
pub(crate) mod mcp_bridge;
mod openrouter_quota;
pub(crate) mod parent_watch;
mod startup_lock;
#[cfg(test)]
mod tests;

use adopt::*;
use startup_lock::*;

pub const ADOPT_RUNNING_POLL_INTERVAL: Duration = Duration::from_millis(500);
pub const WATCH_PID_POLL_INTERVAL: Duration = Duration::from_millis(500);
const PROXY_SUMMARIES_BACKFILL_INTERVAL: Duration = Duration::from_secs(60);

fn spawn_proxy_summaries_backfill_task(
    sqlite_sink: Arc<SqliteUsageSink>,
    summaries_dbs: Vec<PathBuf>,
    interval: Duration,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    if summaries_dbs.is_empty() {
        return None;
    }
    Some(tokio::spawn(async move {
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            let sink = Arc::clone(&sqlite_sink);
            let dbs = summaries_dbs.clone();
            match tokio::task::spawn_blocking(move || {
                sink.backfill_agy_projects_from_summaries_dbs(&dbs)
            })
            .await
            {
                Ok(Ok(updated)) if updated > 0 => {
                    tracing::debug!(
                        updated,
                        "proxy-side backfill attributed historical Antigravity projects"
                    );
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    tracing::debug!(
                        error = %err,
                        "proxy-side Antigravity project backfill failed; continuing"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        error = %err,
                        "proxy-side Antigravity project backfill task panicked"
                    );
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(interval) => {}
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                }
            }
        }
    }))
}

pub const CODEX_OAUTH_ISSUER_ENV: &str = "AGY_COMPANION_CODEX_OAUTH_ISSUER";
pub const CODEX_CALLBACK_PORT_ENV: &str = "AGY_COMPANION_CODEX_CALLBACK_PORT";
#[cfg(debug_assertions)]
pub const TEST_HEALTH_VERSION_ENV: &str = "AGY_COMPANION_TEST_HEALTH_VERSION";

#[cfg(debug_assertions)]
fn resolve_test_health_version_override() -> Option<String> {
    let raw = std::env::var(TEST_HEALTH_VERSION_ENV).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 32 || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    Some(trimmed.to_string())
}

fn resolve_proxy_role(options: &ServeOptions) -> &'static str {
    if options.watch_pid.is_some()
        || options.replace_stale
        || options.idle_shutdown_secs.is_some_and(|secs| secs > 0)
    {
        "bootstrap"
    } else {
        "standalone"
    }
}

fn codex_auth_options_from_env() -> Result<CodexAuthOptions, CliError> {
    let mut opts = CodexAuthOptions::default();
    if let Ok(raw_issuer) = std::env::var(CODEX_OAUTH_ISSUER_ENV) {
        let trimmed = raw_issuer.trim();
        if !trimmed.is_empty() {
            companion_core::validate_upstream_url(trimmed)?;
            opts.oauth_issuer = trimmed.to_string();
        }
    }
    if let Ok(raw_port) = std::env::var(CODEX_CALLBACK_PORT_ENV) {
        let trimmed = raw_port.trim();
        if !trimmed.is_empty() {
            let port: u16 = trimmed.parse().map_err(|_| {
                CliError::Install(format!(
                    "invalid {CODEX_CALLBACK_PORT_ENV} value '{trimmed}': expected integer 0..=65535"
                ))
            })?;
            opts.callback_bind_port = port;
        }
    }
    Ok(opts)
}

#[allow(clippy::too_many_arguments)]
fn build_serve_proxy_state(
    config: companion_core::Config,
    usage_sink: Arc<dyn UsageSink>,
    usage_dir: PathBuf,
    config_path: PathBuf,
    auth_store: Arc<dyn AuthStore>,
    proxy_role: &str,
    upstream_catalog: Arc<companion_core::UpstreamModelCatalog>,
    quota_tx: tokio::sync::mpsc::Sender<companion_core::CodexRateLimitObservation>,
    openrouter_tx: tokio::sync::mpsc::Sender<openrouter_quota::OpenRouterQuotaEvent>,
    openrouter_metadata_cache: OpenRouterMetadataCache,
    openrouter_metadata_loader: OpenRouterMetadataLoader,
    local_ollama_catalog: Arc<LocalOllamaCatalogCache>,
    codex_auth: Arc<CodexAuthManager>,
    wake_detector: Arc<WakeDetector>,
    mcp_bridge_token: String,
    sidecar_snapshot_fetcher: SidecarSnapshotFetcher,
    opencode_go_usage_cache: Arc<OpenCodeGoUsageCache>,
    control_token: String,
    watch_registry: Arc<WatchRegistry>,
    liveness_checker: Arc<dyn ProcessLivenessChecker>,
    #[cfg(feature = "dev-debug")] debug_paths: (PathBuf, PathBuf),
    #[cfg(debug_assertions)] health_version_override: Option<String>,
) -> Result<ProxyState, CliError> {
    let openrouter_publisher = Arc::new(
        openrouter_quota::OpenRouterQuotaPublisher::new(openrouter_tx)
            .with_metadata_cache(Arc::clone(&openrouter_metadata_cache)),
    );
    #[allow(unused_mut)]
    let mut state_opts = ProxyStateOptions {
        config_path: Some(config_path),
        auth_store: Some(auth_store),
        role: Some(proxy_role.to_string()),
        upstream_catalog: Some(upstream_catalog),
        codex_quota_publisher: Some(CodexQuotaPublisher::new(quota_tx)),
        openrouter_cost_observer: Some(
            Arc::clone(&openrouter_publisher) as Arc<dyn UsageCostObserver>
        ),
        openrouter_price_observer: Some(
            openrouter_publisher as Arc<dyn OpenRouterCatalogPriceObserver>,
        ),
        openrouter_metadata_cache: Some(openrouter_metadata_cache),
        openrouter_metadata_loader: Some(openrouter_metadata_loader),
        local_ollama_catalog: Some(local_ollama_catalog),
        wake_detector: Some(wake_detector),
        mcp_bridge_token: Some(mcp_bridge_token),
        sidecar_snapshot_fetcher: Some(sidecar_snapshot_fetcher),
        codex_quota_loader: Some(mcp_bridge::build_codex_quota_loader(usage_dir.clone())),
        ollama_quota_loader: Some(mcp_bridge::build_ollama_quota_loader(usage_dir.clone())),
        openrouter_key_status_loader: Some(mcp_bridge::build_openrouter_key_status_loader(
            usage_dir,
        )),
        opencode_go_usage_cache: Some(opencode_go_usage_cache),
        control_token: Some(control_token),
        watch_registry: Some(watch_registry),
        liveness_checker: Some(liveness_checker),
        watch_shutdown_enabled: proxy_role == "bootstrap",
        ..Default::default()
    };
    #[cfg(feature = "dev-debug")]
    {
        state_opts.debug_config_path = Some(debug_paths.0);
        state_opts.debug_cache_dir = Some(debug_paths.1);
    }
    #[cfg(debug_assertions)]
    {
        state_opts.health_version_override = health_version_override;
    }
    ProxyState::from_config_with_codex_auth(
        config,
        usage_sink,
        state_opts,
        codex_auth as Arc<dyn CodexAuth>,
    )
    .map_err(CliError::from)
}

struct SidecarShutdownGuard(tokio::sync::watch::Sender<bool>);

impl Drop for SidecarShutdownGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

async fn shutdown_sidecar_ui(
    sidecar_shutdown_guard: Option<SidecarShutdownGuard>,
    sidecar_ui_handle: &mut Option<tokio::task::JoinHandle<()>>,
) {
    drop(sidecar_shutdown_guard);
    if let Some(handle) = sidecar_ui_handle.take() {
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }
}

async fn verify_stale_proxy_before_handoff(
    pid_info: &ProxyPidInfo,
    addr: std::net::SocketAddr,
    source: std::io::Error,
) -> Result<bool, CliError> {
    let target_pid = pid_info.pid;
    let verify_info = pid_info.clone();
    match tokio::task::spawn_blocking(move || {
        crate::process::verify_proxy_pid_process(&verify_info)
    })
    .await
    {
        Ok(Ok(PidVerifyResult::VerifiedCompanion { .. })) => Ok(true),
        Ok(Ok(PidVerifyResult::AlreadyDead)) => {
            tracing::debug!(
                stale_pid = target_pid,
                "stale agy-companion proxy already exited before handoff"
            );
            Ok(false)
        }
        Ok(Ok(PidVerifyResult::UnrelatedProcess { reason })) => {
            tracing::warn!(
                pid = target_pid,
                reason = %reason,
                "refusing --replace-stale handoff: PID verification rejected target"
            );
            Err(CliError::Proxy(ProxyError::Bind { addr, source }))
        }
        Ok(Err(err)) => {
            tracing::warn!(
                error = %err,
                pid = target_pid,
                "failed to verify stale agy-companion proxy PID"
            );
            Err(CliError::Proxy(ProxyError::Bind { addr, source }))
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                pid = target_pid,
                "blocking PID verification task panicked"
            );
            Err(CliError::Proxy(ProxyError::Bind { addr, source }))
        }
    }
}

#[derive(Default)]
pub struct ServeOptions {
    pub port_override: Option<u16>,
    pub config_override: Option<PathBuf>,
    pub adopt_running: bool,
    pub auto_enable_launcher: bool,
    pub idle_shutdown_secs: Option<u64>,
    pub watch_pid: Option<u32>,
    pub replace_stale: bool,
    pub log_target: Option<ServeLogTarget>,
}

pub async fn run_serve(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
) -> Result<(), CliError> {
    run_serve_with_options(port_override, config_override, false).await
}

pub async fn run_serve_with_options(
    port_override: Option<u16>,
    config_override: Option<PathBuf>,
    adopt_running: bool,
) -> Result<(), CliError> {
    run_serve_configured(ServeOptions {
        port_override,
        config_override,
        adopt_running,
        auto_enable_launcher: false,
        idle_shutdown_secs: None,
        watch_pid: None,
        replace_stale: false,
        log_target: None,
    })
    .await
}

pub async fn run_serve_configured(options: ServeOptions) -> Result<(), CliError> {
    if options.port_override == Some(0) {
        return Err(CliError::InvalidPort(0));
    }
    if options.adopt_running && options.replace_stale {
        return Err(CliError::Install(
            "--adopt-running and --replace-stale cannot be used together".to_string(),
        ));
    }
    if let Some(pid) = options.watch_pid
        && (pid <= 1 || pid > i32::MAX as u32)
    {
        return Err(CliError::Install(format!(
            "invalid --watch-pid {pid}: expected integer between 2 and {}",
            i32::MAX
        )));
    }

    let config_path = resolve_cli_config_path(options.config_override.as_deref())?;
    let mut config = load_config_checked(&config_path)?;
    if let Some(port) = options.port_override {
        config.proxy.port = NonZeroU16::new(port).ok_or(CliError::InvalidPort(0))?;
    }
    config.validate()?;
    crate::precheck_existing_auth_dir(&config_path)?;

    let usage_dir = config.effective_usage_dir()?;
    precheck_existing_data_dir(&usage_dir)?;
    let usage_db = usage_dir.join(companion_core::USAGE_DB_FILENAME);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let candidate = if suffix.is_empty() {
            usage_db.clone()
        } else {
            companion_core::fs_safe::append_os_suffix(&usage_db, suffix)
        };
        companion_core::fs_safe::inspect_regular_file_if_exists(&candidate, None)?;
    }
    let runtime_data_dir = resolve_runtime_data_dir(&config)?;
    if precheck_existing_data_dir(&runtime_data_dir)? {
        reject_non_regular_target(
            &runtime_data_dir.join(PROXY_PID_FILENAME),
            "proxy PID files",
        )?;
        reject_non_regular_target(
            &runtime_data_dir.join(PROXY_LOG_FILENAME),
            "proxy log files",
        )?;
        reject_non_regular_target(
            &runtime_data_dir.join(PROXY_LOG_ROTATED_FILENAME),
            "rotated proxy log files",
        )?;
    }

    let mut adopt_parent_watcher = if options.adopt_running {
        match parent_watch::AdoptParentWatcher::capture().await {
            parent_watch::StartupParentCheck::Live(watcher) => Some(watcher),
            parent_watch::StartupParentCheck::AlreadyOrphaned(reason) => {
                tracing::info!(
                    ?reason,
                    "serve --adopt-running started without a live parent/ancestor; exiting cleanly"
                );
                return Ok(());
            }
        }
    } else {
        None
    };

    if options.auto_enable_launcher {
        let auto_cfg_path = config_path.clone();
        match tokio::task::spawn_blocking(move || {
            companion_core::integration::ensure_first_run_launcher_enabled(
                &auto_cfg_path,
                &companion_core::integration::IntegrationOptions::default(),
            )
        })
        .await
        {
            Ok(Ok(outcome)) => {
                tracing::info!(?outcome, "first-run launcher auto-enable completed");
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "first-run launcher auto-enable failed; continuing proxy startup"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "first-run launcher auto-enable task panicked; continuing proxy startup"
                );
            }
        }
    }

    let sqlite_sink = Arc::new(SqliteUsageSink::new(usage_dir)?);
    if usage_db.exists()
        && let Err(err) = sqlite_sink.normalize_historical_rows()
    {
        tracing::warn!(
            error = %err,
            "failed to normalize historical usage.db rows at startup; continuing"
        );
    }
    #[cfg(feature = "dev-debug")]
    let debug_paths = {
        let paths = companion_ui::dev_debug::resolve_debug_paths(&config_path, &config)?;
        let sweep_cfg_path = paths.0.clone();
        let sweep_cache_dir = paths.1.clone();
        match tokio::task::spawn_blocking(move || -> Result<(), companion_core::CoreError> {
            let debug_cfg =
                companion_core::dev_debug::DebugConfig::load_or_default(&sweep_cfg_path)?;
            companion_core::dev_debug::cleanup_expired_now(&sweep_cache_dir, debug_cfg.ttl_secs)?;
            Ok(())
        })
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    error = %err,
                    "startup dev-debug TTL sweep failed; continuing startup"
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "startup dev-debug TTL sweep task panicked; continuing startup"
                );
            }
        }
        paths
    };
    let usage_sink: Arc<dyn UsageSink> = Arc::clone(&sqlite_sink) as Arc<dyn UsageSink>;
    let auth_store: Arc<dyn AuthStore> = Arc::new(FileAuthStore::for_config_path(&config_path)?);
    let wake_detector = Arc::new(WakeDetector::new());
    companion_providers::enable_opencode_go_catalog_refresh();
    let mut codex_auth_options = codex_auth_options_from_env()?;
    codex_auth_options.wake_detector = Some(Arc::clone(&wake_detector));
    let codex_auth = Arc::new(
        CodexAuthManager::with_options(Arc::clone(&auth_store), codex_auth_options)
            .map_err(|err| CliError::Proxy(ProxyError::Provider(err)))?,
    );

    // Pre-register SIGTERM and SIGHUP before binding so host-restart signals are never missed.
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    let mut signal_shutdown_fut: std::pin::Pin<
        Box<dyn std::future::Future<Output = ()> + Send + 'static>,
    > = Box::pin(async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        #[cfg(unix)]
        let terminate = async {
            if let Some(ref mut stream) = sigterm {
                let _ = stream.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        #[cfg(unix)]
        let hangup = async {
            if let Some(ref mut stream) = sighup {
                let _ = stream.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        #[cfg(not(unix))]
        let hangup = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {
                tracing::info!("received Ctrl-C, shutting down proxy");
            }
            _ = terminate => {
                tracing::info!("received SIGTERM, shutting down proxy");
            }
            _ = hangup => {
                tracing::info!("received SIGHUP, shutting down proxy");
            }
        }
    });

    let (sidecar_shutdown_tx, sidecar_shutdown_rx) = tokio::sync::watch::channel(false);
    let mut sidecar_shutdown_guard = Some(SidecarShutdownGuard(sidecar_shutdown_tx));
    let mut proxy_backfill_handle: Option<tokio::task::JoinHandle<()>> = None;
    let upstream_catalog = Arc::new(companion_core::UpstreamModelCatalog::new());
    let openrouter_metadata_cache: OpenRouterMetadataCache = Arc::new(RwLock::new(HashMap::new()));
    let local_ollama_catalog = Arc::new(LocalOllamaCatalogCache::new(
        config.providers.ollama_local.base_url.clone(),
    ));
    if config.providers.ollama_local.enabled {
        let warm_cfg = config.providers.ollama_local.clone();
        let warm_catalog = Arc::clone(&local_ollama_catalog);
        let warm_wake = Arc::clone(&wake_detector);
        tokio::spawn(async move {
            if let Ok(provider) =
                OllamaProvider::from_local_config_with_catalog(&warm_cfg, warm_wake, warm_catalog)
            {
                let _ = provider
                    .discover_local_models(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT)
                    .await;
            }
        });
    }
    let ls_collector = crate::ls_collector::spawn_ls_collector_from_env_with_catalog(
        Arc::clone(&sqlite_sink),
        Some(Arc::clone(&upstream_catalog)),
        sidecar_shutdown_rx.clone(),
    );
    #[allow(unused_mut, unused_variables)]
    let mut sidecar_ui_handle =
        if let Some(sidecar_cfg) = crate::sidecar_ui::SidecarUiConfig::from_env() {
            let mut ui_shutdown_rx = sidecar_shutdown_rx.clone();
            match crate::sidecar_ui::bind_and_spawn_sidecar_ui_with_caches(
                config_path.clone(),
                sidecar_cfg,
                Some(Arc::clone(&auth_store)),
                Some(Arc::clone(&codex_auth)),
                ls_collector.clone(),
                Some(Arc::clone(&openrouter_metadata_cache)),
                Some(Arc::clone(&local_ollama_catalog)),
                async move {
                    let _ = ui_shutdown_rx.wait_for(|&stopped| stopped).await;
                },
            )
            .await
            {
                Ok((_, handle)) => Some(handle),
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to start sidecar Web UI server; continuing proxy startup"
                    );
                    None
                }
            }
        } else {
            None
        };

    #[cfg(debug_assertions)]
    let health_version_override = resolve_test_health_version_override();
    #[cfg(debug_assertions)]
    let expected_version = health_version_override
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    #[cfg(not(debug_assertions))]
    let expected_version = env!("CARGO_PKG_VERSION").to_string();

    let listen_port = config.proxy.port.get();

    // Pure adopt/supervise mode for plugin sidecars: NEVER bind `listen_port`, NEVER prebuild
    // `ProxyState`, and NEVER write `proxy.pid` / `proxy.log`. Port ownership belongs exclusively
    // to a detached `bootstrap` daemon (or manual `standalone` `agy-companion serve`).
    if options.adopt_running {
        let mut parent_watcher = adopt_parent_watcher
            .take()
            .expect("adopt_running guarantees AdoptParentWatcher");
        let probe = LoopbackProxyClient::with_default_timeouts()?;
        let startup_exe = std::env::current_exe().ok();
        let mut adopt_controller = AdoptUpgradeController::new(
            config_path.clone(),
            listen_port,
            expected_version.clone(),
            startup_exe,
        );
        adopt_controller.set_cached_host_ancestor(parent_watcher.host_ancestor());
        let mut logged_adopt = false;
        let mut last_adopted_version: Option<String> = None;

        loop {
            adopt_controller.reap_children();
            if let Some(reason) = parent_watcher.check_exit_on_tick().await {
                tracing::info!(
                    ?reason,
                    "parent or Antigravity ancestor exited; shutting down adopt sidecar"
                );
                shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                return Ok(());
            }

            if let Some(health) = probe.probe_healthy_companion(listen_port, None).await {
                if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                    tracing::info!(
                        ?reason,
                        "parent exited during health probe; shutting down adopt sidecar"
                    );
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle)
                        .await;
                    return Ok(());
                }
                adopt_controller.on_healthy();
                let version_changed =
                    last_adopted_version.as_deref() != Some(health.version.as_str());
                if !logged_adopt || version_changed {
                    if !logged_adopt {
                        tracing::info!(
                            port = listen_port,
                            running_version = %health.version,
                            role = ?health.role,
                            "detected running agy-companion proxy; supervising in adopt mode"
                        );
                        logged_adopt = true;
                    }
                    if let Some(host) = adopt_controller.resolve_watch_host().await {
                        let runtime_pid_path = runtime_data_dir.join(PROXY_PID_FILENAME);
                        let _ = crate::daemon::register_watch_pid_with_retry(
                            &probe,
                            &runtime_pid_path,
                            listen_port,
                            host.pid,
                            AdoptUpgradeController::watch_client_kind(host.kind),
                        )
                        .await;
                    }
                    last_adopted_version = Some(health.version.clone());
                }
                if let Some(target) = adopt_controller
                    .tick_guarded(&health.version, || {
                        parent_watcher.has_parent_exited_fast().is_some()
                    })
                    .await
                {
                    #[cfg(unix)]
                    {
                        if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                            tracing::info!(
                                ?reason,
                                "parent exited before self-exec upgrade; shutting down adopt sidecar"
                            );
                            shutdown_sidecar_ui(
                                sidecar_shutdown_guard.take(),
                                &mut sidecar_ui_handle,
                            )
                            .await;
                            return Ok(());
                        }
                        match target.reason {
                            SelfExecReason::VersionUpgrade => {
                                tracing::info!(
                                    running_version = %expected_version,
                                    active_version = %health.version,
                                    target_exe = %target.exe.display(),
                                    "bootstrap converged to upgraded version; self-execing upgraded sidecar binary"
                                );
                            }
                            SelfExecReason::BinaryRebuilt => {
                                tracing::info!(
                                    running_version = %expected_version,
                                    active_version = %health.version,
                                    target_exe = %target.exe.display(),
                                    "detected rebuilt sidecar binary; self-execing updated sidecar binary"
                                );
                            }
                        }
                        shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle)
                            .await;
                        let err = exec_self_upgrade(&target.exe);
                        tracing::warn!(
                            error = %err,
                            target_exe = %target.exe.display(),
                            "self-exec of upgraded sidecar binary failed"
                        );
                        return Err(CliError::Io(err));
                    }
                    #[cfg(not(unix))]
                    let _ = target;
                }
            } else {
                logged_adopt = false;
                last_adopted_version = None;
                if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                    tracing::info!(
                        ?reason,
                        "parent exited before bootstrap recovery; shutting down adopt sidecar"
                    );
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle)
                        .await;
                    return Ok(());
                }
                adopt_controller
                    .recover_unreachable_guarded(|| {
                        parent_watcher.has_parent_exited_fast().is_some()
                    })
                    .await;
            }

            if let Some(reason) = parent_watcher.has_parent_exited_fast() {
                tracing::info!(
                    ?reason,
                    "parent exited during adopt iteration; shutting down adopt sidecar"
                );
                shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                return Ok(());
            }

            tokio::select! {
                _ = &mut signal_shutdown_fut => {
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                    return Ok(());
                }
                reason = parent_watcher.wait_for_parent_exit() => {
                    tracing::info!(
                        ?reason,
                        "parent process exited; shutting down adopt sidecar"
                    );
                    shutdown_sidecar_ui(sidecar_shutdown_guard.take(), &mut sidecar_ui_handle).await;
                    return Ok(());
                }
                _ = tokio::time::sleep(ADOPT_RUNNING_POLL_INTERVAL) => {}
            }
        }
    }

    let proxy_role = resolve_proxy_role(&options);
    let usage_dir = sqlite_sink.usage_dir().to_path_buf();
    let mcp_bridge_token = companion_core::generate_bearer_token()
        .map_err(|err| CliError::Io(std::io::Error::other(err.to_string())))?;
    let control_token = crate::daemon::generate_control_token()?;
    let watch_registry = Arc::new(WatchRegistry::new());
    let liveness_checker: Arc<dyn ProcessLivenessChecker> = Arc::new(OsProcessLivenessChecker);
    let bridge_started_at_ms = mcp_bridge::current_epoch_ms();
    let sidecar_snapshot_fetcher =
        mcp_bridge::build_sidecar_snapshot_fetcher(runtime_data_dir.clone())?;
    let opencode_go_usage_cache = Arc::new(OpenCodeGoUsageCache::new());
    openrouter_quota::seed_metadata_cache_if_db_exists(
        usage_dir.clone(),
        Arc::clone(&openrouter_metadata_cache),
    )
    .await;
    let openrouter_metadata_loader =
        openrouter_quota::build_mtime_gated_metadata_loader(usage_dir.clone());
    let bind_config = config.clone();
    let (quota_tx, quota_rx) = tokio::sync::mpsc::channel(codex_quota::QUEUE_CAPACITY);
    let mut pending_quota_tx = Some(quota_tx);
    let (openrouter_tx, openrouter_rx) =
        tokio::sync::mpsc::channel(openrouter_quota::QUEUE_CAPACITY);
    let mut pending_openrouter_tx = Some(openrouter_tx);

    // Pre-initialize ProxyState only for `--replace-stale` before SIGTERM so TLS roots and
    // HTTP clients are warm before the old daemon drops its listener (~10-20ms handoff) and
    // stale stats can transfer pre-bind. Otherwise defer ProxyState until after bind succeeds.
    let mut prebuilt_state = if options.replace_stale {
        Some(build_serve_proxy_state(
            config.clone(),
            Arc::clone(&usage_sink),
            usage_dir.clone(),
            config_path.clone(),
            Arc::clone(&auth_store),
            proxy_role,
            Arc::clone(&upstream_catalog),
            pending_quota_tx
                .take()
                .expect("quota_tx must be available for replace_stale prebuild"),
            pending_openrouter_tx
                .take()
                .expect("openrouter_tx must be available for replace_stale prebuild"),
            Arc::clone(&openrouter_metadata_cache),
            Arc::clone(&openrouter_metadata_loader),
            Arc::clone(&local_ollama_catalog),
            Arc::clone(&codex_auth),
            Arc::clone(&wake_detector),
            mcp_bridge_token.clone(),
            Arc::clone(&sidecar_snapshot_fetcher),
            Arc::clone(&opencode_go_usage_cache),
            control_token.expose().to_string(),
            Arc::clone(&watch_registry),
            Arc::clone(&liveness_checker),
            #[cfg(feature = "dev-debug")]
            debug_paths.clone(),
            #[cfg(debug_assertions)]
            health_version_override.clone(),
        )?)
    } else {
        None
    };

    let probe_client = if options.replace_stale {
        Some(LoopbackProxyClient::with_default_timeouts()?)
    } else {
        None
    };
    let initial_watched_identity = match options.watch_pid {
        Some(pid) => {
            tokio::task::spawn_blocking(move || crate::process::snapshot_watched_process(pid))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let listen_addr = companion_proxy::loopback_socket_addr(&bind_config)?;

    // Declare `pid_guard` and `mcp_bridge_guard` BEFORE `port_startup_lock` so reverse drop order
    // releases `proxy.<port>.lock` before their `Drop` guards acquire it on unwind/early return.
    let mut pid_guard: Option<ProxyPidGuard> = None;
    let mut mcp_bridge_guard: Option<mcp_bridge::McpBridgeGuard> = None;
    let port_startup_lock = match acquire_port_startup_lock(
        &runtime_data_dir,
        listen_port,
        listen_addr,
        probe_client.as_ref(),
        &expected_version,
        &mut signal_shutdown_fut,
    )
    .await?
    {
        StartupLockOutcome::Acquired(guard) => guard,
        StartupLockOutcome::ExitClean => return Ok(()),
    };

    let listener = 'bind_block: {
        match companion_proxy::bind_loopback_listener(&bind_config).await {
            Ok(listener) => break 'bind_block listener,
            Err(ProxyError::Bind { addr, source })
                if options.replace_stale && source.kind() == ErrorKind::AddrInUse =>
            {
                let probe = probe_client
                    .as_ref()
                    .expect("replace_stale guarantees LoopbackProxyClient");
                match probe_stale_companion_health(
                    probe,
                    listen_port,
                    &mut signal_shutdown_fut,
                    REPLACE_STALE_HEALTH_RETRY_TIMEOUT,
                    REPLACE_STALE_HEALTH_PER_PROBE_TIMEOUT,
                    REPLACE_STALE_HEALTH_RETRY_INTERVAL,
                )
                .await
                {
                    ReplaceStaleHealthProbe::Companion(health)
                        if health.version == expected_version =>
                    {
                        tracing::info!(
                            addr = %addr,
                            version = %health.version,
                            "matching-version agy-companion proxy already occupies port; exiting cleanly"
                        );
                        return Ok(());
                    }
                    ReplaceStaleHealthProbe::Companion(stale_health) => {
                        let pid_path = runtime_data_dir.join(PROXY_PID_FILENAME);
                        let pid_info = match read_proxy_pid(&pid_path) {
                            Ok(Some(info)) if info.port == listen_port => info,
                            Ok(Some(info)) => {
                                tracing::warn!(
                                    pid = info.pid,
                                    pid_port = info.port,
                                    listen_port,
                                    "refusing --replace-stale signal: proxy.pid port does not match target listen port"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                            Ok(None) => {
                                tracing::warn!(
                                    path = %pid_path.display(),
                                    "refusing --replace-stale signal: proxy.pid is missing"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    path = %pid_path.display(),
                                    "refusing --replace-stale signal: failed to read proxy.pid"
                                );
                                return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                            }
                        };

                        let target_pid = pid_info.pid;
                        let is_verified_companion = match verify_stale_proxy_before_handoff(
                            &pid_info,
                            addr,
                            std::io::Error::new(source.kind(), source.to_string()),
                        )
                        .await
                        {
                            Ok(verified) => verified,
                            Err(err) => return Err(err),
                        };

                        if is_verified_companion {
                            let mut handoff_seeded_stats = false;
                            if let Some(ref tok) = pid_info.control_token
                                && let Ok(handoff) = probe
                                    .prepare_handoff(
                                        listen_port,
                                        tok.expose(),
                                        Some(REPLACE_STALE_PROBE_TIMEOUT),
                                    )
                                    .await
                                && let Some(ref prebuilt) = prebuilt_state
                            {
                                prebuilt
                                    .watch_registry()
                                    .seed_handoff(handoff.entries, handoff.ever_watched);
                                if let Some(ts) = handoff.last_catalog_refresh_at_ms {
                                    prebuilt.stats().record_catalog_refresh(
                                        ts,
                                        handoff.last_catalog_included_proxy_models.unwrap_or(false),
                                    );
                                    handoff_seeded_stats = true;
                                }
                            }

                            if !handoff_seeded_stats
                                && let Ok(stale_stats) = probe
                                    .probe_stats(listen_port, Some(REPLACE_STALE_PROBE_TIMEOUT))
                                    .await
                                && let Some(ts) = stale_stats.cloudcode.last_catalog_refresh_at_ms
                                && let Some(ref prebuilt) = prebuilt_state
                            {
                                prebuilt.stats().record_catalog_refresh(
                                    ts,
                                    stale_stats
                                        .cloudcode
                                        .last_catalog_included_proxy_models
                                        .unwrap_or(false),
                                );
                            }

                            match tokio::task::spawn_blocking(move || {
                                crate::process::signal_verified_companion_graceful_stop(&pid_info)
                            })
                            .await
                            {
                                Ok(Ok(GracefulStopOutcome::Signaled)) => {
                                    tracing::info!(
                                        stale_pid = target_pid,
                                        stale_version = %stale_health.version,
                                        expected_version = %expected_version,
                                        "signaled stale agy-companion proxy for graceful handoff"
                                    );
                                }
                                Ok(Ok(GracefulStopOutcome::AlreadyDead)) => {
                                    tracing::debug!(
                                        stale_pid = target_pid,
                                        "stale agy-companion proxy already exited before signal"
                                    );
                                }
                                Ok(Ok(GracefulStopOutcome::UnrelatedProcess { reason })) => {
                                    tracing::warn!(
                                        pid = target_pid,
                                        reason = %reason,
                                        "refusing --replace-stale signal: PID verification rejected target"
                                    );
                                    return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                                }
                                Ok(Err(err)) => {
                                    tracing::warn!(
                                        error = %err,
                                        pid = target_pid,
                                        "failed to signal stale agy-companion proxy"
                                    );
                                    return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        error = %err,
                                        pid = target_pid,
                                        "blocking graceful stop task panicked"
                                    );
                                    return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                                }
                            }
                        }

                        let deadline = Instant::now() + REPLACE_STALE_BIND_TIMEOUT;
                        loop {
                            match companion_proxy::bind_loopback_listener(&bind_config).await {
                                Ok(listener) => break 'bind_block listener,
                                Err(ProxyError::Bind {
                                    source: retry_source,
                                    ..
                                }) if retry_source.kind() == ErrorKind::AddrInUse => {
                                    if Instant::now() >= deadline {
                                        return Err(CliError::Proxy(ProxyError::Bind {
                                            addr,
                                            source,
                                        }));
                                    }
                                    tokio::select! {
                                        _ = &mut signal_shutdown_fut => {
                                            return Ok(());
                                        }
                                        _ = tokio::time::sleep(REPLACE_STALE_BIND_POLL_INTERVAL) => {}
                                    }
                                }
                                Err(err) => return Err(CliError::Proxy(err)),
                            }
                        }
                    }
                    ReplaceStaleHealthProbe::NotCompanion => {
                        tracing::warn!(
                            addr = %addr,
                            "refusing --replace-stale signal: port occupant did not answer companion /health"
                        );
                        return Err(CliError::Proxy(ProxyError::Bind { addr, source }));
                    }
                    ReplaceStaleHealthProbe::Shutdown => {
                        return Ok(());
                    }
                }
            }
            Err(err) => return Err(CliError::Proxy(err)),
        }
    };

    let bound_addr = listener.local_addr().map_err(ProxyError::Serve)?;
    let state = match prebuilt_state.take() {
        Some(state) => state,
        None => build_serve_proxy_state(
            config,
            usage_sink,
            usage_dir,
            config_path,
            auth_store,
            proxy_role,
            upstream_catalog,
            pending_quota_tx
                .take()
                .expect("quota_tx must be available for post-bind ProxyState"),
            pending_openrouter_tx
                .take()
                .expect("openrouter_tx must be available for post-bind ProxyState"),
            openrouter_metadata_cache,
            openrouter_metadata_loader,
            local_ollama_catalog,
            codex_auth,
            wake_detector,
            mcp_bridge_token.clone(),
            sidecar_snapshot_fetcher,
            opencode_go_usage_cache,
            control_token.expose().to_string(),
            watch_registry,
            liveness_checker,
            #[cfg(feature = "dev-debug")]
            debug_paths,
            #[cfg(debug_assertions)]
            health_version_override,
        )?,
    };
    state.set_bound_port(bound_addr.port());
    if options.watch_pid.is_some() {
        if let Some(id) = initial_watched_identity {
            state.watch_registry().seed([WatchEntry {
                pid: id.pid,
                start_token: id.start_token,
                kind: WatchClientKind::Desktop,
                registered_at_ms: companion_proxy::watch::now_unix_ms(),
            }]);
        } else {
            state
                .watch_registry()
                .seed_handoff(std::iter::empty(), true);
        }
    }
    let log_writer = RotatingFileWriter::open(
        runtime_data_dir.join(PROXY_LOG_FILENAME),
        MAX_PROXY_LOG_BYTES,
    )?;
    let _log_guard = options
        .log_target
        .as_ref()
        .map(|target| target.attach(log_writer));
    pid_guard.replace(write_proxy_pid(
        &runtime_data_dir.join(PROXY_PID_FILENAME),
        &ProxyPidInfo::for_current_process_with_version(
            bound_addr.port(),
            expected_version.clone(),
        )
        .with_control_token(control_token),
    )?);
    mcp_bridge_guard.replace(mcp_bridge::write_mcp_bridge(
        &runtime_data_dir.join(mcp_bridge::MCP_BRIDGE_FILENAME),
        &mcp_bridge::McpBridgeInfo {
            schema_version: 1,
            pid: std::process::id(),
            port: bound_addr.port(),
            token: mcp_bridge_token,
            version: expected_version.clone(),
            started_at_ms: bridge_started_at_ms,
            role: proxy_role.to_string(),
        },
    )?);

    tracing::info!(
        addr = %bound_addr,
        version = %expected_version,
        role = proxy_role,
        watch_pid = ?options.watch_pid,
        "agy-companion proxy listening"
    );

    let idle_timeout = options
        .idle_shutdown_secs
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs);

    let idle_state = state.clone();
    let watch_state = state.clone();
    let graceful_shutdown = async move {
        let idle_fut = async move {
            match idle_timeout {
                None => std::future::pending::<()>().await,
                Some(timeout) => {
                    let poll_interval =
                        (timeout / 40).clamp(Duration::from_millis(25), Duration::from_secs(1));
                    loop {
                        if idle_state.in_flight_requests() == 0
                            && idle_state.idle_duration() >= timeout
                        {
                            tracing::info!(
                                idle_secs = timeout.as_secs(),
                                "proxy idle timeout reached with zero in-flight requests; shutting down"
                            );
                            return;
                        }
                        tokio::time::sleep(poll_interval).await;
                    }
                }
            }
        };

        let watch_fut = async move {
            if !watch_state.watch_shutdown_enabled() {
                std::future::pending::<()>().await;
                return;
            }
            loop {
                if watch_state.watch_registry().try_begin_shutdown(true) {
                    break;
                }
                tokio::time::sleep(WATCH_PID_POLL_INTERVAL).await;
                if let Some(checker) = watch_state.liveness_checker().cloned() {
                    let registry = Arc::clone(watch_state.watch_registry());
                    let _ = tokio::task::spawn_blocking(move || {
                        registry.prune_dead(checker.as_ref());
                    })
                    .await;
                }
            }
            while watch_state.in_flight_requests() > 0 {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            tracing::info!(
                "all watched clients exited and in-flight requests drained; shutting down proxy"
            );
        };

        tokio::select! {
            _ = signal_shutdown_fut => {}
            _ = idle_fut => {}
            _ = watch_fut => {}
        }
    };

    // Reserve cache ordering while we own the listener, before any responses can arrive.
    let quota_writer =
        codex_quota::start_writer(sqlite_sink.usage_dir().to_path_buf(), quota_rx).await;
    let mut openrouter_writer =
        openrouter_quota::start_writer(sqlite_sink.usage_dir().to_path_buf(), openrouter_rx);
    if ls_collector.is_none() {
        proxy_backfill_handle = spawn_proxy_summaries_backfill_task(
            Arc::clone(&sqlite_sink),
            companion_core::default_agy_summaries_dbs(),
            PROXY_SUMMARIES_BACKFILL_INTERVAL,
            sidecar_shutdown_rx.clone(),
        );
    }
    #[cfg(feature = "dev-debug")]
    state.start_debug_background_tasks();
    #[cfg(feature = "dev-debug")]
    let debug_state = state.clone();
    drop(port_startup_lock);
    let proxy_result = companion_proxy::serve_on_listener(listener, state, graceful_shutdown).await;
    drop(mcp_bridge_guard);
    drop(pid_guard);
    drop(sidecar_shutdown_guard.take());
    if let Some(mut handle) = proxy_backfill_handle.take()
        && tokio::time::timeout(Duration::from_secs(2), &mut handle)
            .await
            .is_err()
    {
        handle.abort();
    }
    #[cfg(feature = "dev-debug")]
    debug_state.shutdown_debug(Duration::from_secs(2)).await;
    if let Some(mut writer) = quota_writer
        && tokio::time::timeout(codex_quota::DRAIN_TIMEOUT, &mut writer)
            .await
            .is_err()
    {
        writer.abort();
    }
    if tokio::time::timeout(openrouter_quota::DRAIN_TIMEOUT, &mut openrouter_writer)
        .await
        .is_err()
    {
        openrouter_writer.abort();
    }
    proxy_result?;
    shutdown_sidecar_ui(None, &mut sidecar_ui_handle).await;

    Ok(())
}
