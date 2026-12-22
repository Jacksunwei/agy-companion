use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use companion_core::fs_safe::{self, OpenRegularMode};
use companion_core::{
    SqliteUsageSink, StatsSnapshot, UpstreamModelCatalog, sanitize_conversation_id,
};
use companion_providers::{LsClient, LsError};
use companion_proxy::bridge::SidecarRoModelEntry;
use tokio::sync::{Mutex, Notify, Semaphore, watch};

mod catalog;
mod hydrate;
mod state;
mod steps;
mod worker;

#[cfg(test)]
mod tests;

pub use catalog::{AttributedModel, CatalogEntry, ModelCatalog, resolve_attribution};
pub use steps::{
    CascadeFoldState, NormalizedCall, NormalizedStepEntry, ProcessedStepsBatch,
    is_side_question_summary, is_step_terminal, merge_cascade_folds, process_steps_slice,
};
#[allow(unused_imports)]
pub(crate) use steps::{resolve_project_for_cascade, resolve_project_from_summary};

use hydrate::{hydrate_cascade_for_monitor, refresh_catalog};
use state::CollectorState;
use worker::run_background_collector;

pub const DEFAULT_SNAPSHOT_SETTLE_IDLE: Duration = Duration::from_millis(300);
pub const DEFAULT_SNAPSHOT_SETTLE_MAX: Duration = Duration::from_secs(5);
pub const DEFAULT_FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(30);
pub const DEFAULT_CATALOG_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(60);
pub const DEFAULT_CASCADE_DEBOUNCE: Duration = Duration::from_secs(2);
pub const DEFAULT_CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_secs(300);
pub const DEFAULT_RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
pub const DEFAULT_RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(30);
pub const DEFAULT_MAX_IN_FLIGHT_STEPS: usize = 2;
pub const DEFAULT_MAX_CASCADES_PER_TICK: usize = 8;
pub const DEFAULT_WATERMARK_RETENTION_DAYS: i64 = 90;
pub const DEFAULT_BOOT_NEW_CASCADE_GRACE_SECS: i64 = 5;
pub const LS_SNAPSHOT_MODELS_TTL: Duration = Duration::from_secs(30);
pub const LS_SNAPSHOT_HYDRATE_TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Debug, Clone)]
pub struct LsCollectorConfig {
    pub snapshot_settle_idle: Duration,
    pub snapshot_settle_max: Duration,
    pub fallback_poll_interval: Duration,
    pub catalog_refresh_min_interval: Duration,
    pub cascade_debounce: Duration,
    pub circuit_breaker_cooldown: Duration,
    pub reconnect_initial_backoff: Duration,
    pub reconnect_max_backoff: Duration,
    pub max_in_flight_steps: usize,
    pub max_cascades_per_tick: usize,
    pub watermark_retention_days: i64,
    pub boot_new_cascade_grace_secs: i64,
    pub agy_summaries_db: Option<PathBuf>,
}

impl Default for LsCollectorConfig {
    fn default() -> Self {
        Self {
            snapshot_settle_idle: DEFAULT_SNAPSHOT_SETTLE_IDLE,
            snapshot_settle_max: DEFAULT_SNAPSHOT_SETTLE_MAX,
            fallback_poll_interval: DEFAULT_FALLBACK_POLL_INTERVAL,
            catalog_refresh_min_interval: DEFAULT_CATALOG_REFRESH_MIN_INTERVAL,
            cascade_debounce: DEFAULT_CASCADE_DEBOUNCE,
            circuit_breaker_cooldown: DEFAULT_CIRCUIT_BREAKER_COOLDOWN,
            reconnect_initial_backoff: DEFAULT_RECONNECT_INITIAL_BACKOFF,
            reconnect_max_backoff: DEFAULT_RECONNECT_MAX_BACKOFF,
            max_in_flight_steps: DEFAULT_MAX_IN_FLIGHT_STEPS,
            max_cascades_per_tick: DEFAULT_MAX_CASCADES_PER_TICK,
            watermark_retention_days: DEFAULT_WATERMARK_RETENTION_DAYS,
            boot_new_cascade_grace_secs: DEFAULT_BOOT_NEW_CASCADE_GRACE_SECS,
            agy_summaries_db: None,
        }
    }
}

