#![forbid(unsafe_code)]

mod activity;
pub mod bridge;
pub mod cloudcode;
#[cfg(test)]
mod custom_endpoints_tests;
#[cfg(feature = "dev-debug")]
pub mod dev_debug;
mod hot_reload;
#[cfg(test)]
mod ollama_local_tests;
#[cfg(test)]
mod opencode_go_tests;
pub mod routes;
mod rss;
pub mod session;
pub mod sse;
pub mod stats;
#[cfg(test)]
mod tests;
pub mod watch;

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use companion_core::{
    ApiKey, AuthStore, CloudCodeUpstream, Config, CoreError, CustomEndpointConfig,
    DEFAULT_CLOUDCODE_UPSTREAM_URL, DEFAULT_CODEX_BASE_URL, DEFAULT_CODEX_MODEL,
    DEFAULT_GEMINI_MODEL, DEFAULT_OLLAMA_BASE_URL, DEFAULT_OLLAMA_LOCAL_BASE_URL,
    DEFAULT_OLLAMA_MODEL, DEFAULT_OPENROUTER_BASE_URL, DEFAULT_TIMEOUT_SECS, FileAuthStore,
    FsError, LocalOllamaModelInfo, MemoryAuthStore, OllamaCredentials, OpenRouterCredentials,
    OpenRouterModelPriceRecord, UpstreamModelCatalog, UsageSink, WakeDetector,
    default_enabled_gemini_models, find_curated_openrouter_model, is_placeholder_api_key,
};
use companion_providers::{
    CodexAuth, CodexAuthManager, CodexAuthOptions, CodexProvider, CodexQuotaPublisher,
    CustomOpenAiProvider, GeminiProvider, LocalOllamaCatalogCache, OllamaProvider,
    OpenCodeGoProvider, OpenCodeGoUsageCache, OpenRouterCatalogPriceObserver, OpenRouterProvider,
    ProviderAdapter, ProviderError, UsageCostObserver,
};
use thiserror::Error;
use tokio::net::TcpListener;

use activity::ActivityTracker;
pub(crate) use activity::InFlightGuard;
pub use activity::TelemetryProvider;
use bridge::SidecarLsSnapshot;
pub use bridge::{
    CodexQuotaLoader, OllamaQuotaLoader, OpenRouterKeyStatusLoader, SidecarSnapshotFetcher,
};
use hot_reload::HotReloadProvider;

pub use cloudcode::{
    CloudCodeClient, CloudCodeError, MAX_CLOUDCODE_CATALOG_BYTES, is_cloudcode_path,
    merge_available_models, merge_available_models_all_providers,
    merge_available_models_multi_provider, merge_available_models_with_codex_compaction,
    merge_available_models_with_custom_endpoints, merge_available_models_with_ollama_local,
    merge_available_models_with_openrouter, merge_available_models_with_openrouter_and_metadata,
    validate_cloudcode_path,
};

/// SQLite-free in-memory cache of `/api/v1/models` metadata used to hydrate dynamic OpenRouter
/// models in `fetchAvailableModels` without pulling SQLite into `companion-proxy`.
pub type OpenRouterMetadataCache = Arc<RwLock<HashMap<String, OpenRouterModelPriceRecord>>>;

/// Optional cross-process reload hook invoked inside `spawn_blocking` when a non-curated enabled
/// OpenRouter model is absent from [`OpenRouterMetadataCache`].
pub type OpenRouterMetadataLoader =
    Arc<dyn Fn() -> Option<Vec<OpenRouterModelPriceRecord>> + Send + Sync>;

const OPENROUTER_METADATA_RELOAD_THROTTLE: Duration = Duration::from_secs(5);
pub use companion_core::protocol::{HealthResponse, PROTOCOL_VERSION, StatsSnapshot};
pub use routes::{DEFAULT_MAX_JSON_TEE_BYTES, MAX_PROXY_BODY_BYTES, build_router};
pub use session::{extract_conversation_id, sanitize_conversation_id};
pub use sse::{DEFAULT_MAX_SSE_EVENT_BYTES, SseUsageTracker};
pub use stats::ProxyStats;
pub use watch::{
    MAX_WATCHED_PIDS, ProcessLivenessChecker, RegisterError, RegistrationGuard,
    WATCH_PID_MAX_START_TOKEN_LEN, WATCH_PID_POLL_INTERVAL, WatchClientKind, WatchEntry,
    WatchRegistry, WatchRegistrySnapshot, WatchedProcessIdentity,
};

