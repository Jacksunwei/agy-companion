use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use companion_core::CodexRateLimitObservation;
use companion_core::codex_quota::CodexQuotaStore;
use tokio::{sync::mpsc, task::JoinHandle};

pub(super) const QUEUE_CAPACITY: usize = 32;
pub(super) const DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

pub(super) async fn start_writer(
    usage_dir: PathBuf,
    mut observations: mpsc::Receiver<CodexRateLimitObservation>,
) -> Option<JoinHandle<()>> {
    let opened =
        tokio::task::spawn_blocking(move || CodexQuotaStore::new(usage_dir)?.start_writer()).await;
    let writer = match opened {
        Ok(Ok(writer)) => Arc::new(writer),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "Codex quota cache unavailable; continuing without it");
            return None;
        }
        Err(err) => {
            tracing::warn!(error = %err, "Codex quota cache writer initialization failed");
            return None;
        }
    };

    Some(tokio::spawn(async move {
        while let Some(observation) = observations.recv().await {
            let writer = Arc::clone(&writer);
            match tokio::task::spawn_blocking(move || writer.record(&observation)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::debug!(error = %err, "Codex quota observation not cached"),
                Err(err) => {
                    tracing::warn!(error = %err, "Codex quota writer task failed");
                    return;
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use companion_core::{CodexRateLimitWindow, CodexRateLimitsSnapshot, CodexSignInBinding};
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn quota_writer_drains_observations_when_proxy_drops_its_publishers() {
        let temp = TempDir::new().unwrap();
        let usage_dir = temp.path().join("usage");
        let store = CodexQuotaStore::new(usage_dir.clone()).unwrap();
        let binding = CodexSignInBinding::new_random();
        let (publisher, observations) = mpsc::channel(1);
        let writer = start_writer(usage_dir, observations)
            .await
            .expect("writable cache should start a writer");
        assert!(store.read(binding).unwrap().is_none());

        publisher
            .try_send(CodexRateLimitObservation {
                binding,
                dispatch_seq: 1,
                limits: CodexRateLimitsSnapshot {
                    five_hour: None,
                    weekly: Some(CodexRateLimitWindow {
                        used_percent: 42.0,
                        resets_at: None,
                        observed_at_ms: 1_800_000_000_000,
                    }),
                },
            })
            .unwrap();
        drop(publisher);
        writer.await.unwrap();

        let limits = store.read(binding).unwrap().expect("persisted observation");
        assert_eq!(limits.weekly.unwrap().used_percent, 42.0);
    }

    #[tokio::test]
    async fn unavailable_quota_cache_disables_only_observation_queue() {
        let temp = TempDir::new().unwrap();
        let usage_dir = temp.path().join("not-a-directory");
        std::fs::write(&usage_dir, "sentinel").unwrap();
        let (publisher, observations) = mpsc::channel(1);

        assert!(start_writer(usage_dir, observations).await.is_none());
        assert!(publisher.is_closed());
    }
}