/// Non-blocking exclusive per-port advisory lock over `<usage_dir>/ls-collector-<port>.lock`.
///
/// Only the holder runs the background `JetboxSubscribeToSummaries` SQLite writer loop;
/// sibling sidecar windows sharing the same LS port still keep `LsCollectorHandle` active
/// for on-demand Monitor hydration.
#[derive(Debug)]
pub struct PerPortCollectorLock {
    file: File,
    path: PathBuf,
}

impl PerPortCollectorLock {
    pub fn try_acquire(usage_dir: &Path, ls_port: u16) -> Result<Option<Self>, std::io::Error> {
        fs_safe::validate_path(usage_dir)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
        fs_safe::ensure_dir_no_symlink(usage_dir, 0o700)
            .map_err(|err| std::io::Error::other(err.to_string()))?;
        let lock_path = usage_dir.join(format!("ls-collector-{ls_port}.lock"));
        let (file, _meta) =
            fs_safe::open_verified_regular_file_0600(&lock_path, OpenRegularMode::ReadWriteCreate)
                .map_err(|err| std::io::Error::other(err.to_string()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                file,
                path: lock_path,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PerPortCollectorLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

struct LsCollectorInner {
    client: LsClient,
    sqlite_sink: Arc<SqliteUsageSink>,
    config: LsCollectorConfig,
    state: Mutex<CollectorState>,
    models_refresh_lock: Mutex<()>,
    step_semaphore: Arc<Semaphore>,
    dirty_notify: Notify,
}

#[derive(Clone)]
pub struct LsCollectorHandle {
    inner: Arc<LsCollectorInner>,
    holds_writer_lock: bool,
}

impl std::fmt::Debug for LsCollectorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LsCollectorHandle")
            .field("endpoint", self.inner.client.endpoint())
            .field("holds_writer_lock", &self.holds_writer_lock)
            .finish_non_exhaustive()
    }
}

/// Spawns `LsCollector` from `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN`.
///
/// Returns `None` cleanly when LS env vars are absent or invalid (standalone `agy` CLI
/// or detached daemon), never logging any secret.
pub fn spawn_ls_collector_from_env(
    sqlite_sink: Arc<SqliteUsageSink>,
    shutdown_rx: watch::Receiver<bool>,
) -> Option<LsCollectorHandle> {
    spawn_ls_collector_from_env_with_catalog(sqlite_sink, None, shutdown_rx)
}

pub fn spawn_ls_collector_from_env_with_catalog(
    sqlite_sink: Arc<SqliteUsageSink>,
    upstream_catalog: Option<Arc<UpstreamModelCatalog>>,
    shutdown_rx: watch::Receiver<bool>,
) -> Option<LsCollectorHandle> {
    match LsClient::from_env() {
        Ok(Some(client)) => Some(spawn_ls_collector_with_catalog(
            client,
            sqlite_sink,
            LsCollectorConfig {
                agy_summaries_db: companion_core::default_agy_summaries_db(),
                ..LsCollectorConfig::default()
            },
            upstream_catalog,
            shutdown_rx,
        )),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "Antigravity LS telemetry disabled due to invalid LS environment configuration"
            );
            None
        }
    }
}

/// Spawns a per-window `LsCollector` background task and returns its shared `LsCollectorHandle`.
pub fn spawn_ls_collector(
    client: LsClient,
    sqlite_sink: Arc<SqliteUsageSink>,
    config: LsCollectorConfig,
    shutdown_rx: watch::Receiver<bool>,
) -> LsCollectorHandle {
    spawn_ls_collector_with_catalog(client, sqlite_sink, config, None, shutdown_rx)
}