#[derive(Debug, Error)]
pub enum ProxyError {
    #[error("configuration error: {0}")]
    Core(#[from] CoreError),
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("cloudcode proxy error: {0}")]
    CloudCode(#[from] CloudCodeError),
    #[error("failed to bind loopback listener on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("proxy server error: {0}")]
    Serve(#[source] std::io::Error),
}

impl From<FsError> for ProxyError {
    fn from(err: FsError) -> Self {
        Self::Core(CoreError::Fs(err))
    }
}

#[derive(Clone)]
pub(crate) struct ActiveProvider {
    pub(crate) provider: Arc<dyn ProviderAdapter>,
    pub(crate) codex_provider: Option<Arc<dyn ProviderAdapter>>,
    pub(crate) ollama_provider: Option<Arc<dyn ProviderAdapter>>,
    pub(crate) ollama_local_provider: Option<Arc<dyn ProviderAdapter>>,
    pub(crate) ollama_local_client: Option<Arc<OllamaProvider>>,
    pub(crate) openrouter_provider: Option<Arc<dyn ProviderAdapter>>,
    pub(crate) openrouter_client: Option<Arc<OpenRouterProvider>>,
    pub(crate) cloudcode: Arc<CloudCodeClient>,
    pub(crate) cloudcode_upstream: CloudCodeUpstream,
    pub(crate) cloudcode_timeout_secs: u64,
    pub(crate) has_configured_api_key: bool,
    pub(crate) default_model: String,
    pub(crate) enabled_models: Vec<String>,
    pub(crate) codex_authenticated: bool,
    pub(crate) codex_base_url: String,
    pub(crate) codex_timeout_secs: u64,
    pub(crate) codex_default_model: String,
    pub(crate) codex_enabled_models: Vec<String>,
    pub(crate) codex_compaction_window: Option<u64>,
    pub(crate) ollama_authenticated: bool,
    pub(crate) ollama_base_url: String,
    pub(crate) ollama_timeout_secs: u64,
    pub(crate) ollama_default_model: String,
    pub(crate) ollama_enabled_models: Vec<String>,
    pub(crate) ollama_local_enabled: bool,
    pub(crate) ollama_local_base_url: String,
    pub(crate) ollama_local_timeout_secs: u64,
    pub(crate) ollama_local_num_ctx: Option<u64>,
    pub(crate) ollama_local_enabled_models: Vec<String>,
    pub(crate) openrouter_authenticated: bool,
    pub(crate) openrouter_base_url: String,
    pub(crate) openrouter_timeout_secs: u64,
    pub(crate) openrouter_zdr_only: bool,
    pub(crate) openrouter_enabled_models: Vec<String>,
    pub(crate) opencode_go_provider: Option<Arc<OpenCodeGoProvider>>,
    pub(crate) opencode_go_base_url: String,
    pub(crate) opencode_go_timeout_secs: u64,
    pub(crate) opencode_go_enabled_models: Vec<String>,
    pub custom_providers: HashMap<String, Arc<CustomOpenAiProvider>>,
    pub custom_endpoints_meta: Vec<CustomEndpointConfig>,
}

enum ProviderSource {
    Static(Box<ActiveProvider>),
    HotReload(Box<HotReloadProvider>),
}

#[derive(Clone)]
pub struct ProxyStateOptions {
    pub config_path: Option<PathBuf>,
    pub auth_store: Option<Arc<dyn AuthStore>>,
    pub env_fallback: bool,
    pub role: Option<String>,
    pub upstream_catalog: Option<Arc<UpstreamModelCatalog>>,
    pub codex_quota_publisher: Option<CodexQuotaPublisher>,
    pub openrouter_cost_observer: Option<Arc<dyn UsageCostObserver>>,
    pub openrouter_price_observer: Option<Arc<dyn OpenRouterCatalogPriceObserver>>,
    pub openrouter_metadata_cache: Option<OpenRouterMetadataCache>,
    pub openrouter_metadata_loader: Option<OpenRouterMetadataLoader>,
    pub local_ollama_catalog: Option<Arc<LocalOllamaCatalogCache>>,
    pub wake_detector: Option<Arc<WakeDetector>>,
    pub mcp_bridge_token: Option<String>,
    pub sidecar_snapshot_fetcher: Option<SidecarSnapshotFetcher>,
    pub codex_quota_loader: Option<CodexQuotaLoader>,
    pub ollama_quota_loader: Option<OllamaQuotaLoader>,
    pub openrouter_key_status_loader: Option<OpenRouterKeyStatusLoader>,
    pub opencode_go_usage_cache: Option<Arc<OpenCodeGoUsageCache>>,
    pub port: Option<u16>,
    pub control_token: Option<String>,
    pub watch_registry: Option<Arc<WatchRegistry>>,
    pub liveness_checker: Option<Arc<dyn ProcessLivenessChecker>>,
    pub watch_shutdown_enabled: bool,
    #[cfg(feature = "dev-debug")]
    pub debug_config_path: Option<PathBuf>,
    #[cfg(feature = "dev-debug")]
    pub debug_cache_dir: Option<PathBuf>,
    #[cfg(feature = "dev-debug")]
    pub debug_sweep_interval: Option<Duration>,
    #[cfg(debug_assertions)]
    pub health_version_override: Option<String>,
}

impl fmt::Debug for ProxyStateOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("ProxyStateOptions");
        s.field("config_path", &self.config_path)
            .field(
                "auth_store_dir",
                &self.auth_store.as_ref().and_then(|s| s.auth_dir()),
            )
            .field("env_fallback", &self.env_fallback)
            .field("role", &self.role)
            .field("has_upstream_catalog", &self.upstream_catalog.is_some())
            .field(
                "has_openrouter_cost_observer",
                &self.openrouter_cost_observer.is_some(),
            )
            .field(
                "has_openrouter_price_observer",
                &self.openrouter_price_observer.is_some(),
            )
            .field(
                "has_openrouter_metadata_cache",
                &self.openrouter_metadata_cache.is_some(),
            )
            .field(
                "has_openrouter_metadata_loader",
                &self.openrouter_metadata_loader.is_some(),
            )
            .field(
                "has_local_ollama_catalog",
                &self.local_ollama_catalog.is_some(),
            )
            .field("has_wake_detector", &self.wake_detector.is_some())
            .field("has_mcp_bridge_token", &self.mcp_bridge_token.is_some())
            .field(
                "has_sidecar_snapshot_fetcher",
                &self.sidecar_snapshot_fetcher.is_some(),
            )
            .field("has_codex_quota_loader", &self.codex_quota_loader.is_some())
            .field(
                "has_ollama_quota_loader",
                &self.ollama_quota_loader.is_some(),
            )
            .field(
                "has_openrouter_key_status_loader",
                &self.openrouter_key_status_loader.is_some(),
            )
            .field(
                "has_opencode_go_usage_cache",
                &self.opencode_go_usage_cache.is_some(),
            )
            .field("port", &self.port)
            .field("has_control_token", &self.control_token.is_some())
            .field("has_watch_registry", &self.watch_registry.is_some())
            .field("has_liveness_checker", &self.liveness_checker.is_some())
            .field("watch_shutdown_enabled", &self.watch_shutdown_enabled);
        #[cfg(feature = "dev-debug")]
        s.field("debug_config_path", &self.debug_config_path)
            .field("debug_cache_dir", &self.debug_cache_dir)
            .field("debug_sweep_interval", &self.debug_sweep_interval);
        #[cfg(debug_assertions)]
        s.field("health_version_override", &self.health_version_override);
        s.finish()
    }
}

