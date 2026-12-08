use std::path::PathBuf;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use companion_core::{
    OpenRouterCallCostRecord, OpenRouterModelPriceRecord, OpenRouterQuotaStore, sanitize_model_id,
};
use companion_providers::{ObservedCallCost, OpenRouterCatalogPriceObserver, UsageCostObserver};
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
/// onto a bounded `mpsc` queue drained by a lazy `spawn_blocking` SQLite writer.
#[derive(Clone, Debug)]
pub(super) struct OpenRouterQuotaPublisher {
    tx: mpsc::Sender<OpenRouterQuotaEvent>,
}

impl OpenRouterQuotaPublisher {
    pub(super) fn new(tx: mpsc::Sender<OpenRouterQuotaEvent>) -> Self {
        Self { tx }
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
        if let Err(err) = self
            .tx
            .try_send(OpenRouterQuotaEvent::CatalogPrices(prices))
        {
            tracing::debug!(error = %err, "OpenRouter catalog price queue full or closed; dropping batch");
        }
    }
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
}