pub fn spawn_ls_collector_with_catalog(
    client: LsClient,
    sqlite_sink: Arc<SqliteUsageSink>,
    config: LsCollectorConfig,
    upstream_catalog: Option<Arc<UpstreamModelCatalog>>,
    shutdown_rx: watch::Receiver<bool>,
) -> LsCollectorHandle {
    let ls_port = client.endpoint().port();
    let writer_lock = match PerPortCollectorLock::try_acquire(sqlite_sink.usage_dir(), ls_port) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            tracing::info!(
                ls_port,
                "another agy-companion sidecar holds LS writer lock; running in Monitor-only hydration mode"
            );
            None
        }
        Err(err) => {
            tracing::warn!(
                ls_port,
                error = %err,
                "failed to acquire per-port LS collector lock; running in Monitor-only hydration mode"
            );
            None
        }
    };
    let holds_writer_lock = writer_lock.is_some();

    let initial_watermarks = match sqlite_sink.load_all_watermarks() {
        Ok(wms) => wms,
        Err(err) => {
            tracing::warn!(error = %err, "failed to load persisted LS watermarks at startup");
            Vec::new()
        }
    };

    let initial_observed_models = match sqlite_sink.load_all_observed_models() {
        Ok(models) => models,
        Err(err) => {
            tracing::warn!(error = %err, "failed to load persisted observed models at startup");
            Vec::new()
        }
    };

    let cutoff = (Utc::now() - chrono::Duration::days(config.watermark_retention_days))
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    if let Err(err) = sqlite_sink.prune_stale_watermarks(&cutoff) {
        tracing::debug!(error = %err, "failed to prune stale LS watermarks at startup");
    }

    if holds_writer_lock && let Some(ref summaries_db) = config.agy_summaries_db {
        match sqlite_sink.backfill_agy_projects_from_summaries_db(summaries_db) {
            Ok(updated) if updated > 0 => {
                tracing::info!(
                    updated,
                    "backfilled historical Antigravity projects from conversation_summaries.db"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "failed to backfill Antigravity projects from conversation_summaries.db"
                );
            }
        }
    }

    let inner = Arc::new(LsCollectorInner {
        client,
        sqlite_sink,
        step_semaphore: Arc::new(Semaphore::new(config.max_in_flight_steps.max(1))),
        config,
        state: Mutex::new(CollectorState::new(
            Utc::now(),
            initial_watermarks,
            initial_observed_models,
            upstream_catalog,
        )),
        models_refresh_lock: Mutex::new(()),
        dirty_notify: Notify::new(),
    });

    let handle = LsCollectorHandle {
        inner: Arc::clone(&inner),
        holds_writer_lock,
    };

    if holds_writer_lock {
        let bg_inner = Arc::clone(&inner);
        tokio::spawn(async move {
            let _lock_guard = writer_lock;
            run_background_collector(bg_inner, shutdown_rx).await;
        });
    } else {
        // Non-lock-holder still warms the model catalog once for on-demand Monitor hydration.
        let warm_inner = Arc::clone(&inner);
        tokio::spawn(async move {
            let _ = refresh_catalog(&warm_inner, false).await;
        });
    }

    handle
}

impl LsCollectorHandle {
    pub fn ls_client(&self) -> &LsClient {
        &self.inner.client
    }

    pub fn holds_writer_lock(&self) -> bool {
        self.holds_writer_lock
    }

    pub async fn is_active(&self) -> bool {
        let guard = self.inner.state.lock().await;
        guard.is_active(Instant::now())
    }

    /// Returns `(ls_connected, latest_ls_models)`, hydrating cold or `> 30s`-stale
    /// `GetCascadeModelConfigData` catalogs under a single-flight lock bounded by `timeout`.
    pub async fn ro_models_snapshot(&self, timeout: Duration) -> (bool, Vec<SidecarRoModelEntry>) {
        {
            let guard = self.inner.state.lock().await;
            if !guard.is_active(Instant::now()) {
                return (false, Vec::new());
            }
            let now_ms = catalog::current_epoch_ms();
            if guard
                .catalog
                .models_snapshot_is_fresh(LS_SNAPSHOT_MODELS_TTL, now_ms)
            {
                return (true, guard.catalog.latest_ls_models().to_vec());
            }
        }

        let inner = &self.inner;
        let _ = tokio::time::timeout(timeout, async {
            let _flight = inner.models_refresh_lock.lock().await;
            let should_refresh = {
                let guard = inner.state.lock().await;
                if !guard.is_active(Instant::now()) {
                    return;
                }
                let now_ms = catalog::current_epoch_ms();
                !guard
                    .catalog
                    .models_snapshot_is_fresh(LS_SNAPSHOT_MODELS_TTL, now_ms)
            };
            if should_refresh {
                let _ = refresh_catalog(inner, false).await;
            }
        })
        .await;

        let guard = self.inner.state.lock().await;
        if !guard.is_active(Instant::now()) {
            return (false, Vec::new());
        }
        (true, guard.catalog.latest_ls_models().to_vec())
    }