impl Default for ProxyStateOptions {
    fn default() -> Self {
        Self {
            config_path: None,
            auth_store: None,
            env_fallback: true,
            role: None,
            upstream_catalog: None,
            codex_quota_publisher: None,
            openrouter_cost_observer: None,
            openrouter_price_observer: None,
            openrouter_metadata_cache: None,
            openrouter_metadata_loader: None,
            local_ollama_catalog: None,
            wake_detector: None,
            mcp_bridge_token: None,
            sidecar_snapshot_fetcher: None,
            codex_quota_loader: None,
            ollama_quota_loader: None,
            openrouter_key_status_loader: None,
            opencode_go_usage_cache: None,
            port: None,
            control_token: None,
            watch_registry: None,
            liveness_checker: None,
            watch_shutdown_enabled: false,
            #[cfg(feature = "dev-debug")]
            debug_config_path: None,
            #[cfg(feature = "dev-debug")]
            debug_cache_dir: None,
            #[cfg(feature = "dev-debug")]
            debug_sweep_interval: None,
            #[cfg(debug_assertions)]
            health_version_override: None,
        }
    }
}

const SIDECAR_SNAPSHOT_CACHE_TTL_MS: u64 = 2_000;
const SIDECAR_SNAPSHOT_FETCH_TIMEOUT: Duration = Duration::from_millis(1_000);

struct CachedSidecarSnapshot {
    client_ls_address: Option<String>,
    fetched_at_ms: u64,
    snapshot: Option<SidecarLsSnapshot>,
}

struct ProxyStateInner {
    source: ProviderSource,
    auth_store: Arc<dyn AuthStore>,
    stats: Arc<ProxyStats>,
    usage_sink: Arc<dyn UsageSink>,
    upstream_catalog: Arc<UpstreamModelCatalog>,
    openrouter_metadata_cache: OpenRouterMetadataCache,
    openrouter_metadata_loader: Option<OpenRouterMetadataLoader>,
    last_openrouter_metadata_reload: Mutex<Option<Instant>>,
    local_ollama_catalog: Arc<LocalOllamaCatalogCache>,
    activity: Arc<ActivityTracker>,
    passive_in_flight: Arc<AtomicUsize>,
    wake_detector: Arc<WakeDetector>,
    rss: rss::RssSampler,
    role: Option<String>,
    bound_port: AtomicU16,
    control_token: Option<String>,
    watch_registry: Arc<WatchRegistry>,
    liveness_checker: Option<Arc<dyn ProcessLivenessChecker>>,
    watch_shutdown_enabled: bool,
    mcp_bridge_token: Option<String>,
    sidecar_snapshot_fetcher: Option<SidecarSnapshotFetcher>,
    sidecar_snapshot_cache: Mutex<Option<CachedSidecarSnapshot>>,
    codex_quota_loader: Option<CodexQuotaLoader>,
    ollama_quota_loader: Option<OllamaQuotaLoader>,
    openrouter_key_status_loader: Option<OpenRouterKeyStatusLoader>,
    opencode_go_usage_cache: Arc<OpenCodeGoUsageCache>,
    #[cfg(feature = "dev-debug")]
    debug: Option<Arc<dev_debug::DebugController>>,
    #[cfg(debug_assertions)]
    health_version_override: Option<String>,
}

#[derive(Clone)]
pub struct ProxyState {
    inner: Arc<ProxyStateInner>,
}

impl ProxyState {
    pub fn new(
        provider: Arc<dyn ProviderAdapter>,
        usage_sink: Arc<dyn UsageSink>,
        has_configured_api_key: bool,
    ) -> Result<Self, ProxyError> {
        let wake_detector = Arc::new(WakeDetector::new());
        let cloudcode = Arc::new(CloudCodeClient::new_with_wake_detector(
            DEFAULT_CLOUDCODE_UPSTREAM_URL,
            DEFAULT_TIMEOUT_SECS,
            wake_detector,
        )?);
        Ok(Self::with_cloudcode(
            provider,
            cloudcode,
            usage_sink,
            has_configured_api_key,
        ))
    }

    pub fn with_cloudcode(
        provider: Arc<dyn ProviderAdapter>,
        cloudcode: Arc<CloudCodeClient>,
        usage_sink: Arc<dyn UsageSink>,
        has_configured_api_key: bool,
    ) -> Self {
        let wake_detector = Arc::clone(cloudcode.wake_detector());
        Self {
            inner: Arc::new(ProxyStateInner {
                source: ProviderSource::Static(Box::new(ActiveProvider {
                    provider,
                    codex_provider: None,
                    ollama_provider: None,
                    ollama_local_provider: None,
                    ollama_local_client: None,
                    openrouter_provider: None,
                    openrouter_client: None,
                    cloudcode,
                    cloudcode_upstream: CloudCodeUpstream::Auto,
                    cloudcode_timeout_secs: DEFAULT_TIMEOUT_SECS,
                    has_configured_api_key,
                    default_model: DEFAULT_GEMINI_MODEL.to_string(),
                    enabled_models: default_enabled_gemini_models(),
                    codex_authenticated: false,
                    codex_base_url: DEFAULT_CODEX_BASE_URL.to_string(),
                    codex_timeout_secs: DEFAULT_TIMEOUT_SECS,
                    codex_default_model: DEFAULT_CODEX_MODEL.to_string(),
                    codex_enabled_models: Vec::new(),
                    codex_compaction_window: None,
                    ollama_authenticated: false,
                    ollama_base_url: DEFAULT_OLLAMA_BASE_URL.to_string(),
                    ollama_timeout_secs: DEFAULT_TIMEOUT_SECS,
                    ollama_default_model: DEFAULT_OLLAMA_MODEL.to_string(),
                    ollama_enabled_models: Vec::new(),
                    ollama_local_enabled: false,
                    ollama_local_base_url: DEFAULT_OLLAMA_LOCAL_BASE_URL.to_string(),
                    ollama_local_timeout_secs: DEFAULT_TIMEOUT_SECS,
                    ollama_local_num_ctx: None,
                    ollama_local_enabled_models: Vec::new(),
                    openrouter_authenticated: false,
                    openrouter_base_url: DEFAULT_OPENROUTER_BASE_URL.to_string(),
                    openrouter_timeout_secs: DEFAULT_TIMEOUT_SECS,
                    openrouter_zdr_only: false,
                    openrouter_enabled_models: Vec::new(),
                    opencode_go_provider: None,
                    opencode_go_base_url: String::new(),
                    opencode_go_timeout_secs: DEFAULT_TIMEOUT_SECS,
                    opencode_go_enabled_models: Vec::new(),
                    custom_providers: HashMap::new(),
                    custom_endpoints_meta: Vec::new(),
                })),
                auth_store: Arc::new(MemoryAuthStore::new()),
                stats: Arc::new(ProxyStats::new()),
                usage_sink,
                upstream_catalog: Arc::new(UpstreamModelCatalog::new()),
                openrouter_metadata_cache: Arc::new(RwLock::new(HashMap::new())),
                openrouter_metadata_loader: None,
                last_openrouter_metadata_reload: Mutex::new(None),
                local_ollama_catalog: Arc::new(LocalOllamaCatalogCache::default()),
                activity: Arc::new(ActivityTracker::new()),
                passive_in_flight: Arc::new(AtomicUsize::new(0)),
                wake_detector,
                rss: rss::RssSampler::new(),
                role: None,
                bound_port: AtomicU16::new(0),
                control_token: None,
                watch_registry: Arc::new(WatchRegistry::new()),
                liveness_checker: None,
                watch_shutdown_enabled: false,
                mcp_bridge_token: None,
                sidecar_snapshot_fetcher: None,
                sidecar_snapshot_cache: Mutex::new(None),
                codex_quota_loader: None,
                ollama_quota_loader: None,
                openrouter_key_status_loader: None,
                opencode_go_usage_cache: Arc::new(OpenCodeGoUsageCache::new()),
                #[cfg(feature = "dev-debug")]
                debug: None,
                #[cfg(debug_assertions)]
                health_version_override: None,
            }),
        }
    }

