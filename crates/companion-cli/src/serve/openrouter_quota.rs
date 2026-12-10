use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use companion_core::fs_safe::{FileStamp, append_os_suffix, inspect_file_stamp};
use companion_core::{
    OPENROUTER_QUOTA_DB_FILENAME, OpenRouterCallCostRecord, OpenRouterModelPriceRecord,
    OpenRouterQuotaStore, sanitize_model_id,
};
use companion_providers::{ObservedCallCost, OpenRouterCatalogPriceObserver, UsageCostObserver};
use companion_proxy::{OpenRouterMetadataCache, OpenRouterMetadataLoader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub(super) const QUEUE_CAPACITY: usize = 64;
pub(super) const DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub(super) enum OpenRouterQuotaEvent {
    CallCost(OpenRouterCallCostRecord),
    CatalogPrices(Vec<OpenRouterModelPriceRecord>),
}

/// Non-blocking observer bridging `companion-providers` OpenRouter call costs and catalog prices
/// onto a bounded `mpsc` queue drained by a lazy `spawn_blocking` SQLite writer, while updating
/// the proxy's in-memory metadata cache synchronously before enqueueing disk writes.
#[derive(Clone)]
pub(super) struct OpenRouterQuotaPublisher {
    tx: mpsc::Sender<OpenRouterQuotaEvent>,
    metadata_cache: Option<OpenRouterMetadataCache>,
}

impl std::fmt::Debug for OpenRouterQuotaPublisher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenRouterQuotaPublisher")
            .field("has_metadata_cache", &self.metadata_cache.is_some())
            .finish()
    }
}

impl OpenRouterQuotaPublisher {
    pub(super) fn new(tx: mpsc::Sender<OpenRouterQuotaEvent>) -> Self {
        Self {
            tx,
            metadata_cache: None,
        }
    }

    pub(super) fn with_metadata_cache(mut self, cache: OpenRouterMetadataCache) -> Self {
        self.metadata_cache = Some(cache);
        self
    }
}

impl UsageCostObserver for OpenRouterQuotaPublisher {
    fn on_call_usage(&self, observed: ObservedCallCost) {
        let Some(response_id) = observed
            .response_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            tracing::debug!("skipping OpenRouter call cost record without response_id");
            return;
        };

        let raw_model = if !observed.canonical_model.trim().is_empty() {
            observed.canonical_model.as_str()
        } else {
            observed.upstream_model.as_str()
        };
        let record = OpenRouterCallCostRecord {
            response_id: response_id.to_string(),
            timestamp_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            model: sanitize_model_id(raw_model),
            prompt_tokens: observed.prompt_tokens,
            completion_tokens: observed.completion_tokens,
            cached_tokens: observed.cached_tokens,
            cache_write_tokens: observed.cache_write_tokens,
            reasoning_tokens: observed.reasoning_tokens,
            cost_usd: observed.cost_usd,
            upstream_inference_cost_usd: observed.upstream_inference_cost_usd,
            is_byok: observed.is_byok,
        };

        if let Err(err) = self.tx.try_send(OpenRouterQuotaEvent::CallCost(record)) {
            tracing::debug!(error = %err, "OpenRouter call cost queue full or closed; dropping observation");
        }
    }
}

impl OpenRouterCatalogPriceObserver for OpenRouterQuotaPublisher {
    fn on_catalog_prices(&self, prices: Vec<OpenRouterModelPriceRecord>) {
        if prices.is_empty() {
            return;
        }
        if let Some(ref cache) = self.metadata_cache {
            let mut guard = cache.write().unwrap_or_else(|e| e.into_inner());
            for record in &prices {
                guard.insert(record.model_id.clone(), record.clone());
            }
        }
        if let Err(err) = self
            .tx
            .try_send(OpenRouterQuotaEvent::CatalogPrices(prices))
        {
            tracing::debug!(error = %err, "OpenRouter catalog price queue full or closed; dropping batch");
        }
    }
}

/// Seeds `cache` at proxy startup ONLY when `openrouter-quota.db` already exists on disk.
///
/// Strictly preserves the S6 dormant-DB invariant: never creates `usage_dir` or
/// `openrouter-quota.db` when OpenRouter is unconfigured.
pub(super) async fn seed_metadata_cache_if_db_exists(
    usage_dir: PathBuf,
    cache: OpenRouterMetadataCache,
) {
    let db_path = usage_dir.join(OPENROUTER_QUOTA_DB_FILENAME);
    if !db_path.exists() {
        return;
    }
    let loaded = tokio::task::spawn_blocking(move || {
        let store = OpenRouterQuotaStore::new(usage_dir)?;
        store.load_all_model_prices()
    })
    .await;
    match loaded {
        Ok(Ok(records)) if !records.is_empty() => {
            let mut guard = cache.write().unwrap_or_else(|e| e.into_inner());
            for record in records {
                guard.insert(record.model_id.clone(), record);
            }
        }
        Ok(Ok(_)) => {}
        Ok(Err(err)) => {
            tracing::debug!(
                error = %err,
                "failed to seed OpenRouter metadata cache from openrouter-quota.db; continuing"
            );
        }
        Err(err) => {
            tracing::debug!(
                error = %err,
                "OpenRouter metadata cache startup seed task failed; continuing"
            );
        }
    }
}