    /// Builds a unified `StatsSnapshot` for the focused `conversation_id` (plus up to 32
    /// most-recent descendants when focused on a root cascade):
    /// - `usage`, `recent_calls`, and `max_context_tokens` are scoped strictly to the focused
    ///   cascade (or non-subagent root cascades when `conversation_id` is `None`, falling back to
    ///   all cached cascades if only sub-agent folds exist).
    /// - `by_model` rolls up the focused cascade and its descendants (or all cached cascades when
    ///   unfiltered) so overall usage by model includes both Main and Sub-agents.
    ///
    /// Returns `None` when the collector is unauthenticated or circuit-broken so callers
    /// fail open cleanly to `:24141/api/stats`.
    pub async fn session_stats(&self, conversation_id: Option<&str>) -> Option<StatsSnapshot> {
        {
            let guard = self.inner.state.lock().await;
            if !guard.is_active(Instant::now()) {
                return None;
            }
        }

        // Ensure model catalog has been fetched at least once (also surfaces discovery/catalog auth errors).
        if !self.inner.state.lock().await.catalog.has_loaded() {
            let _ = refresh_catalog(&self.inner, false).await;
            let guard = self.inner.state.lock().await;
            if !guard.is_active(Instant::now()) {
                return None;
            }
        }

        let focused = conversation_id.and_then(sanitize_conversation_id);
        let Some(focused_cid) = focused else {
            let guard = self.inner.state.lock().await;
            if !guard.is_active(Instant::now()) {
                return None;
            }
            let all_folds: Vec<&CascadeFoldState> = guard.monitor_cache.values().collect();
            let root_folds: Vec<&CascadeFoldState> = guard
                .monitor_cache
                .iter()
                .filter(|(cid, _)| !guard.is_subagent_cascade(cid))
                .map(|(_, fold)| fold)
                .collect();
            let primary_folds = if root_folds.is_empty() {
                &all_folds
            } else {
                &root_folds
            };
            let mut snap = merge_cascade_folds(primary_folds);
            snap.max_context_tokens = None;
            return Some(snap);
        };

        // Inactive or circuit-broken collectors must not issue RPCs per poll: check before
        // hydrating, not only after.
        if !self.inner.state.lock().await.is_active(Instant::now()) {
            return None;
        }

        // Exactly one cascade: the conversation the panel is showing. Descendants are not
        // hydrated or summed here any more — their totals come from `usage.db`, which is
        // what stops a fresh fold from under-reporting a 32-deep session.
        if let Err(LsError::Unauthenticated { .. }) =
            hydrate_cascade_for_monitor(&self.inner, &focused_cid, true).await
        {
            return None;
        }

        let guard = self.inner.state.lock().await;
        if !guard.is_active(Instant::now()) {
            return None;
        }
        let primary_folds: Vec<&CascadeFoldState> =
            guard.monitor_cache.get(&focused_cid).into_iter().collect();
        let mut snap = merge_cascade_folds(&primary_folds);
        snap.max_context_tokens = guard.monitor_cache.get(&focused_cid).and_then(|fold| {
            fold.max_context_tokens.or_else(|| {
                fold.recent_calls.back().and_then(|call| {
                    guard
                        .observed_compaction_limits
                        .get(&(call.provider.clone(), call.model.clone()))
                        .copied()
                })
            })
        });
        Some(snap)
    }
}
