#[cfg(feature = "sqlite")]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(feature = "sqlite")]
use companion_core::codex_quota::CodexQuotaStore;
#[cfg(feature = "sqlite")]
use companion_core::fs_safe::FileStamp;
use companion_core::integration::{IntegrationOptions, IntegrationStatus};
#[cfg(feature = "sqlite")]
use companion_core::ollama_quota::OllamaQuotaStore;
#[cfg(feature = "sqlite")]
use companion_core::openrouter_quota::OpenRouterQuotaStore;
use companion_core::protocol::PROTOCOL_VERSION;
use companion_core::{
    AuthStore, CloudCodeStatus, CodexCredentials, CodexRateLimitsSnapshot, Config, CoreError,
    CustomEndpointsCredentials, FileAuthStore, GeminiCredentials, HostPlatform,
    OllamaBalanceSnapshot, OllamaCredentials, OpenRouterCredentials, ProxyHealthSummary,
    SecretString, StatsSnapshot, curated_codex_model_presets, curated_model_presets,
    curated_ollama_model_presets,
};
#[cfg(feature = "sqlite")]
use companion_core::{
    CODEX_AUTH_FILENAME, CodexSignInBinding, OpenRouterKeyStatusRecord, inspect_auth_file_stamp,
};
#[cfg(feature = "sqlite")]
use companion_providers::CodexProvider;
use companion_providers::{
    CodexAuthManager, DEFAULT_PROBE_TIMEOUT, DeepSeekBalanceSnapshot, LocalOllamaCatalogCache,
    LoopbackProxyClient, OpenCodeGoUsageCache, OpenRouterCatalogCache, evaluate_health,
};

use crate::swr_quota::SwrQuotaSlot;
#[cfg(feature = "sqlite")]
use crate::swr_quota::{SwrQuotaL2Record, compute_binding_fingerprint, normalize_binding_base_url};
use crate::types::{
    AccountPlanStatus, HostSurface, OllamaBalanceStatus, OpenRouterKeyStatusSnapshot,
    SettingsSnapshot, UiError, UiServerOptions, builtin_custom_endpoint_preset_dtos,
};
use crate::ui_resource::{EMBEDDED_UI_HTML, load_ui_html_override, resolve_ui_html_override_path};

pub const DEFAULT_PROBE_TIMEOUT_SECS: u64 = DEFAULT_PROBE_TIMEOUT.as_secs();
pub const AGY_SUMMARIES_CACHE_TTL: Duration = Duration::from_secs(60);

pub(crate) struct LoadedCodexAuth {
    credentials: Option<CodexCredentials>,
    #[cfg(feature = "sqlite")]
    stamp: Option<FileStamp>,
}

impl LoadedCodexAuth {
    pub(crate) fn load(store: &dyn AuthStore) -> Result<Self, CoreError> {
        #[cfg(feature = "sqlite")]
        let stamp = codex_auth_stamp(store);
        Ok(Self {
            credentials: store.load_codex()?,
            #[cfg(feature = "sqlite")]
            stamp,
        })
    }
}

#[cfg(feature = "sqlite")]
fn codex_auth_stamp(store: &dyn AuthStore) -> Option<FileStamp> {
    store
        .auth_dir()
        .map(|dir| inspect_auth_file_stamp(dir, CODEX_AUTH_FILENAME))
}

pub(crate) struct LoadedConfigAndAuth {
    pub(crate) cfg: Config,
    pub(crate) gemini_creds: Option<GeminiCredentials>,
    pub(crate) codex_auth: LoadedCodexAuth,
    pub(crate) ollama_creds: Option<OllamaCredentials>,
    pub(crate) openrouter_creds: Option<OpenRouterCredentials>,
    pub(crate) custom_endpoints_creds: Option<CustomEndpointsCredentials>,
}

pub(crate) struct OpenRouterCatalogSlot {
    pub(crate) base_url: String,
    pub(crate) api_key: Option<SecretString>,
    pub(crate) cache: OpenRouterCatalogCache,
    pub(crate) fetched_at_ms: Option<u64>,
}

impl OpenRouterCatalogSlot {
    pub(crate) fn is_fresh_at(&self, now_ms: u64, ttl: Duration) -> bool {
        let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        self.fetched_at_ms
            .is_some_and(|at_ms| now_ms >= at_ms && (now_ms - at_ms) < ttl_ms)
    }
}