    pub fn from_config(config: Config, usage_sink: Arc<dyn UsageSink>) -> Result<Self, ProxyError> {
        Self::from_config_with_options(config, usage_sink, ProxyStateOptions::default())
    }

    pub fn from_config_with_options(
        config: Config,
        usage_sink: Arc<dyn UsageSink>,
        options: ProxyStateOptions,
    ) -> Result<Self, ProxyError> {
        Self::from_config_with_options_and_codex_auth(config, usage_sink, options, None)
    }

    pub fn from_config_with_codex_auth(
        config: Config,
        usage_sink: Arc<dyn UsageSink>,
        options: ProxyStateOptions,
        codex_auth: Arc<dyn CodexAuth>,
    ) -> Result<Self, ProxyError> {
        Self::from_config_with_options_and_codex_auth(config, usage_sink, options, Some(codex_auth))
    }

    fn from_config_with_options_and_codex_auth(
        config: Config,
        usage_sink: Arc<dyn UsageSink>,
        options: ProxyStateOptions,
        codex_auth_override: Option<Arc<dyn CodexAuth>>,
    ) -> Result<Self, ProxyError> {
        config.validate()?;
        let wake_detector = options
            .wake_detector
            .unwrap_or_else(|| Arc::new(WakeDetector::new()));
        let auth_store: Arc<dyn AuthStore> = match options.auth_store {
            Some(store) => store,
            None => match options.config_path.as_deref() {
                Some(path) => Arc::new(FileAuthStore::for_config_path(path)?),
                None => Arc::new(MemoryAuthStore::new()),
            },
        };
        let codex_auth: Arc<dyn CodexAuth> = match codex_auth_override {
            Some(auth) => auth,
            None => Arc::new(CodexAuthManager::with_options(
                Arc::clone(&auth_store),
                CodexAuthOptions {
                    wake_detector: Some(Arc::clone(&wake_detector)),
                    ..CodexAuthOptions::default()
                },
            )?),
        };
        let initial_gemini_creds = auth_store.load_gemini()?;
        let initial_codex_creds = auth_store.load_codex()?;
        let initial_ollama_creds = auth_store.load_ollama()?;
        let initial_openrouter_creds = auth_store.load_openrouter()?;
        let initial_custom_endpoints_creds = auth_store.load_custom_endpoints_credentials()?;
        let local_ollama_catalog = options.local_ollama_catalog.unwrap_or_else(|| {
            Arc::new(LocalOllamaCatalogCache::new(
                config.providers.ollama_local.base_url.clone(),
            ))
        });
        let active = build_active_provider(
            &config,
            initial_gemini_creds.as_ref().map(|c| &c.api_key),
            initial_codex_creds.is_some(),
            &codex_auth,
            initial_ollama_creds.as_ref(),
            true,
            initial_openrouter_creds.as_ref(),
            true,
            true,
            options.env_fallback,
            options.codex_quota_publisher.as_ref(),
            options.openrouter_cost_observer.as_ref(),
            options.openrouter_price_observer.as_ref(),
            &local_ollama_catalog,
            &wake_detector,
            Some(&auth_store),
            None,
        )?;

        #[cfg(feature = "dev-debug")]
        let debug = match (options.debug_config_path, options.debug_cache_dir) {
            (Some(debug_config_path), Some(debug_cache_dir)) => {
                Some(Arc::new(dev_debug::DebugController::new(
                    debug_config_path,
                    debug_cache_dir,
                    options.debug_sweep_interval,
                    format!("{}:{}", config.proxy.host, config.proxy.port),
                )?))
            }
            _ => None,
        };

        let initial_bound_port = options.port.unwrap_or_else(|| config.proxy.port.get());
        let source = match options.config_path {
            Some(path) => ProviderSource::HotReload(Box::new(HotReloadProvider::new(
                path,
                Arc::clone(&auth_store),
                codex_auth,
                config,
                initial_gemini_creds,
                initial_codex_creds,
                initial_ollama_creds,
                initial_openrouter_creds,
                initial_custom_endpoints_creds,
                active,
                options.env_fallback,
                options.codex_quota_publisher,
                options.openrouter_cost_observer,
                options.openrouter_price_observer,
                Arc::clone(&local_ollama_catalog),
                Arc::clone(&wake_detector),
            )?)),
            None => ProviderSource::Static(Box::new(active)),
        };

        Ok(Self {
            inner: Arc::new(ProxyStateInner {
                source,
                auth_store,
                stats: Arc::new(ProxyStats::new()),
                usage_sink,
                upstream_catalog: options
                    .upstream_catalog
                    .unwrap_or_else(|| Arc::new(UpstreamModelCatalog::new())),
                openrouter_metadata_cache: options
                    .openrouter_metadata_cache
                    .unwrap_or_else(|| Arc::new(RwLock::new(HashMap::new()))),
                openrouter_metadata_loader: options.openrouter_metadata_loader,
                last_openrouter_metadata_reload: Mutex::new(None),
                local_ollama_catalog,
                activity: Arc::new(ActivityTracker::new()),
                passive_in_flight: Arc::new(AtomicUsize::new(0)),
                wake_detector,
                rss: rss::RssSampler::new(),
                role: options.role,
                bound_port: AtomicU16::new(initial_bound_port),
                control_token: options
                    .control_token
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty()),
                watch_registry: options
                    .watch_registry
                    .unwrap_or_else(|| Arc::new(WatchRegistry::new())),
                liveness_checker: options.liveness_checker,
                watch_shutdown_enabled: options.watch_shutdown_enabled,
                mcp_bridge_token: options
                    .mcp_bridge_token
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty()),
                sidecar_snapshot_fetcher: options.sidecar_snapshot_fetcher,
                sidecar_snapshot_cache: Mutex::new(None),
                codex_quota_loader: options.codex_quota_loader,
                ollama_quota_loader: options.ollama_quota_loader,
                openrouter_key_status_loader: options.openrouter_key_status_loader,
                opencode_go_usage_cache: options
                    .opencode_go_usage_cache
                    .unwrap_or_else(|| Arc::new(OpenCodeGoUsageCache::new())),
                #[cfg(feature = "dev-debug")]
                debug,
                #[cfg(debug_assertions)]
                health_version_override: options.health_version_override,
            }),
        })
    }

    pub fn stats(&self) -> &Arc<ProxyStats> {
        &self.inner.stats
    }

    pub fn usage_sink(&self) -> &Arc<dyn UsageSink> {
        &self.inner.usage_sink
    }

    pub fn upstream_catalog(&self) -> &Arc<UpstreamModelCatalog> {
        &self.inner.upstream_catalog
    }

    pub fn openrouter_metadata_cache(&self) -> &OpenRouterMetadataCache {
        &self.inner.openrouter_metadata_cache
    }

    pub fn local_ollama_catalog(&self) -> &Arc<LocalOllamaCatalogCache> {
        &self.inner.local_ollama_catalog
    }

    pub fn opencode_go_usage_cache(&self) -> &Arc<OpenCodeGoUsageCache> {
        &self.inner.opencode_go_usage_cache
    }

    pub fn mcp_bridge_token(&self) -> Option<&str> {
        self.inner.mcp_bridge_token.as_deref()
    }

    pub fn control_token(&self) -> Option<&str> {
        self.inner.control_token.as_deref()
    }

    pub fn watch_registry(&self) -> &Arc<WatchRegistry> {
        &self.inner.watch_registry
    }

    pub fn liveness_checker(&self) -> Option<&Arc<dyn ProcessLivenessChecker>> {
        self.inner.liveness_checker.as_ref()
    }

    pub fn watch_shutdown_enabled(&self) -> bool {
        self.inner.watch_shutdown_enabled
    }

    pub fn bound_port(&self) -> u16 {
        self.inner.bound_port.load(Ordering::Acquire)
    }

    pub fn set_bound_port(&self, port: u16) {
        self.inner.bound_port.store(port, Ordering::Release);
    }

    pub(crate) fn auth_store(&self) -> &Arc<dyn AuthStore> {
        &self.inner.auth_store
    }

    pub(crate) fn codex_quota_loader(&self) -> Option<&CodexQuotaLoader> {
        self.inner.codex_quota_loader.as_ref()
    }

    pub(crate) fn ollama_quota_loader(&self) -> Option<&OllamaQuotaLoader> {
        self.inner.ollama_quota_loader.as_ref()
    }

    pub(crate) fn openrouter_key_status_loader(&self) -> Option<&OpenRouterKeyStatusLoader> {
        self.inner.openrouter_key_status_loader.as_ref()
    }

    pub(crate) async fn fetch_sidecar_snapshot_bounded(
        &self,
        client_ls_address: Option<&str>,
    ) -> Option<SidecarLsSnapshot> {
        let fetcher = self
            .inner
            .sidecar_snapshot_fetcher
            .as_ref()
            .map(Arc::clone)?;
        let now_ms = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        {
            let guard = self
                .inner
                .sidecar_snapshot_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard
                && cached.client_ls_address.as_deref() == client_ls_address
                && now_ms >= cached.fetched_at_ms
                && (now_ms - cached.fetched_at_ms) < SIDECAR_SNAPSHOT_CACHE_TTL_MS
            {
                return cached.snapshot.clone();
            }
        }
        let fetched =
            tokio::time::timeout(SIDECAR_SNAPSHOT_FETCH_TIMEOUT, fetcher(client_ls_address))
                .await
                .ok()
                .flatten();
        let finish_ms = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        let mut guard = self
            .inner
            .sidecar_snapshot_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(CachedSidecarSnapshot {
            client_ls_address: client_ls_address.map(str::to_string),
            fetched_at_ms: finish_ms,
            snapshot: fetched.clone(),
        });
        fetched
    }

    pub(crate) fn snapshot_ollama_local_metadata(
        &self,
        ollama_local_models: &[String],
    ) -> HashMap<String, LocalOllamaModelInfo> {
        let mut snapshot = HashMap::with_capacity(ollama_local_models.len());
        for raw_id in ollama_local_models {
            let trimmed = raw_id.trim();
            if let Some(info) = self.inner.local_ollama_catalog.get_model(trimmed) {
                snapshot.insert(trimmed.to_string(), info);
            }
        }
        snapshot
    }

    /// Snapshots cached OpenRouter `/api/v1/models` metadata for `openrouter_models`.
    ///
    /// If any non-curated enabled model is absent from memory and a cross-process loader is
    /// configured (and outside the throttle window), reloads via `spawn_blocking` and merges
    /// the returned records into memory before snapshotting.
    pub(crate) async fn snapshot_openrouter_metadata(
        &self,
        openrouter_models: &[String],
    ) -> HashMap<String, OpenRouterModelPriceRecord> {
        if openrouter_models.is_empty() {
            return HashMap::new();
        }
        let missing_dynamic = {
            let guard = self
                .inner
                .openrouter_metadata_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            openrouter_models.iter().any(|id| {
                let trimmed = id.trim();
                !trimmed.is_empty()
                    && find_curated_openrouter_model(trimmed).is_none()
                    && !guard.contains_key(trimmed)
            })
        };

        if missing_dynamic
            && let Some(loader) = self
                .inner
                .openrouter_metadata_loader
                .as_ref()
                .map(Arc::clone)
        {
            let should_reload = {
                let mut last = self
                    .inner
                    .last_openrouter_metadata_reload
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let due = last.is_none_or(|ts| ts.elapsed() >= OPENROUTER_METADATA_RELOAD_THROTTLE);
                if due {
                    *last = Some(Instant::now());
                }
                due
            };
            if should_reload
                && let Ok(Some(records)) = tokio::task::spawn_blocking(move || loader()).await
                && !records.is_empty()
            {
                let mut guard = self
                    .inner
                    .openrouter_metadata_cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                for rec in records {
                    guard.insert(rec.model_id.clone(), rec);
                }
            }
        }

        let guard = self
            .inner
            .openrouter_metadata_cache
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut snapshot = HashMap::with_capacity(openrouter_models.len());
        for raw_id in openrouter_models {
            let trimmed = raw_id.trim();
            if let Some(rec) = guard.get(trimmed) {
                snapshot.insert(trimmed.to_string(), rec.clone());
            }
        }
        snapshot
    }

    pub fn in_flight_requests(&self) -> usize {
        self.inner
            .activity
            .in_flight_requests()
            .saturating_add(self.inner.passive_in_flight.load(Ordering::Acquire))
    }

    pub fn idle_duration(&self) -> Duration {
        self.inner.activity.idle_duration()
    }

    pub fn wake_epoch(&self) -> u64 {
        self.inner.wake_detector.epoch()
    }

    /// Returns the currently active, hot-reloaded [`OpenRouterProvider`] when authenticated.
    pub async fn openrouter_provider(&self) -> Option<Arc<OpenRouterProvider>> {
        self.active_provider().await.openrouter_client
    }

    /// Returns the currently active, hot-reloaded Local [`OllamaProvider`] when enabled.
    pub async fn ollama_local_provider(&self) -> Option<Arc<OllamaProvider>> {
        self.active_provider().await.ollama_local_client
    }

    pub(crate) fn role(&self) -> Option<&str> {
        self.inner.role.as_deref()
    }

    pub(crate) fn health_version(&self) -> &str {
        #[cfg(debug_assertions)]
        if let Some(ref version) = self.inner.health_version_override {
            return version.as_str();
        }
        env!("CARGO_PKG_VERSION")
    }

    pub(crate) fn enter_request(&self) -> InFlightGuard {
        self.inner.activity.enter()
    }

    pub(crate) fn enter_passive_request(&self) -> PassiveInFlightGuard {
        self.inner.passive_in_flight.fetch_add(1, Ordering::AcqRel);
        PassiveInFlightGuard {
            in_flight: Arc::clone(&self.inner.passive_in_flight),
        }
    }

    pub(crate) fn mark_serving_started(&self) {
        self.inner.activity.touch();
    }

    pub(crate) async fn sample_rss_bytes(&self) -> Option<u64> {
        self.inner.rss.sample_bytes().await
    }

    pub(crate) async fn active_provider(&self) -> ActiveProvider {
        match &self.inner.source {
            ProviderSource::Static(active) => active.as_ref().clone(),
            ProviderSource::HotReload(hot_reload) => hot_reload.active_provider().await,
        }
    }

    #[cfg(feature = "dev-debug")]
    pub async fn dev_debug_enabled(&self) -> bool {
        match &self.inner.debug {
            Some(controller) => controller.is_enabled().await,
            None => false,
        }
    }

    #[cfg(feature = "dev-debug")]
    pub fn dev_debug_controller(&self) -> Option<&Arc<dev_debug::DebugController>> {
        self.inner.debug.as_ref()
    }

    #[cfg(feature = "dev-debug")]
    pub fn start_debug_background_tasks(&self) {
        if let Some(controller) = &self.inner.debug {
            controller.start_background_tasks();
        }
    }

    #[cfg(feature = "dev-debug")]
    pub async fn shutdown_debug(&self, timeout: Duration) {
        if let Some(controller) = &self.inner.debug {
            controller.shutdown_and_drain(timeout).await;
        }
    }
}