/// Builds an mtime-gated cross-process [`OpenRouterMetadataLoader`] backed by
/// [`OpenRouterQuotaStore::load_all_model_prices`] (`open_ro_if_exists`).
///
/// Used by `bootstrap` proxy daemons when a separate `--adopt-running` sidecar UI process
/// refreshes `/api/v1/models` into `openrouter-quota.db`. Never creates `openrouter-quota.db`.
pub(super) fn build_mtime_gated_metadata_loader(usage_dir: PathBuf) -> OpenRouterMetadataLoader {
    let db_path = usage_dir.join(OPENROUTER_QUOTA_DB_FILENAME);
    let wal_path = append_os_suffix(&db_path, "-wal");
    let last_stamps: Arc<Mutex<Option<(FileStamp, FileStamp)>>> = Arc::new(Mutex::new(None));

    Arc::new(move || {
        let db_stamp = inspect_file_stamp(&db_path);
        if !matches!(db_stamp, FileStamp::Present { .. }) {
            return None;
        }
        let wal_stamp = inspect_file_stamp(&wal_path);
        let current = (db_stamp, wal_stamp);
        {
            let guard = last_stamps.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref() == Some(&current) {
                return None;
            }
        }
        match OpenRouterQuotaStore::new(&usage_dir).and_then(|store| store.load_all_model_prices())
        {
            Ok(records) => {
                let mut guard = last_stamps.lock().unwrap_or_else(|e| e.into_inner());
                *guard = Some(current);
                Some(records)
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "cross-process OpenRouter metadata reload failed; retaining existing cache"
                );
                None
            }
        }
    })
}