#[cfg(feature = "sqlite")]
#[derive(Default)]
pub(crate) struct LastKnownCodexQuota {
    pub(crate) binding: Option<CodexSignInBinding>,
    pub(crate) limits: Option<CodexRateLimitsSnapshot>,
    pub(crate) last_logged_error_kind: Option<&'static str>,
}

#[cfg(feature = "sqlite")]
pub(crate) struct CachedAgySummaries {
    pub(crate) fetched_at: Duration,
    pub(crate) by_conv: HashMap<String, String>,
}

#[derive(Clone)]
pub struct CompanionUiServer {
    pub(crate) config_path: PathBuf,
    pub(crate) auth_store: Arc<dyn AuthStore>,
    pub(crate) codex_auth: Arc<CodexAuthManager>,
    pub(crate) proxy_client: LoopbackProxyClient,
    pub(crate) config_write_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) integration_write_lock: Arc<tokio::sync::Mutex<()>>,
    #[cfg(feature = "dev-debug")]
    pub(crate) debug_config_write_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) latched_hybrid_active: Arc<AtomicBool>,
    pub(crate) openrouter_catalog: Arc<Mutex<Option<OpenRouterCatalogSlot>>>,
    pub(crate) openrouter_key_error_streak: Arc<AtomicU32>,
    #[cfg(feature = "sqlite")]
    pub(crate) openrouter_key_status: Arc<SwrQuotaSlot<OpenRouterKeyStatusRecord>>,
    #[cfg(feature = "sqlite")]
    pub(crate) codex_quota_fallback: Arc<Mutex<LastKnownCodexQuota>>,
    #[cfg(feature = "sqlite")]
    pub(crate) ollama_balance: Arc<SwrQuotaSlot<OllamaBalanceSnapshot>>,
    pub(crate) deepseek_balance: Arc<SwrQuotaSlot<DeepSeekBalanceSnapshot>>,
    pub(crate) local_ollama_catalog: Arc<LocalOllamaCatalogCache>,
    pub(crate) opencode_go_usage_cache: Arc<OpenCodeGoUsageCache>,
    #[cfg(feature = "sqlite")]
    pub(crate) agy_summaries_cache: Arc<Mutex<Option<CachedAgySummaries>>>,
    #[cfg(feature = "sqlite")]
    pub(crate) agy_summaries_clock: Arc<dyn companion_core::Clock>,
    pub(crate) options: UiServerOptions,
}

impl CompanionUiServer {
    #[cfg(not(test))]
    pub fn new(config_path: PathBuf) -> Result<Self, UiError> {
        Self::with_options(config_path, UiServerOptions::default())
    }

    #[cfg(not(test))]
    pub fn with_options(config_path: PathBuf, options: UiServerOptions) -> Result<Self, UiError> {
        Self::from_options_inner(config_path, options)
    }

    #[cfg(test)]
    pub(crate) fn with_isolated_options(
        _proof: crate::tests::IsolatedUiOptionsProof,
        config_path: PathBuf,
        options: UiServerOptions,
    ) -> Result<Self, UiError> {
        Self::from_options_inner(config_path, options)
    }