pub(crate) struct PassiveInFlightGuard {
    in_flight: Arc<AtomicUsize>,
}

impl Drop for PassiveInFlightGuard {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_active_provider(
    config: &Config,
    gemini_api_key: Option<&ApiKey>,
    codex_authenticated: bool,
    codex_auth: &Arc<dyn CodexAuth>,
    ollama_creds: Option<&OllamaCredentials>,
    ollama_auth_changed: bool,
    openrouter_creds: Option<&OpenRouterCredentials>,
    openrouter_auth_changed: bool,
    custom_endpoints_auth_changed: bool,
    env_fallback: bool,
    codex_quota_publisher: Option<&CodexQuotaPublisher>,
    openrouter_cost_observer: Option<&Arc<dyn UsageCostObserver>>,
    openrouter_price_observer: Option<&Arc<dyn OpenRouterCatalogPriceObserver>>,
    local_ollama_catalog: &Arc<LocalOllamaCatalogCache>,
    wake_detector: &Arc<WakeDetector>,
    auth_store: Option<&Arc<dyn AuthStore>>,
    previous_active: Option<&ActiveProvider>,
) -> Result<ActiveProvider, ProxyError> {
    let provider = GeminiProvider::from_config_with_wake_detector(
        &config.providers.gemini,
        gemini_api_key,
        Arc::clone(wake_detector),
    )?
    .with_env_fallback(env_fallback);
    let codex_provider: Arc<dyn ProviderAdapter> = match previous_active {
        Some(prev)
            if prev.codex_base_url == config.providers.codex.base_url
                && prev.codex_timeout_secs == config.providers.codex.timeout_secs
                && prev.codex_default_model == config.providers.codex.default_model
                && let Some(ref existing) = prev.codex_provider =>
        {
            Arc::clone(existing)
        }
        _ => {
            let provider = CodexProvider::from_config_with_wake_detector(
                &config.providers.codex,
                Arc::clone(codex_auth),
                Arc::clone(wake_detector),
            )?;
            let provider = match codex_quota_publisher {
                Some(publisher) => provider.with_quota_publisher(publisher.clone()),
                None => provider,
            };
            Arc::new(provider)
        }
    };
    let ollama_authenticated = ollama_creds.is_some_and(|creds| {
        !is_placeholder_api_key(creds.api_key.expose()) && creds.validate().is_ok()
    });
    let ollama_provider: Option<Arc<dyn ProviderAdapter>> = match previous_active {
        Some(prev)
            if !ollama_auth_changed
                && prev.ollama_authenticated == ollama_authenticated
                && prev.ollama_base_url == config.providers.ollama.base_url
                && prev.ollama_timeout_secs == config.providers.ollama.timeout_secs
                && prev.ollama_default_model == config.providers.ollama.default_model
                && let Some(ref existing) = prev.ollama_provider =>
        {
            Some(Arc::clone(existing))
        }
        _ => Some(Arc::new(OllamaProvider::from_config_with_wake_detector(
            &config.providers.ollama,
            ollama_creds,
            Arc::clone(wake_detector),
        )?)),
    };
    let ollama_local_cfg = &config.providers.ollama_local;
    let (ollama_local_client, ollama_local_provider): (
        Option<Arc<OllamaProvider>>,
        Option<Arc<dyn ProviderAdapter>>,
    ) = if !ollama_local_cfg.enabled {
        (None, None)
    } else {
        match previous_active {
            Some(prev)
                if prev.ollama_local_enabled
                    && prev.ollama_local_base_url == ollama_local_cfg.base_url
                    && prev.ollama_local_timeout_secs == ollama_local_cfg.timeout_secs
                    && prev.ollama_local_num_ctx == ollama_local_cfg.num_ctx
                    && let Some(ref existing) = prev.ollama_local_client =>
            {
                let client = Arc::clone(existing);
                let adapter: Arc<dyn ProviderAdapter> =
                    Arc::clone(&client) as Arc<dyn ProviderAdapter>;
                (Some(client), Some(adapter))
            }
            _ => {
                let client = Arc::new(OllamaProvider::from_local_config_with_catalog(
                    ollama_local_cfg,
                    Arc::clone(wake_detector),
                    Arc::clone(local_ollama_catalog),
                )?);
                let adapter: Arc<dyn ProviderAdapter> =
                    Arc::clone(&client) as Arc<dyn ProviderAdapter>;
                (Some(client), Some(adapter))
            }
        }
    };
    let openrouter_authenticated = openrouter_creds.is_some_and(|creds| {
        !is_placeholder_api_key(creds.api_key.expose()) && creds.validate().is_ok()
    });
    let (openrouter_client, openrouter_provider): (
        Option<Arc<OpenRouterProvider>>,
        Option<Arc<dyn ProviderAdapter>>,
    ) = if !openrouter_authenticated {
        (None, None)
    } else {
        match previous_active {
            Some(prev)
                if !openrouter_auth_changed
                    && prev.openrouter_authenticated
                    && prev.openrouter_base_url == config.providers.openrouter.base_url
                    && prev.openrouter_timeout_secs == config.providers.openrouter.timeout_secs
                    && prev.openrouter_zdr_only == config.providers.openrouter.zdr_only
                    && let Some(ref existing) = prev.openrouter_client =>
            {
                let client = Arc::clone(existing);
                let adapter: Arc<dyn ProviderAdapter> =
                    Arc::clone(&client) as Arc<dyn ProviderAdapter>;
                (Some(client), Some(adapter))
            }
            _ => {
                let mut client = OpenRouterProvider::from_config_with_wake_detector(
                    &config.providers.openrouter,
                    openrouter_creds,
                    Arc::clone(wake_detector),
                )?;
                if let Some(observer) = openrouter_cost_observer {
                    client = client.with_usage_cost_observer(Arc::clone(observer));
                }
                if let Some(observer) = openrouter_price_observer {
                    client = client.with_catalog_price_observer(Arc::clone(observer));
                }
                let client = Arc::new(client);
                let adapter: Arc<dyn ProviderAdapter> =
                    Arc::clone(&client) as Arc<dyn ProviderAdapter>;
                (Some(client), Some(adapter))
            }
        }
    };
    // The OpenCode Go provider reads its key from the auth store on every request, so key
    // changes apply without a rebuild; only base URL / timeout changes rebuild the client.
    let opencode_go_cfg = &config.providers.opencode_go;
    let opencode_go_provider = match (previous_active, auth_store) {
        (_, None) => None,
        (Some(prev), Some(_))
            if prev.opencode_go_base_url == opencode_go_cfg.base_url
                && prev.opencode_go_timeout_secs == opencode_go_cfg.timeout_secs
                && prev.opencode_go_provider.is_some() =>
        {
            prev.opencode_go_provider.clone()
        }
        (_, Some(store)) => Some(Arc::new(OpenCodeGoProvider::from_config_and_auth_store(
            opencode_go_cfg,
            Arc::clone(store),
            Arc::clone(wake_detector),
        )?)),
    };
    let custom_endpoints_meta = config.providers.custom_endpoints.clone();
    let custom_auth_store: Arc<dyn AuthStore> = match auth_store {
        Some(store) => Arc::clone(store),
        None => Arc::new(MemoryAuthStore::new()),
    };
    let mut custom_providers = HashMap::new();
    for endpoint in &custom_endpoints_meta {
        if !endpoint.enabled {
            continue;
        }
        let reusable = previous_active.and_then(|prev| {
            if custom_endpoints_auth_changed {
                return None;
            }
            let prev_ep = prev
                .custom_endpoints_meta
                .iter()
                .find(|p| p.id == endpoint.id)?;
            if prev_ep == endpoint {
                prev.custom_providers.get(&endpoint.id).map(Arc::clone)
            } else {
                None
            }
        });
        let provider = match reusable {
            Some(existing) => existing,
            None => Arc::new(
                CustomOpenAiProvider::from_config_and_auth_store_with_timeout(
                    endpoint,
                    Arc::clone(&custom_auth_store),
                    Duration::from_secs(endpoint.timeout_secs),
                    Arc::clone(wake_detector),
                )?,
            ),
        };
        custom_providers.insert(endpoint.id.clone(), provider);
    }
    let cloudcode = match previous_active {
        Some(prev)
            if prev.cloudcode_upstream == config.cloudcode.upstream
                && prev.cloudcode_timeout_secs == config.providers.gemini.timeout_secs =>
        {
            Arc::clone(&prev.cloudcode)
        }
        _ => Arc::new(CloudCodeClient::new_with_wake_detector(
            config.cloudcode.upstream.as_str(),
            config.providers.gemini.timeout_secs,
            Arc::clone(wake_detector),
        )?),
    };
    let has_configured_api_key = provider.api_key_hint().is_some();
    Ok(ActiveProvider {
        provider: Arc::new(provider),
        codex_provider: Some(codex_provider),
        ollama_provider,
        ollama_local_provider,
        ollama_local_client,
        openrouter_provider,
        openrouter_client,
        cloudcode,
        cloudcode_upstream: config.cloudcode.upstream.clone(),
        cloudcode_timeout_secs: config.providers.gemini.timeout_secs,
        has_configured_api_key,
        default_model: config.providers.gemini.default_model.clone(),
        enabled_models: config.providers.gemini.enabled_models.clone(),
        codex_authenticated,
        codex_base_url: config.providers.codex.base_url.clone(),
        codex_timeout_secs: config.providers.codex.timeout_secs,
        codex_default_model: config.providers.codex.default_model.clone(),
        codex_enabled_models: config.providers.codex.enabled_models.clone(),
        codex_compaction_window: config.providers.codex.compaction_window,
        ollama_authenticated,
        ollama_base_url: config.providers.ollama.base_url.clone(),
        ollama_timeout_secs: config.providers.ollama.timeout_secs,
        ollama_default_model: config.providers.ollama.default_model.clone(),
        ollama_enabled_models: config.providers.ollama.enabled_models.clone(),
        ollama_local_enabled: ollama_local_cfg.enabled,
        ollama_local_base_url: ollama_local_cfg.base_url.clone(),
        ollama_local_timeout_secs: ollama_local_cfg.timeout_secs,
        ollama_local_num_ctx: ollama_local_cfg.num_ctx,
        ollama_local_enabled_models: ollama_local_cfg.enabled_models.clone(),
        openrouter_authenticated,
        openrouter_base_url: config.providers.openrouter.base_url.clone(),
        openrouter_timeout_secs: config.providers.openrouter.timeout_secs,
        openrouter_zdr_only: config.providers.openrouter.zdr_only,
        openrouter_enabled_models: config.providers.openrouter.enabled_models.clone(),
        opencode_go_provider,
        opencode_go_base_url: opencode_go_cfg.base_url.clone(),
        opencode_go_timeout_secs: opencode_go_cfg.timeout_secs,
        opencode_go_enabled_models: opencode_go_cfg.enabled_models.clone(),
        custom_providers,
        custom_endpoints_meta,
    })
}

pub fn loopback_socket_addr(config: &Config) -> Result<SocketAddr, ProxyError> {
    config.validate()?;
    Ok(SocketAddr::from((
        Ipv4Addr::LOCALHOST,
        config.proxy.port.get(),
    )))
}

pub async fn bind_loopback_listener(config: &Config) -> Result<TcpListener, ProxyError> {
    let addr = loopback_socket_addr(config)?;
    TcpListener::bind(addr)
        .await
        .map_err(|source| ProxyError::Bind { addr, source })
}

pub async fn serve_on_listener<F>(
    listener: TcpListener,
    state: ProxyState,
    shutdown: F,
) -> Result<(), ProxyError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let local_addr = listener.local_addr().map_err(ProxyError::Serve)?;
    if local_addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(ProxyError::Core(CoreError::InvalidListenHost {
            host: local_addr.ip().to_string(),
        }));
    }

    state.set_bound_port(local_addr.port());
    state.mark_serving_started();
    let router = build_router(state);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(ProxyError::Serve)
}

pub async fn serve_with_shutdown<F>(
    config: Config,
    config_path: Option<PathBuf>,
    usage_sink: Arc<dyn UsageSink>,
    shutdown: F,
) -> Result<(), ProxyError>
where
    F: Future<Output = ()> + Send + 'static,
{
    let listener = bind_loopback_listener(&config).await?;
    let state = ProxyState::from_config_with_options(
        config,
        usage_sink,
        ProxyStateOptions {
            config_path,
            ..Default::default()
        },
    )?;
    serve_on_listener(listener, state, shutdown).await
}

pub async fn serve(
    config: Config,
    config_path: Option<PathBuf>,
    usage_sink: Arc<dyn UsageSink>,
) -> Result<(), ProxyError> {
    serve_with_shutdown(config, config_path, usage_sink, shutdown_signal()).await
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