/// Spawns a lazy background writer for `openrouter-quota.db`.
///
/// Crucially, this does NOT touch disk or create `openrouter-quota.db` on startup: if OpenRouter
/// is unconfigured and zero events ever arrive, the task simply waits until the sender drops and
/// exits cleanly without creating any database file.
pub(super) fn start_writer(
    usage_dir: PathBuf,
    mut events: mpsc::Receiver<OpenRouterQuotaEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut store: Option<OpenRouterQuotaStore> = None;
        while let Some(event) = events.recv().await {
            let active_store = match store.as_ref() {
                Some(existing) => existing.clone(),
                None => {
                    let dir = usage_dir.clone();
                    match tokio::task::spawn_blocking(move || OpenRouterQuotaStore::new(dir)).await
                    {
                        Ok(Ok(opened)) => {
                            store = Some(opened.clone());
                            opened
                        }
                        Ok(Err(err)) => {
                            tracing::warn!(
                                error = %err,
                                "OpenRouter quota cache unavailable; continuing without it"
                            );
                            return;
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "OpenRouter quota cache initialization task failed"
                            );
                            return;
                        }
                    }
                }
            };

            let write_result = tokio::task::spawn_blocking(move || match event {
                OpenRouterQuotaEvent::CallCost(record) => active_store.insert_call_cost(&record),
                OpenRouterQuotaEvent::CatalogPrices(prices) => {
                    active_store.upsert_model_prices(&prices)
                }
            })
            .await;

            match write_result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::debug!(error = %err, "OpenRouter quota event not cached");
                }
                Err(err) => {
                    tracing::warn!(error = %err, "OpenRouter quota writer task failed");
                    return;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use companion_core::OPENROUTER_QUOTA_DB_FILENAME;
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn writer_is_dormant_and_does_not_create_db_without_events() {
        let temp = TempDir::new().expect("tempdir");
        let usage_dir = temp.path().join("usage");
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let publisher = OpenRouterQuotaPublisher::new(tx);
        let writer = start_writer(usage_dir.clone(), rx);

        // Missing response_id is ignored and must not create the DB either.
        publisher.on_call_usage(ObservedCallCost {
            response_id: None,
            upstream_model: "anthropic/claude-sonnet-4.6".to_string(),
            canonical_model: "anthropic/claude-sonnet-4.6".to_string(),
            prompt_tokens: 100,
            completion_tokens: 50,
            cached_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: Some(0.001),
            upstream_inference_cost_usd: None,
            is_byok: false,
        });
        publisher.on_catalog_prices(Vec::new());

        drop(publisher);
        writer.await.expect("writer join");

        assert!(
            !usage_dir.join(OPENROUTER_QUOTA_DB_FILENAME).exists(),
            "openrouter-quota.db must stay dormant when no valid OpenRouter events arrive"
        );
    }

    #[tokio::test]
    async fn writer_drains_call_costs_and_catalog_prices_on_shutdown() {
        let temp = TempDir::new().expect("tempdir");
        let usage_dir = temp.path().join("usage");
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let publisher = OpenRouterQuotaPublisher::new(tx);
        let writer = start_writer(usage_dir.clone(), rx);

        publisher.on_call_usage(ObservedCallCost {
            response_id: Some("gen-or-direct-1".to_string()),
            upstream_model: "anthropic/claude-sonnet-4.6".to_string(),
            canonical_model: "anthropic/claude-sonnet-4.6".to_string(),
            prompt_tokens: 1200,
            completion_tokens: 340,
            cached_tokens: 200,
            cache_write_tokens: 100,
            reasoning_tokens: 40,
            cost_usd: Some(0.0042),
            upstream_inference_cost_usd: None,
            is_byok: false,
        });
        publisher.on_call_usage(ObservedCallCost {
            response_id: Some("gen-or-byok-2".to_string()),
            upstream_model: "openai/gpt-5.4".to_string(),
            canonical_model: "openai/gpt-5.4".to_string(),
            prompt_tokens: 500,
            completion_tokens: 150,
            cached_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 20,
            cost_usd: Some(0.0001),
            upstream_inference_cost_usd: Some(0.0025),
            is_byok: true,
        });
        publisher.on_catalog_prices(vec![OpenRouterModelPriceRecord {
            model_id: "anthropic/claude-sonnet-4.6".to_string(),
            display_name: "Claude Sonnet 4.6".to_string(),
            context_length: Some(200_000),
            max_output_tokens: Some(32_768),
            prompt_usd_per_token: Some(0.000003),
            completion_usd_per_token: Some(0.000015),
            cache_read_usd_per_token: Some(0.0000003),
            cache_write_usd_per_token: Some(0.00000375),
            request_usd: None,
            image_usd: None,
            supports_reasoning: true,
            supports_vision: true,
            supports_tools: true,
            updated_at_ms: 1_800_000_000_000,
        }]);

        drop(publisher);
        writer.await.expect("writer join");

        let store = OpenRouterQuotaStore::new(usage_dir).expect("store");
        let direct = store
            .load_call_cost_by_response_id("gen-or-direct-1")
            .expect("load direct")
            .expect("direct row");
        assert_eq!(direct.model, "anthropic/claude-sonnet-4.6");
        assert_eq!(direct.prompt_tokens, 1200);
        assert_eq!(direct.completion_tokens, 340);
        assert_eq!(direct.cached_tokens, 200);
        assert_eq!(direct.cache_write_tokens, 100);
        assert_eq!(direct.reasoning_tokens, 40);
        assert_eq!(direct.cost_usd, Some(0.0042));
        assert_eq!(direct.upstream_inference_cost_usd, None);
        assert!(!direct.is_byok);

        let byok = store
            .load_call_cost_by_response_id("gen-or-byok-2")
            .expect("load byok")
            .expect("byok row");
        assert_eq!(byok.model, "openai/gpt-5.4");
        assert_eq!(byok.cost_usd, Some(0.0001));
        assert_eq!(byok.upstream_inference_cost_usd, Some(0.0025));
        assert!(byok.is_byok);

        let price = store
            .load_model_price("anthropic/claude-sonnet-4.6")
            .expect("load price")
            .expect("price row");
        assert_eq!(price.prompt_usd_per_token, Some(0.000003));
        assert_eq!(price.completion_usd_per_token, Some(0.000015));
    }

    #[tokio::test]
    async fn unavailable_usage_dir_disables_writer_without_panic() {
        let temp = TempDir::new().expect("tempdir");
        let usage_dir = temp.path().join("not-a-directory");
        std::fs::write(&usage_dir, "sentinel").expect("write sentinel");
        let (tx, rx) = mpsc::channel(1);
        let publisher = OpenRouterQuotaPublisher::new(tx);
        let writer = start_writer(usage_dir, rx);

        publisher.on_call_usage(ObservedCallCost {
            response_id: Some("gen-or-err-1".to_string()),
            upstream_model: "openai/gpt-5.4".to_string(),
            canonical_model: "openai/gpt-5.4".to_string(),
            prompt_tokens: 10,
            completion_tokens: 5,
            cached_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: Some(0.0001),
            upstream_inference_cost_usd: None,
            is_byok: false,
        });

        writer.await.expect("writer exits cleanly");
        assert!(publisher.tx.is_closed());
    }

    #[test]
    fn publisher_updates_in_memory_metadata_cache_before_channel_send() {
        use std::collections::HashMap;
        use std::sync::RwLock;

        let (tx, rx) = mpsc::channel(1);
        // Drop receiver so try_send fails — in-memory cache must STILL be updated before send.
        drop(rx);
        let cache: OpenRouterMetadataCache = Arc::new(RwLock::new(HashMap::new()));
        let publisher = OpenRouterQuotaPublisher::new(tx).with_metadata_cache(Arc::clone(&cache));

        publisher.on_catalog_prices(vec![OpenRouterModelPriceRecord {
            model_id: "x-ai/grok-4-vision".to_string(),
            display_name: "Grok 4 Vision".to_string(),
            context_length: Some(262_144),
            max_output_tokens: Some(65_536),
            prompt_usd_per_token: Some(0.000003),
            completion_usd_per_token: Some(0.000015),
            cache_read_usd_per_token: None,
            cache_write_usd_per_token: None,
            request_usd: None,
            image_usd: None,
            supports_reasoning: true,
            supports_vision: true,
            supports_tools: true,
            updated_at_ms: 1_800_000_000_000,
        }]);

        let guard = cache.read().unwrap();
        let rec = guard
            .get("x-ai/grok-4-vision")
            .expect("metadata cache must update synchronously before channel send");
        assert!(rec.supports_vision);
        assert!(rec.supports_reasoning);
        assert_eq!(rec.context_length, Some(262_144));
    }

    #[tokio::test]
    async fn startup_seed_and_mtime_gated_loader_preserve_dormant_db_and_reload_on_change() {
        use std::collections::HashMap;
        use std::sync::RwLock;

        let temp = TempDir::new().expect("tempdir");
        let usage_dir = temp.path().join("usage");
        let cache: OpenRouterMetadataCache = Arc::new(RwLock::new(HashMap::new()));
        let loader = build_mtime_gated_metadata_loader(usage_dir.clone());

        // 1. Dormant when DB absent: neither seed nor loader creates usage_dir or DB.
        seed_metadata_cache_if_db_exists(usage_dir.clone(), Arc::clone(&cache)).await;
        assert!(cache.read().unwrap().is_empty());
        assert!(loader().is_none());
        assert!(
            !usage_dir.exists(),
            "startup seed and cross-process loader must never create usage_dir or openrouter-quota.db"
        );

        // 2. Write a record via OpenRouterQuotaStore (simulating separate --adopt-running UI process).
        let store = OpenRouterQuotaStore::new(&usage_dir).expect("store");
        let rec1 = OpenRouterModelPriceRecord {
            model_id: "meta-llama/llama-4-vision".to_string(),
            display_name: "Llama 4 Vision".to_string(),
            context_length: Some(131_072),
            max_output_tokens: Some(32_768),
            prompt_usd_per_token: Some(0.000001),
            completion_usd_per_token: Some(0.000002),
            cache_read_usd_per_token: None,
            cache_write_usd_per_token: None,
            request_usd: None,
            image_usd: None,
            supports_reasoning: false,
            supports_vision: true,
            supports_tools: true,
            updated_at_ms: 1_800_000_000_000,
        };
        store.upsert_model_prices(&[rec1]).expect("upsert 1");

        // Startup seed populates cache when DB exists.
        seed_metadata_cache_if_db_exists(usage_dir.clone(), Arc::clone(&cache)).await;
        assert!(
            cache
                .read()
                .unwrap()
                .contains_key("meta-llama/llama-4-vision")
        );

        // Loader reads once, then returns None when DB & WAL FileStamps are unchanged.
        let loaded1 = loader().expect("first cross-process load");
        assert_eq!(loaded1.len(), 1);
        assert_eq!(loaded1[0].model_id, "meta-llama/llama-4-vision");
        assert!(
            loader().is_none(),
            "mtime-gated loader must skip SQLite read when DB & WAL stamps are unchanged"
        );

        // 3. Subsequent write updates WAL/DB -> loader detects stamp change and reloads.
        let rec2 = OpenRouterModelPriceRecord {
            model_id: "xiaomi/mimo-v2.6-pro".to_string(),
            display_name: "MiMo V2.6 Pro".to_string(),
            context_length: Some(262_144),
            max_output_tokens: Some(65_536),
            prompt_usd_per_token: Some(0.0000005),
            completion_usd_per_token: Some(0.0000015),
            cache_read_usd_per_token: None,
            cache_write_usd_per_token: None,
            request_usd: None,
            image_usd: None,
            supports_reasoning: true,
            supports_vision: true,
            supports_tools: true,
            updated_at_ms: 1_800_000_010_000,
        };
        store.upsert_model_prices(&[rec2]).expect("upsert 2");
        let loaded2 = loader().expect("reloaded after DB/WAL mutation");
        assert_eq!(loaded2.len(), 2);
        assert!(loaded2.iter().any(|r| r.model_id == "xiaomi/mimo-v2.6-pro"));
    }
}