    fn from_options_inner(config_path: PathBuf, options: UiServerOptions) -> Result<Self, UiError> {
        let auth_store: Arc<dyn AuthStore> = match options.auth_store_override.clone() {
            Some(store) => store,
            None => Arc::new(
                FileAuthStore::for_config_path(&config_path)
                    .map_err(|err| UiError::Initialize(err.to_string()))?,
            ),
        };
        let codex_auth: Arc<CodexAuthManager> = match options.codex_auth_override.clone() {
            Some(manager) => manager,
            None => Arc::new(
                CodexAuthManager::new(Arc::clone(&auth_store))
                    .map_err(|err| UiError::Initialize(err.to_string()))?,
            ),
        };
        let proxy_client = LoopbackProxyClient::new(options.probe_timeout, options.probe_timeout)
            .map_err(|err| UiError::HttpClient(err.to_string()))?;

        let local_ollama_catalog = options
            .local_ollama_catalog
            .clone()
            .unwrap_or_else(|| Arc::new(LocalOllamaCatalogCache::default()));

        #[cfg(all(feature = "sqlite", test))]
        let agy_summaries_clock: Arc<dyn companion_core::Clock> = options
            .agy_summaries_clock_override
            .clone()
            .unwrap_or_else(|| Arc::new(companion_core::SystemClock::new()));
        #[cfg(all(feature = "sqlite", not(test)))]
        let agy_summaries_clock: Arc<dyn companion_core::Clock> =
            Arc::new(companion_core::SystemClock::new());

        Ok(Self {
            config_path,
            auth_store,
            codex_auth,
            proxy_client,
            config_write_lock: Arc::new(tokio::sync::Mutex::new(())),
            integration_write_lock: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(feature = "dev-debug")]
            debug_config_write_lock: Arc::new(tokio::sync::Mutex::new(())),
            latched_hybrid_active: Arc::new(AtomicBool::new(false)),
            openrouter_catalog: Arc::new(Mutex::new(None)),
            openrouter_key_error_streak: Arc::new(AtomicU32::new(0)),
            #[cfg(feature = "sqlite")]
            openrouter_key_status: Arc::new(SwrQuotaSlot::new()),
            #[cfg(feature = "sqlite")]
            codex_quota_fallback: Arc::new(Mutex::new(LastKnownCodexQuota::default())),
            #[cfg(feature = "sqlite")]
            ollama_balance: Arc::new(SwrQuotaSlot::new()),
            deepseek_balance: Arc::new(SwrQuotaSlot::new()),
            local_ollama_catalog,
            opencode_go_usage_cache: Arc::new(OpenCodeGoUsageCache::new()),
            #[cfg(feature = "sqlite")]
            agy_summaries_cache: Arc::new(Mutex::new(None)),
            #[cfg(feature = "sqlite")]
            agy_summaries_clock,
            options,
        })
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn opencode_go_usage_cache(&self) -> &Arc<OpenCodeGoUsageCache> {
        &self.opencode_go_usage_cache
    }

    pub async fn load_ui_html(&self) -> Result<String, String> {
        let override_path = resolve_ui_html_override_path(&self.options.ui_html_source);
        match override_path {
            Some(path) => load_ui_html_override(path).await,
            None => Ok(EMBEDDED_UI_HTML.to_string()),
        }
    }

    pub(crate) async fn load_config_blocking(&self) -> Result<Config, String> {
        let config_path = self.config_path.clone();
        tokio::task::spawn_blocking(move || Config::load_or_default(&config_path))
            .await
            .map_err(|err| format!("config load task failed: {err}"))?
            .map_err(|err| err.to_string())
    }

    pub(crate) async fn load_config_and_auth_blocking(
        &self,
    ) -> Result<LoadedConfigAndAuth, String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path)?;
            let gemini_creds = auth_store.load_gemini()?;
            let codex_auth = LoadedCodexAuth::load(auth_store.as_ref())?;
            let ollama_creds = auth_store.load_ollama()?;
            let openrouter_creds = auth_store.load_openrouter()?;
            let custom_endpoints_creds = auth_store.load_custom_endpoints_credentials()?;
            Ok::<_, CoreError>(LoadedConfigAndAuth {
                cfg,
                gemini_creds,
                codex_auth,
                ollama_creds,
                openrouter_creds,
                custom_endpoints_creds,
            })
        })
        .await
        .map_err(|err| format!("config/auth load task failed: {err}"))?
        .map_err(|err| err.to_string())
    }

    pub(crate) async fn load_openrouter_config_and_auth_blocking(
        &self,
    ) -> Result<(Config, Option<OpenRouterCredentials>), String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path)?;
            let openrouter_creds = auth_store.load_openrouter()?;
            Ok::<_, CoreError>((cfg, openrouter_creds))
        })
        .await
        .map_err(|err| format!("openrouter config/auth load task failed: {err}"))?
        .map_err(|err| err.to_string())
    }

    async fn probe_proxy(
        &self,
        listen_port: u16,
        binary_version: &str,
        conversation_id: Option<&str>,
    ) -> (ProxyHealthSummary, bool, Option<StatsSnapshot>) {
        match self.proxy_client.probe_health(listen_port, None).await {
            Ok(raw) => {
                let eval = evaluate_health(&raw, binary_version, PROTOCOL_VERSION);
                let mut proxy = ProxyHealthSummary::from_health(&raw);
                if !eval.status_ok {
                    proxy.error = Some(eval.health_message);
                } else if eval.protocol_skew {
                    proxy.error = Some(eval.version_message);
                }
                let stats = if eval.status_ok {
                    let scope = conversation_id.is_none().then_some("active");
                    self.proxy_client
                        .probe_stats_with_scope(listen_port, conversation_id, scope, None)
                        .await
                        .ok()
                } else {
                    None
                };
                (proxy, eval.version_skew || eval.protocol_skew, stats)
            }
            Err(err) => (
                ProxyHealthSummary::unreachable(err.to_string()),
                false,
                None,
            ),
        }
    }

    pub(crate) fn integration_options(&self) -> IntegrationOptions {
        if let Some(ref override_opts) = self.options.integration_options_override {
            return override_opts.clone();
        }
        // Keep data_dir = None so env.sh always resolves to default_data_dir()
        // (${XDG_DATA_HOME:-~/.local/share}/agy-companion/env.sh).
        IntegrationOptions {
            shell: None,
            rc_file: None,
            binary_path: None,
            data_dir: None,
            follow_rc_symlink: false,
        }
    }

    pub(crate) fn resolved_hybrid_active(&self) -> bool {
        self.options
            .hybrid_active_override
            .unwrap_or_else(companion_core::integration::detect_hybrid_active)
    }

    pub async fn ls_refresh_readiness(&self) -> (HostPlatform, bool, bool) {
        let port = match self.load_config_blocking().await {
            Ok(cfg) => cfg.proxy.port.get(),
            Err(_) => {
                let hybrid_active = self.resolved_hybrid_active()
                    || (self.options.hybrid_active_override.is_none()
                        && self.latched_hybrid_active.load(Ordering::Relaxed));
                return (HostPlatform::current(), false, hybrid_active);
            }
        };
        let proxy_reachable = self.proxy_client.probe_health(port, None).await.is_ok();
        let mut hybrid_active = self.resolved_hybrid_active()
            || (self.options.hybrid_active_override.is_none()
                && self.latched_hybrid_active.load(Ordering::Relaxed));

        if !hybrid_active && self.options.hybrid_active_override.is_none() {
            let opts = self.integration_options();
            let hybrid_override = self.options.hybrid_active_override;
            if let Ok(Ok(status)) = tokio::task::spawn_blocking(move || {
                companion_core::integration::status_with_hybrid_active(&opts, hybrid_override)
            })
            .await
                && status.hybrid_active
            {
                hybrid_active = true;
                self.latched_hybrid_active.store(true, Ordering::Relaxed);
            }
        }

        if proxy_reachable
            && !hybrid_active
            && let Ok(stats) = self.proxy_client.probe_stats(port, None).await
            && stats.cloudcode.last_catalog_refresh_at_ms.is_some()
        {
            hybrid_active = true;
            if self.options.hybrid_active_override.is_none() {
                self.latched_hybrid_active.store(true, Ordering::Relaxed);
            }
        }

        (HostPlatform::current(), proxy_reachable, hybrid_active)
    }

    #[cfg(feature = "sqlite")]
    fn trusts_codex_quota_backend(&self, base_url: &str) -> bool {
        #[cfg(test)]
        if self.options.trust_loopback_codex_quota_fixture
            && base_url
                .trim_end_matches('/')
                .strip_prefix("http://127.0.0.1:")
                .or_else(|| {
                    base_url
                        .trim_end_matches('/')
                        .strip_prefix("http://localhost:")
                })
                .is_some_and(|rest| !rest.is_empty())
        {
            return true;
        }
        CodexProvider::uses_default_backend(base_url)
    }

    #[cfg(feature = "sqlite")]
    fn clear_codex_quota_fallback(&self) {
        let mut guard = self
            .codex_quota_fallback
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = LastKnownCodexQuota::default();
    }

    #[cfg(feature = "sqlite")]
    async fn read_codex_usage_limits(
        &self,
        cfg: &Config,
        auth: Option<&LoadedCodexAuth>,
    ) -> Option<CodexRateLimitsSnapshot> {
        if !self.trusts_codex_quota_backend(&cfg.providers.codex.base_url) {
            self.clear_codex_quota_fallback();
            return None;
        }
        let Some(auth) = auth else {
            self.clear_codex_quota_fallback();
            return None;
        };
        let Some(creds) = auth.credentials.as_ref() else {
            self.clear_codex_quota_fallback();
            return None;
        };
        let Some(binding) = creds.quota_binding else {
            self.clear_codex_quota_fallback();
            return None;
        };
        if creds.validate().is_err() {
            self.clear_codex_quota_fallback();
            return None;
        }
        let cfg = cfg.clone();
        let stamp = auth.stamp.clone();
        let store = Arc::clone(&self.auth_store);
        let read_res = tokio::task::spawn_blocking(
            move || -> Result<(bool, Option<CodexRateLimitsSnapshot>), CoreError> {
                let cache = CodexQuotaStore::new(cfg.effective_usage_dir()?)?;
                let limits = cache.read(binding)?;
                // The proxy probe and cache read can overlap a credential replacement in another process.
                // Do not serve limits for the previously loaded sign-in after the auth file changes.
                let stamp_ok = codex_auth_stamp(store.as_ref()) == stamp;
                Ok((stamp_ok, limits))
            },
        )
        .await;

        match read_res {
            Ok(Ok((false, _))) => {
                self.clear_codex_quota_fallback();
                None
            }
            Ok(Ok((true, Some(limits)))) => {
                let mut guard = self
                    .codex_quota_fallback
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.binding = Some(binding);
                guard.limits = Some(limits.clone());
                guard.last_logged_error_kind = None;
                Some(limits)
            }
            // Never mask Ok(None): clear cached fallback limits cleanly.
            Ok(Ok((true, None))) => {
                let mut guard = self
                    .codex_quota_fallback
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.binding = Some(binding);
                guard.limits = None;
                guard.last_logged_error_kind = None;
                None
            }
            Ok(Err(err)) => {
                let error_kind = crate::tools::classify_core_error_kind(&err);
                let (cached, is_transition) = {
                    let mut guard = self
                        .codex_quota_fallback
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let is_transition = guard.last_logged_error_kind != Some(error_kind);
                    guard.last_logged_error_kind = Some(error_kind);
                    let cached = (guard.binding == Some(binding))
                        .then(|| guard.limits.clone())
                        .flatten();
                    (cached, is_transition)
                };
                if is_transition {
                    tracing::warn!(
                        provider = "codex",
                        error_kind,
                        "failed to read codex-quota.db; using last-known L1 fallback if available"
                    );
                } else {
                    tracing::debug!(
                        provider = "codex",
                        error_kind,
                        "failed to read codex-quota.db; using last-known L1 fallback if available"
                    );
                }
                cached
            }
            Err(_) => {
                let error_kind = "task_join_error";
                let (cached, is_transition) = {
                    let mut guard = self
                        .codex_quota_fallback
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let is_transition = guard.last_logged_error_kind != Some(error_kind);
                    guard.last_logged_error_kind = Some(error_kind);
                    let cached = (guard.binding == Some(binding))
                        .then(|| guard.limits.clone())
                        .flatten();
                    (cached, is_transition)
                };
                if is_transition {
                    tracing::warn!(
                        provider = "codex",
                        error_kind,
                        "codex quota read task failed"
                    );
                }
                cached
            }
        }
    }

    #[cfg(feature = "sqlite")]
    async fn read_ollama_balance(
        &self,
        cfg: &Config,
        ollama_creds: Option<&OllamaCredentials>,
    ) -> Option<OllamaBalanceStatus> {
        let Some(creds) = ollama_creds else {
            self.ollama_balance.invalidate_and_clear();
            return None;
        };
        if creds.validate().is_err() {
            self.ollama_balance.invalidate_and_clear();
            return None;
        }
        let expected_key = creds.api_key.expose().to_string();
        let base_url = cfg.providers.ollama.base_url.clone();
        let fingerprint =
            compute_binding_fingerprint(&expected_key, normalize_binding_base_url(&base_url));
        let (binding_changed, needs_l2_hydration) = self.ollama_balance.ensure_binding(fingerprint);

        if binding_changed {
            let cfg_for_clear = cfg.clone();
            let clear_res = tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                let usage_dir = cfg_for_clear.effective_usage_dir()?;
                OllamaQuotaStore::new(usage_dir)?.clear()
            })
            .await;
            match clear_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    self.ollama_balance.log_error_transition(
                        "ollama",
                        crate::tools::classify_core_error_kind(&err),
                    );
                }
                Err(_) => {
                    self.ollama_balance
                        .log_error_transition("ollama", "task_join_error");
                }
            }
        }

        if needs_l2_hydration {
            let cfg_for_read = cfg.clone();
            let store = Arc::clone(&self.auth_store);
            let expected_key_for_read = expected_key.clone();
            let read_res = tokio::task::spawn_blocking(
                move || -> Result<Option<SwrQuotaL2Record<OllamaBalanceSnapshot>>, CoreError> {
                    let current = store.load_ollama()?;
                    if current.as_ref().map(|c| c.api_key.expose())
                        != Some(expected_key_for_read.as_str())
                    {
                        return Ok(None);
                    }
                    let usage_dir = cfg_for_read.effective_usage_dir()?;
                    let cache = OllamaQuotaStore::new(usage_dir)?;
                    let Some(record) = cache.read()? else {
                        return Ok(None);
                    };
                    let after = store.load_ollama()?;
                    if after.as_ref().map(|c| c.api_key.expose())
                        != Some(expected_key_for_read.as_str())
                    {
                        return Ok(None);
                    }
                    Ok(Some(SwrQuotaL2Record {
                        value: record.snapshot,
                        fetched_at_ms: record.fetched_at_ms,
                        next_allowed_poll_at_ms: record.next_allowed_poll_at_ms,
                        last_error: record.last_error,
                        last_attempt_at_ms: record.last_attempt_at_ms,
                    }))
                },
            )
            .await;
            match read_res {
                Ok(Ok(record)) => {
                    self.ollama_balance.hydrate_from_l2(fingerprint, record);
                }
                Ok(Err(err)) => {
                    self.ollama_balance.log_error_transition(
                        "ollama",
                        crate::tools::classify_core_error_kind(&err),
                    );
                }
                Err(_) => {
                    self.ollama_balance
                        .log_error_transition("ollama", "task_join_error");
                }
            }
        }

        let snap = self.ollama_balance.snapshot(fingerprint)?;
        if snap.value.is_none()
            && !snap.refreshing
            && snap.last_error.is_none()
            && snap.next_allowed_poll_at_ms == 0
        {
            return None;
        }
        Some(OllamaBalanceStatus {
            snapshot: snap.value,
            fetched_at_ms: snap.fetched_at_ms,
            next_allowed_poll_at_ms: snap.next_allowed_poll_at_ms,
            last_error: snap.last_error,
            last_attempt_at_ms: snap.last_attempt_at_ms,
            refreshing: snap.refreshing,
        })
    }

    #[cfg(feature = "sqlite")]
    pub(crate) async fn load_openrouter_key_status_slot(
        &self,
        cfg: &Config,
        creds: &OpenRouterCredentials,
    ) -> Option<crate::swr_quota::SwrQuotaSnapshot<OpenRouterKeyStatusRecord>> {
        let expected_key = creds.api_key.expose().to_string();
        let base_url = cfg.providers.openrouter.base_url.clone();
        let fingerprint =
            compute_binding_fingerprint(&expected_key, normalize_binding_base_url(&base_url));
        let (binding_changed, needs_l2_hydration) =
            self.openrouter_key_status.ensure_binding(fingerprint);

        if binding_changed {
            let cfg_for_clear = cfg.clone();
            let clear_res = tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                let usage_dir = cfg_for_clear.effective_usage_dir()?;
                OpenRouterQuotaStore::new(usage_dir)?.clear_key_status()
            })
            .await;
            match clear_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    self.openrouter_key_status.log_error_transition(
                        "openrouter",
                        crate::tools::classify_core_error_kind(&err),
                    );
                }
                Err(_) => {
                    self.openrouter_key_status
                        .log_error_transition("openrouter", "task_join_error");
                }
            }
        }

        if needs_l2_hydration {
            let cfg_for_read = cfg.clone();
            let store = Arc::clone(&self.auth_store);
            let expected_key_for_read = expected_key.clone();
            let read_res = tokio::task::spawn_blocking(
                move || -> Result<Option<SwrQuotaL2Record<OpenRouterKeyStatusRecord>>, CoreError> {
                    let current = store.load_openrouter()?;
                    if current.as_ref().map(|c| c.api_key.expose())
                        != Some(expected_key_for_read.as_str())
                    {
                        return Ok(None);
                    }
                    let usage_dir = cfg_for_read.effective_usage_dir()?;
                    let cache = OpenRouterQuotaStore::new(usage_dir)?;
                    let Some(record) = cache.load_key_status()? else {
                        return Ok(None);
                    };
                    let after = store.load_openrouter()?;
                    if after.as_ref().map(|c| c.api_key.expose())
                        != Some(expected_key_for_read.as_str())
                    {
                        return Ok(None);
                    }
                    let has_snapshot = record.fetched_at_ms > 0;
                    Ok(Some(SwrQuotaL2Record {
                        fetched_at_ms: has_snapshot.then_some(record.fetched_at_ms),
                        next_allowed_poll_at_ms: record.next_allowed_poll_at_ms,
                        last_error: record.last_error.clone(),
                        last_attempt_at_ms: has_snapshot.then_some(record.fetched_at_ms),
                        value: has_snapshot.then_some(record),
                    }))
                },
            )
            .await;
            match read_res {
                Ok(Ok(record)) => {
                    self.openrouter_key_status
                        .hydrate_from_l2(fingerprint, record);
                }
                Ok(Err(err)) => {
                    self.openrouter_key_status.log_error_transition(
                        "openrouter",
                        crate::tools::classify_core_error_kind(&err),
                    );
                }
                Err(_) => {
                    self.openrouter_key_status
                        .log_error_transition("openrouter", "task_join_error");
                }
            }
        }

        self.openrouter_key_status.snapshot(fingerprint)
    }

    #[cfg(feature = "sqlite")]
    async fn read_openrouter_key_status(
        &self,
        cfg: &Config,
        openrouter_creds: Option<&OpenRouterCredentials>,
    ) -> Option<OpenRouterKeyStatusSnapshot> {
        let Some(creds) = openrouter_creds else {
            self.openrouter_key_status.invalidate_and_clear();
            return None;
        };
        if creds.validate().is_err() {
            self.openrouter_key_status.invalidate_and_clear();
            return None;
        }
        let snap = self.load_openrouter_key_status_slot(cfg, creds).await?;
        let record = snap.value?;
        if record.fetched_at_ms == 0 {
            return None;
        }
        let mut out = OpenRouterKeyStatusSnapshot::from(record);
        out.next_allowed_poll_at_ms = snap.next_allowed_poll_at_ms;
        out.last_error = snap.last_error;
        Some(out)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn build_snapshot_with_session(
        &self,
        cfg: &Config,
        gemini_creds: Option<&GeminiCredentials>,
        codex_auth: Option<&LoadedCodexAuth>,
        ollama_creds: Option<&OllamaCredentials>,
        openrouter_creds: Option<&OpenRouterCredentials>,
        integration_override: Option<IntegrationStatus>,
        conversation_id: Option<&str>,
    ) -> SettingsSnapshot {
        self.build_snapshot_with_session_full(
            cfg,
            gemini_creds,
            codex_auth,
            ollama_creds,
            openrouter_creds,
            None,
            integration_override,
            conversation_id,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn build_snapshot_with_session_full(
        &self,
        cfg: &Config,
        gemini_creds: Option<&GeminiCredentials>,
        codex_auth: Option<&LoadedCodexAuth>,
        ollama_creds: Option<&OllamaCredentials>,
        openrouter_creds: Option<&OpenRouterCredentials>,
        custom_endpoints_creds: Option<&CustomEndpointsCredentials>,
        integration_override: Option<IntegrationStatus>,
        conversation_id: Option<&str>,
    ) -> SettingsSnapshot {
        let binary_version = env!("CARGO_PKG_VERSION").to_string();
        let probe_fut = self.probe_proxy(cfg.proxy.port.get(), &binary_version, conversation_id);
        let integration_fut = async {
            match integration_override {
                Some(status) => status,
                None => {
                    let opts = self.integration_options();
                    let hybrid_override = self.options.hybrid_active_override;
                    match tokio::task::spawn_blocking(move || {
                        companion_core::integration::status_with_hybrid_active(
                            &opts,
                            hybrid_override,
                        )
                    })
                    .await
                    {
                        Ok(Ok(status)) => status,
                        Ok(Err(err)) => IntegrationStatus::error_fallback(
                            self.resolved_hybrid_active(),
                            err.to_string(),
                        ),
                        Err(err) => IntegrationStatus::error_fallback(
                            self.resolved_hybrid_active(),
                            format!("launcher integration check failed: {err}"),
                        ),
                    }
                }
            }
        };

        let ((proxy, version_skew, stats), mut launcher_integration) =
            tokio::join!(probe_fut, integration_fut);

        let cloudcode = CloudCodeStatus::from_config_and_stats(
            &cfg.cloudcode.upstream,
            stats.as_ref().map(|s| &s.cloudcode),
        );
        let account_plan = AccountPlanStatus::from_config_and_stats(
            &cfg.cloudcode.upstream,
            stats.as_ref().map(|s| &s.cloudcode),
        );
        let proxy_rss_bytes = stats.as_ref().and_then(|s| s.proxy_rss_bytes);
        let last_catalog_refresh_at_ms = stats
            .as_ref()
            .and_then(|s| s.cloudcode.last_catalog_refresh_at_ms);

        // Sidecar launcher scripts scrub CLOUD_CODE_URL to prevent self-looping, so a recorded
        // fetchAvailableModels refresh on our local proxy is authoritative proof of live Hybrid Mode.
        if last_catalog_refresh_at_ms.is_some() {
            launcher_integration.mark_hybrid_active();
        }

        // In production (`hybrid_active_override.is_none()`), latch hybrid_active for the lifetime
        // of the sidecar process so a proxy restart (which resets in-memory `last_catalog_refresh_at_ms`)
        // never regresses the UI back to "Restart required". Tests using `hybrid_active_override`
        // bypass the latch to stay deterministic across snapshots.
        if self.options.hybrid_active_override.is_none() {
            if launcher_integration.hybrid_active {
                self.latched_hybrid_active.store(true, Ordering::Relaxed);
            } else if self.latched_hybrid_active.load(Ordering::Relaxed) {
                launcher_integration.mark_hybrid_active();
            }
        }

        let update = self
            .options
            .update_status_provider
            .as_ref()
            .and_then(|provider| provider(cfg));

        let codex_login_pending = self.codex_auth.is_login_pending().await;
        #[cfg(feature = "sqlite")]
        let (codex_usage_limits, codex_login_pending) = if codex_login_pending {
            (None, true)
        } else {
            let limits = self.read_codex_usage_limits(cfg, codex_auth).await;
            let pending = limits.is_some() && self.codex_auth.is_login_pending().await;
            (limits.filter(|_| !pending), pending)
        };
        #[cfg(not(feature = "sqlite"))]
        let codex_usage_limits: Option<CodexRateLimitsSnapshot> = None;
        #[cfg(feature = "sqlite")]
        let ollama_balance = self.read_ollama_balance(cfg, ollama_creds).await;
        #[cfg(not(feature = "sqlite"))]
        let ollama_balance: Option<OllamaBalanceStatus> = None;
        #[cfg(feature = "sqlite")]
        let openrouter_key_status = self.read_openrouter_key_status(cfg, openrouter_creds).await;
        #[cfg(not(feature = "sqlite"))]
        let openrouter_key_status: Option<OpenRouterKeyStatusSnapshot> = None;
        let codex_creds = codex_auth.and_then(|auth| auth.credentials.as_ref());
        let ocgo_snap = self.opencode_go_usage_cache.snapshot();
        let opencode_go_usage =
            (ocgo_snap.usage.is_some() || ocgo_snap.last_failed).then_some(ocgo_snap);
        let deepseek_balance = self.read_deepseek_balance(cfg, custom_endpoints_creds);

        SettingsSnapshot {
            config: cfg.redacted_with_all_auth_and_custom(
                gemini_creds,
                codex_creds,
                ollama_creds,
                openrouter_creds,
                custom_endpoints_creds,
            ),
            binary_version,
            proxy,
            version_skew,
            stats,
            session_usage: None,
            launcher_integration,
            cloudcode,
            supported_models: curated_model_presets(),
            supported_codex_models: curated_codex_model_presets(),
            supported_ollama_models: curated_ollama_model_presets(),
            custom_endpoint_presets: builtin_custom_endpoint_preset_dtos(),
            codex_login_pending,
            reopen_pending: false,
            codex_usage_limits,
            ollama_balance,
            openrouter_key_status,
            opencode_go_usage,
            deepseek_balance,
            platform: HostPlatform::current(),
            host_surface: HostSurface::DesktopSidecar,
            account_plan,
            proxy_rss_bytes,
            ls_telemetry_active: false,
            last_catalog_refresh_at_ms,
            ls_catalog_refreshed: false,
            update,
            antigravity_subscription: None,
            antigravity_subscription_state: None,
        }
    }
}
