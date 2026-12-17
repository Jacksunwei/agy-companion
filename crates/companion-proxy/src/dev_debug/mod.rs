use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use companion_core::dev_debug::{
    CapturedHttpBody, CapturedHttpRequest, CapturedHttpResponse, DEBUG_CAPTURE_SCHEMA_VERSION,
    DEBUG_METADATA_BODY_OMITTED_REASON, DEFAULT_DEBUG_TTL_SECS, DebugCacheStore,
    DebugCaptureRecord, DebugConfig, DebugServerMetadata, MAX_DEBUG_CONFIG_FILE_BYTES,
    cleanup_expired_now, redact_headers, redact_secret_patterns,
};
use companion_core::fs_safe::{inspect_file_stamp, read_verified_bytes_for_stamp};
use companion_core::{CoreError, FileStamp, FsError, RejectedReason, validate_path};
use companion_providers::ProviderError;
use companion_providers::dev_debug::{UpstreamDebugRecorder, header_map_pairs};
use futures_util::Stream;
use http::{HeaderMap, StatusCode, header};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

pub const DEFAULT_DEBUG_SWEEP_INTERVAL: Duration = Duration::from_secs(900);
pub const DEBUG_CAPTURE_CHANNEL_CAPACITY: usize = 64;
const WRITE_CLEANUP_THROTTLE: Duration = Duration::from_secs(60);
const RACY_CLEAN_WINDOW: Duration = Duration::from_secs(1);

#[derive(Clone)]
struct WatchedDebugState {
    value: DebugConfig,
    stamp: FileStamp,
    raw_bytes: Option<Vec<u8>>,
    checked_at: Instant,
    last_failed_stamp: Option<FileStamp>,
    last_failed_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileFastDecision {
    Cached,
    VerifySameStampBytes { match_failed_bytes: bool },
    NeedsReload,
}

#[derive(Clone)]
struct WatchedDebugBaseline {
    stamp: FileStamp,
    raw_bytes: Option<Vec<u8>>,
    last_failed_stamp: Option<FileStamp>,
    last_failed_bytes: Option<Vec<u8>>,
}

enum DebugConfigEvalOutcome {
    Unchanged {
        touch_checked_at: bool,
    },
    Missing {
        already_missing: bool,
    },
    SameBytesNewStamp {
        stamp: FileStamp,
    },
    Updated {
        value: DebugConfig,
        stamp: FileStamp,
        raw_bytes: Vec<u8>,
    },
    Failed {
        failed_stamp: FileStamp,
        failed_bytes: Option<Vec<u8>>,
    },
}

impl WatchedDebugState {
    fn new(
        value: DebugConfig,
        stamp: FileStamp,
        raw_bytes: Option<Vec<u8>>,
        last_failed_stamp: Option<FileStamp>,
        last_failed_bytes: Option<Vec<u8>>,
    ) -> Self {
        Self {
            value,
            stamp,
            raw_bytes,
            checked_at: Instant::now(),
            last_failed_stamp,
            last_failed_bytes,
        }
    }

    fn fast_check(&self, current_stamp: &FileStamp) -> FileFastDecision {
        let outside_racy_window = self.checked_at.elapsed() >= RACY_CLEAN_WINDOW;
        if *current_stamp == self.stamp {
            if outside_racy_window
                || matches!(
                    current_stamp,
                    FileStamp::Missing | FileStamp::Rejected(_) | FileStamp::Unreadable(_)
                )
            {
                return FileFastDecision::Cached;
            }
            return FileFastDecision::VerifySameStampBytes {
                match_failed_bytes: false,
            };
        }

        if self.last_failed_stamp.as_ref() == Some(current_stamp) {
            if outside_racy_window
                || matches!(
                    current_stamp,
                    FileStamp::Rejected(_) | FileStamp::Unreadable(_)
                )
            {
                return FileFastDecision::Cached;
            }
            return FileFastDecision::VerifySameStampBytes {
                match_failed_bytes: true,
            };
        }

        FileFastDecision::NeedsReload
    }

    fn matches_cached_bytes(
        &self,
        current_stamp: &FileStamp,
        bytes: &[u8],
        match_failed_bytes: bool,
    ) -> bool {
        if match_failed_bytes {
            self.last_failed_stamp.as_ref() == Some(current_stamp)
                && self.last_failed_bytes.as_deref() == Some(bytes)
        } else {
            self.stamp == *current_stamp && self.raw_bytes.as_deref() == Some(bytes)
        }
    }

    fn snapshot_baseline(&self) -> WatchedDebugBaseline {
        WatchedDebugBaseline {
            stamp: self.stamp.clone(),
            raw_bytes: self.raw_bytes.clone(),
            last_failed_stamp: self.last_failed_stamp.clone(),
            last_failed_bytes: self.last_failed_bytes.clone(),
        }
    }

    fn apply_outcome(&mut self, outcome: DebugConfigEvalOutcome) -> DebugConfig {
        match outcome {
            DebugConfigEvalOutcome::Unchanged { touch_checked_at } => {
                if touch_checked_at {
                    self.checked_at = Instant::now();
                }
            }
            DebugConfigEvalOutcome::Missing { already_missing } => {
                if !already_missing {
                    self.value = DebugConfig::default();
                    self.stamp = FileStamp::Missing;
                    self.raw_bytes = None;
                }
                self.last_failed_stamp = None;
                self.last_failed_bytes = None;
                self.checked_at = Instant::now();
            }
            DebugConfigEvalOutcome::SameBytesNewStamp { stamp } => {
                self.stamp = stamp;
                self.last_failed_stamp = None;
                self.last_failed_bytes = None;
                self.checked_at = Instant::now();
            }
            DebugConfigEvalOutcome::Updated {
                value,
                stamp,
                raw_bytes,
            } => {
                self.value = value;
                self.stamp = stamp;
                self.raw_bytes = Some(raw_bytes);
                self.last_failed_stamp = None;
                self.last_failed_bytes = None;
                self.checked_at = Instant::now();
            }
            DebugConfigEvalOutcome::Failed {
                failed_stamp,
                failed_bytes,
            } => {
                // Fail closed / fail safe: disable capture whenever debug.json is invalid,
                // symlinked, or non-regular, and clear cached valid bytes so restoring the
                // exact prior valid bytes triggers a full reload instead of SameBytesNewStamp.
                self.value = DebugConfig::default();
                self.stamp = FileStamp::Missing;
                self.raw_bytes = None;
                self.last_failed_stamp = Some(failed_stamp);
                self.last_failed_bytes = failed_bytes;
                self.checked_at = Instant::now();
            }
        }
        self.value.clone()
    }
}

struct DebugConfigWatcher {
    path: PathBuf,
    state: RwLock<WatchedDebugState>,
    reload_lock: tokio::sync::Mutex<()>,
}

impl DebugConfigWatcher {
    fn new(path: PathBuf) -> Result<Self, CoreError> {
        validate_path(&path)?;
        let initial_stamp = inspect_file_stamp(&path);
        let (value, stamp, raw_bytes, last_failed_stamp, last_failed_bytes) = match &initial_stamp {
            FileStamp::Missing => (DebugConfig::default(), FileStamp::Missing, None, None, None),
            FileStamp::Rejected(reason) => {
                tracing::warn!(
                    file = "debug.json",
                    reason = ?reason,
                    "ignoring rejected debug.json path; failing safe to disabled"
                );
                (
                    DebugConfig::default(),
                    FileStamp::Missing,
                    None,
                    Some(initial_stamp),
                    None,
                )
            }
            FileStamp::Unreadable(kind) => {
                tracing::warn!(
                    file = "debug.json",
                    error_kind = ?kind,
                    "failed to stat debug.json; failing safe to disabled"
                );
                (
                    DebugConfig::default(),
                    FileStamp::Missing,
                    None,
                    Some(initial_stamp),
                    None,
                )
            }
            FileStamp::Present { .. } => {
                match read_verified_bytes_for_stamp(
                    &path,
                    &initial_stamp,
                    MAX_DEBUG_CONFIG_FILE_BYTES,
                ) {
                    Ok(Some(bytes)) => match DebugConfig::from_json_bytes(&bytes, &path) {
                        Ok(cfg) => (cfg, initial_stamp, Some(bytes), None, None),
                        Err(err) => {
                            tracing::warn!(
                                file = "debug.json",
                                error = %err,
                                "failed to parse/validate debug.json; failing safe to disabled"
                            );
                            (
                                DebugConfig::default(),
                                FileStamp::Missing,
                                None,
                                Some(initial_stamp),
                                Some(bytes),
                            )
                        }
                    },
                    Ok(None) => (DebugConfig::default(), FileStamp::Missing, None, None, None),
                    Err(err) => {
                        tracing::warn!(
                            file = "debug.json",
                            error = %err,
                            "failed to read debug.json; failing safe to disabled"
                        );
                        (
                            DebugConfig::default(),
                            FileStamp::Missing,
                            None,
                            Some(initial_stamp),
                            None,
                        )
                    }
                }
            }
        };

        Ok(Self {
            path,
            state: RwLock::new(WatchedDebugState::new(
                value,
                stamp,
                raw_bytes,
                last_failed_stamp,
                last_failed_bytes,
            )),
            reload_lock: tokio::sync::Mutex::new(()),
        })
    }

    fn current_cached(&self) -> DebugConfig {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard.value.clone()
    }

    async fn current_config(&self) -> DebugConfig {
        let stat_path = self.path.clone();
        let current_stamp = match tokio::task::spawn_blocking(move || {
            inspect_file_stamp(&stat_path)
        })
        .await
        {
            Ok(stamp) => stamp,
            Err(err) => {
                tracing::warn!(error = %err, "debug.json stat task failed; failing safe to disabled");
                return DebugConfig::default();
            }
        };

        let decision = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            let decision = guard.fast_check(&current_stamp);
            if decision == FileFastDecision::Cached {
                return guard.value.clone();
            }
            decision
        };

        if let FileFastDecision::VerifySameStampBytes { match_failed_bytes } = decision {
            let verify_path = self.path.clone();
            let verify_stamp = current_stamp.clone();
            let verify_res = tokio::task::spawn_blocking(move || {
                read_verified_bytes_for_stamp(
                    &verify_path,
                    &verify_stamp,
                    MAX_DEBUG_CONFIG_FILE_BYTES,
                )
            })
            .await;

            if let Ok(Ok(Some(bytes))) = verify_res {
                let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
                if guard.matches_cached_bytes(&current_stamp, &bytes, match_failed_bytes) {
                    return guard.value.clone();
                }
            }
        }

        let _reload_guard = self.reload_lock.lock().await;
        let baseline = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard.snapshot_baseline()
        };
        let reload_path = self.path.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            evaluate_debug_config_reload(&reload_path, &baseline)
        })
        .await;

        match outcome {
            Ok(outcome) => {
                let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
                guard.apply_outcome(outcome)
            }
            Err(err) => {
                tracing::warn!(error = %err, "debug.json reload task failed; failing safe to disabled");
                DebugConfig::default()
            }
        }
    }
}

fn failed_with_warn(
    baseline: &WatchedDebugBaseline,
    failed_stamp: FileStamp,
    warn: impl FnOnce(),
) -> DebugConfigEvalOutcome {
    if baseline.last_failed_stamp.as_ref() != Some(&failed_stamp) {
        warn();
    }
    DebugConfigEvalOutcome::Failed {
        failed_stamp,
        failed_bytes: None,
    }
}

fn evaluate_debug_config_reload(
    path: &Path,
    baseline: &WatchedDebugBaseline,
) -> DebugConfigEvalOutcome {
    let current_stamp = inspect_file_stamp(path);
    match current_stamp {
        FileStamp::Missing => DebugConfigEvalOutcome::Missing {
            already_missing: baseline.stamp == FileStamp::Missing,
        },
        FileStamp::Rejected(reason) => {
            failed_with_warn(baseline, FileStamp::Rejected(reason), || {
                tracing::warn!(
                    file = "debug.json",
                    reason = ?reason,
                    "ignoring rejected debug.json path; failing safe to disabled"
                );
            })
        }
        FileStamp::Unreadable(kind) => failed_with_warn(baseline, current_stamp, || {
            tracing::warn!(
                file = "debug.json",
                error_kind = ?kind,
                "failed to stat debug.json during hot-reload; failing safe to disabled"
            );
        }),
        FileStamp::Present { .. } => {
            let bytes = match read_verified_bytes_for_stamp(
                path,
                &current_stamp,
                MAX_DEBUG_CONFIG_FILE_BYTES,
            ) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    return DebugConfigEvalOutcome::Missing {
                        already_missing: baseline.stamp == FileStamp::Missing,
                    };
                }
                Err(FsError::SizeLimitExceeded { .. }) => {
                    return failed_with_warn(baseline, current_stamp, || {
                        tracing::warn!(
                            file = "debug.json",
                            max_bytes = MAX_DEBUG_CONFIG_FILE_BYTES,
                            "ignoring oversized debug.json; failing safe to disabled"
                        );
                    });
                }
                Err(FsError::SymlinkRejected { .. }) => {
                    return failed_with_warn(
                        baseline,
                        FileStamp::Rejected(RejectedReason::Symlink),
                        || {
                            tracing::warn!(
                                file = "debug.json",
                                reason = ?RejectedReason::Symlink,
                                "ignoring symlinked debug.json; failing safe to disabled"
                            );
                        },
                    );
                }
                Err(FsError::NotRegularFile { .. } | FsError::NotDirectory { .. }) => {
                    return failed_with_warn(
                        baseline,
                        FileStamp::Rejected(RejectedReason::NotRegularFile),
                        || {
                            tracing::warn!(
                                file = "debug.json",
                                reason = ?RejectedReason::NotRegularFile,
                                "ignoring non-regular debug.json; failing safe to disabled"
                            );
                        },
                    );
                }
                Err(FsError::ConcurrentModification { .. }) => {
                    tracing::warn!(
                        file = "debug.json",
                        "debug.json changed concurrently during reload; retaining state"
                    );
                    return DebugConfigEvalOutcome::Unchanged {
                        touch_checked_at: true,
                    };
                }
                Err(err) => {
                    return failed_with_warn(baseline, current_stamp, || {
                        tracing::warn!(
                            file = "debug.json",
                            error = %err,
                            "failed to read debug.json during hot-reload; failing safe to disabled"
                        );
                    });
                }
            };

            if baseline.raw_bytes.as_deref() == Some(bytes.as_slice()) {
                return DebugConfigEvalOutcome::SameBytesNewStamp {
                    stamp: current_stamp,
                };
            }

            if baseline.last_failed_stamp.as_ref() == Some(&current_stamp)
                && baseline.last_failed_bytes.as_deref() == Some(bytes.as_slice())
            {
                return DebugConfigEvalOutcome::Unchanged {
                    touch_checked_at: true,
                };
            }

            match DebugConfig::from_json_bytes(&bytes, path) {
                Ok(cfg) => DebugConfigEvalOutcome::Updated {
                    value: cfg,
                    stamp: current_stamp,
                    raw_bytes: bytes,
                },
                Err(err) => {
                    tracing::warn!(
                        file = "debug.json",
                        error = %err,
                        "invalid debug.json during hot-reload; failing safe to disabled"
                    );
                    DebugConfigEvalOutcome::Failed {
                        failed_stamp: current_stamp,
                        failed_bytes: Some(bytes),
                    }
                }
            }
        }
    }
}

pub struct DebugController {
    watcher: Arc<DebugConfigWatcher>,
    cache_store: Arc<DebugCacheStore>,
    sweep_interval: Duration,
    server_started_at: String,
    listen_addr: String,
    tx: RwLock<Option<mpsc::Sender<DebugCaptureEnvelope>>>,
    rx: Mutex<Option<mpsc::Receiver<DebugCaptureEnvelope>>>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

enum DebugCaptureEnvelope {
    Inference(DebugCaptureRecord),
    Metadata(DebugCaptureRecord),
}

impl DebugController {
    pub fn new(
        debug_config_path: PathBuf,
        cache_dir: PathBuf,
        sweep_interval: Option<Duration>,
        listen_addr: String,
    ) -> Result<Self, CoreError> {
        let watcher = Arc::new(DebugConfigWatcher::new(debug_config_path)?);
        let cache_store = Arc::new(DebugCacheStore::new(cache_dir)?);
        let sweep_interval = sweep_interval
            .filter(|d| !d.is_zero())
            .unwrap_or(DEFAULT_DEBUG_SWEEP_INTERVAL);
        let (tx, rx) = mpsc::channel(DEBUG_CAPTURE_CHANNEL_CAPACITY);
        let (shutdown_tx, _) = watch::channel(false);

        Ok(Self {
            watcher,
            cache_store,
            sweep_interval,
            server_started_at: DebugCaptureRecord::current_local_timestamp(),
            listen_addr,
            tx: RwLock::new(Some(tx)),
            rx: Mutex::new(Some(rx)),
            shutdown_tx,
            tasks: Mutex::new(Vec::new()),
        })
    }

    pub fn server_metadata(&self) -> DebugServerMetadata {
        DebugServerMetadata {
            version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            started_at: self.server_started_at.clone(),
            listen_addr: self.listen_addr.clone(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            debug_ttl_secs: self.watcher.current_cached().ttl_secs,
        }
    }

    pub fn cache_dir(&self) -> &Path {
        self.cache_store.dir()
    }

    pub fn config_path(&self) -> &Path {
        &self.watcher.path
    }

    pub async fn is_enabled(&self) -> bool {
        self.watcher.current_config().await.enabled
    }

    pub async fn current_config(&self) -> DebugConfig {
        self.watcher.current_config().await
    }

    pub fn cached_enabled(&self) -> bool {
        self.watcher.current_cached().enabled
    }

    pub fn try_send(&self, record: DebugCaptureRecord) {
        self.send_envelope(DebugCaptureEnvelope::Inference(record));
    }

    pub(crate) fn try_send_metadata(&self, record: DebugCaptureRecord) {
        self.send_envelope(DebugCaptureEnvelope::Metadata(record));
    }

    fn send_envelope(&self, envelope: DebugCaptureEnvelope) {
        let sender = {
            let guard = self.tx.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let Some(tx) = sender else {
            return;
        };
        if let Err(err) = tx.try_send(envelope) {
            tracing::debug!(error = %err, "dropping dev-debug capture because writer queue is full or closed");
        }
    }

    pub fn start_background_tasks(&self) {
        let rx_opt = {
            let mut guard = self.rx.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        let Some(mut rx) = rx_opt else {
            return;
        };

        let writer_watcher = Arc::clone(&self.watcher);
        let writer_store = Arc::clone(&self.cache_store);
        let writer_handle = tokio::spawn(async move {
            let mut last_write_cleanup: Option<Instant> = None;
            while let Some(envelope) = rx.recv().await {
                let (is_metadata, mut record) = match envelope {
                    DebugCaptureEnvelope::Inference(record) => (false, record),
                    DebugCaptureEnvelope::Metadata(record) => (true, record),
                };
                let ttl_secs = writer_watcher.current_config().await.ttl_secs;
                record.server.debug_ttl_secs = ttl_secs;
                let should_cleanup =
                    last_write_cleanup.is_none_or(|ts| ts.elapsed() >= WRITE_CLEANUP_THROTTLE);
                if should_cleanup {
                    last_write_cleanup = Some(Instant::now());
                }
                let store = Arc::clone(&writer_store);
                match tokio::task::spawn_blocking(move || {
                    let write_res = if is_metadata {
                        store.write_metadata_capture(&record)
                    } else {
                        store.write_capture(&record)
                    };
                    if should_cleanup {
                        let _ = cleanup_expired_now(store.dir(), ttl_secs);
                    }
                    write_res
                })
                .await
                {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(error = %err, "failed to write dev-debug capture file");
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "dev-debug writer task join error");
                    }
                }
            }
        });

        let sweeper_watcher = Arc::clone(&self.watcher);
        let sweeper_dir = self.cache_store.dir().to_path_buf();
        let sweep_interval = self.sweep_interval;
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let sweeper_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(sweep_interval);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Consume immediate initial tick; periodic sweeps run every `sweep_interval`
            // regardless of whether `debug.json` is enabled, disabled, or deleted.
            interval.tick().await;

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let cfg = sweeper_watcher.current_config().await;
                        let ttl_secs = if cfg.ttl_secs == 0 {
                            DEFAULT_DEBUG_TTL_SECS
                        } else {
                            cfg.ttl_secs
                        };
                        let dir = sweeper_dir.clone();
                        match tokio::task::spawn_blocking(move || cleanup_expired_now(&dir, ttl_secs)).await {
                            Ok(Ok(_)) => {}
                            Ok(Err(err)) => {
                                tracing::warn!(error = %err, "dev-debug periodic TTL sweep failed");
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "dev-debug TTL sweep task join error");
                            }
                        }
                    }
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        tasks.push(writer_handle);
        tasks.push(sweeper_handle);
    }

    pub async fn shutdown_and_drain(&self, timeout: Duration) {
        {
            let mut guard = self.tx.write().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        let _ = self.shutdown_tx.send(true);

        let handles = {
            let mut guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        if handles.is_empty() {
            return;
        }
        if tokio::time::timeout(timeout, futures_util::future::join_all(handles))
            .await
            .is_err()
        {
            tracing::warn!(
                timeout_ms = timeout.as_millis(),
                "timed out draining dev-debug background tasks"
            );
        }
    }
}

pub(crate) struct DebugRequestSession {
    controller: Arc<DebugController>,
    recorder: Arc<UpstreamDebugRecorder>,
    captured_at: String,
    started_at: Instant,
    conversation_id: Option<String>,
    provider: String,
    model: Option<String>,
    inbound_request: CapturedHttpRequest,
    metadata: bool,
}

impl DebugRequestSession {
    pub(crate) fn new(
        controller: Arc<DebugController>,
        provider: impl Into<String>,
        model: Option<String>,
        method: &str,
        url: &str,
        headers: &HeaderMap,
        body_bytes: &[u8],
    ) -> Self {
        let captured_at = DebugCaptureRecord::current_local_timestamp();
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok());
        let body = Some(CapturedHttpBody::from_bytes(
            body_bytes,
            content_type,
            body_bytes.len() as u64,
            false,
        ));
        let inbound_request =
            CapturedHttpRequest::new(method, url, header_map_pairs(headers), body);

        Self {
            controller,
            recorder: Arc::new(UpstreamDebugRecorder::new()),
            captured_at,
            started_at: Instant::now(),
            conversation_id: None,
            provider: provider.into(),
            model,
            inbound_request,
            metadata: false,
        }
    }

    pub(crate) fn set_provider(&mut self, provider: impl Into<String>) {
        self.provider = provider.into();
    }

    pub(crate) fn set_model(&mut self, model: Option<String>) {
        self.model = model;
    }

    pub(crate) fn set_conversation_id(&mut self, conversation_id: Option<String>) {
        self.conversation_id = conversation_id;
    }

    pub(crate) fn set_metadata(&mut self, metadata: bool) {
        self.metadata = metadata;
    }

    pub(crate) fn recorder(&self) -> &Arc<UpstreamDebugRecorder> {
        &self.recorder
    }

    pub(crate) fn emit_early_json_error(self, status: StatusCode, message: &str, err_detail: &str) {
        let payload = serde_json::json!({
            "error": {
                "code": status.as_u16(),
                "message": redact_secret_patterns(message),
                "status": super::routes::google_rpc_status(status),
            }
        })
        .to_string();
        let mut resp_headers = BTreeMap::new();
        resp_headers.insert("content-type".to_string(), "application/json".to_string());
        resp_headers.insert("x-content-type-options".to_string(), "nosniff".to_string());
        resp_headers.insert("cache-control".to_string(), "no-store".to_string());
        let body = Some(CapturedHttpBody::from_bytes(
            payload.as_bytes(),
            Some("application/json"),
            payload.len() as u64,
            false,
        ));
        let scrubbed_err = redact_secret_patterns(err_detail);
        let duration_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let upstream_attempts = self.recorder.snapshot_attempts();

        let server = self.controller.server_metadata();
        let metadata = self.metadata;
        let mut record = DebugCaptureRecord {
            schema_version: DEBUG_CAPTURE_SCHEMA_VERSION,
            captured_at: self.captured_at,
            conversation_id: self.conversation_id,
            provider: self.provider,
            model: self.model,
            duration_ms: Some(duration_ms),
            server,
            inbound_request: self.inbound_request,
            upstream_attempts,
            client_response: Some(CapturedHttpResponse {
                status: status.as_u16(),
                headers: resp_headers,
                body,
                error: Some(scrubbed_err.clone()),
            }),
            error: Some(scrubbed_err),
        };
        if metadata {
            compact_metadata_record(&mut record);
            self.controller.try_send_metadata(record);
        } else {
            self.controller.try_send(record);
        }
    }

    pub(crate) fn emit_buffered_response(
        self,
        status: StatusCode,
        headers: &HeaderMap,
        body_bytes: &[u8],
    ) {
        let metadata = self.metadata;
        let redacted_headers = redact_headers(header_map_pairs(headers));
        let body = if metadata {
            CapturedHttpBody::omitted(DEBUG_METADATA_BODY_OMITTED_REASON, body_bytes.len() as u64)
        } else {
            let content_type = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            CapturedHttpBody::from_bytes(
                body_bytes,
                content_type.as_deref(),
                body_bytes.len() as u64,
                false,
            )
        };
        let duration_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let upstream_attempts = self.recorder.snapshot_attempts();
        let server = self.controller.server_metadata();
        let mut record = DebugCaptureRecord {
            schema_version: DEBUG_CAPTURE_SCHEMA_VERSION,
            captured_at: self.captured_at,
            conversation_id: self.conversation_id,
            provider: self.provider,
            model: self.model,
            duration_ms: Some(duration_ms),
            server,
            inbound_request: self.inbound_request,
            upstream_attempts,
            client_response: Some(CapturedHttpResponse {
                status: status.as_u16(),
                headers: redacted_headers,
                body: Some(body),
                error: None,
            }),
            error: None,
        };
        if metadata {
            compact_metadata_record(&mut record);
            self.controller.try_send_metadata(record);
        } else {
            self.controller.try_send(record);
        }
    }

    pub(crate) fn into_stream<S>(
        self,
        status: StatusCode,
        headers: &HeaderMap,
        inner: S,
        compressed_reason: Option<&str>,
    ) -> DebugCaptureStream<S> {
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let redacted_headers = redact_headers(header_map_pairs(headers));
        DebugCaptureStream {
            inner: Some(inner),
            controller: self.controller,
            recorder: self.recorder,
            captured_at: self.captured_at,
            started_at: self.started_at,
            conversation_id: self.conversation_id,
            provider: self.provider,
            model: self.model,
            inbound_request: self.inbound_request,
            response_status: status.as_u16(),
            response_headers: redacted_headers,
            response_content_type: content_type,
            response_buf: Vec::new(),
            response_total_bytes: 0,
            response_omitted_reason: compressed_reason.map(str::to_owned),
            stream_error: None,
            finalized: false,
            metadata: self.metadata,
        }
    }
}

fn omit_capture_body(body: &mut Option<CapturedHttpBody>, reason: &str) {
    if let Some(existing) = body.take() {
        *body = Some(CapturedHttpBody::omitted(reason, existing.total_bytes));
    }
}

fn compact_metadata_record(record: &mut DebugCaptureRecord) {
    omit_capture_body(
        &mut record.inbound_request.body,
        DEBUG_METADATA_BODY_OMITTED_REASON,
    );
    for attempt in &mut record.upstream_attempts {
        omit_capture_body(
            &mut attempt.request.body,
            DEBUG_METADATA_BODY_OMITTED_REASON,
        );
        if let Some(response) = attempt.response.as_mut() {
            omit_capture_body(&mut response.body, DEBUG_METADATA_BODY_OMITTED_REASON);
        }
    }
    if let Some(response) = record.client_response.as_mut() {
        omit_capture_body(&mut response.body, DEBUG_METADATA_BODY_OMITTED_REASON);
    }
}

pub struct DebugCaptureStream<S> {
    inner: Option<S>,
    controller: Arc<DebugController>,
    recorder: Arc<UpstreamDebugRecorder>,
    captured_at: String,
    started_at: Instant,
    conversation_id: Option<String>,
    provider: String,
    model: Option<String>,
    inbound_request: CapturedHttpRequest,
    response_status: u16,
    response_headers: BTreeMap<String, String>,
    response_content_type: Option<String>,
    response_buf: Vec<u8>,
    response_total_bytes: u64,
    response_omitted_reason: Option<String>,
    stream_error: Option<String>,
    finalized: bool,
    metadata: bool,
}

impl<S> DebugCaptureStream<S> {
    fn finalize_and_emit(&mut self) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        // Drop `inner` FIRST so `UsageTeeStream` -> adapter translator -> `tee_upstream_stream`
        // finalize into `self.recorder` BEFORE we snapshot `upstream_attempts`.
        drop(self.inner.take());

        let duration_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let upstream_attempts = self.recorder.snapshot_attempts();
        let client_body = match self.response_omitted_reason.take() {
            Some(reason) => CapturedHttpBody::omitted(reason, self.response_total_bytes),
            None => CapturedHttpBody::from_bytes(
                &self.response_buf,
                self.response_content_type.as_deref(),
                self.response_total_bytes,
                false,
            ),
        };
        let client_response = CapturedHttpResponse {
            status: self.response_status,
            headers: std::mem::take(&mut self.response_headers),
            body: Some(client_body),
            error: self.stream_error.clone(),
        };
        let server = self.controller.server_metadata();
        let metadata = self.metadata;
        let mut record = DebugCaptureRecord {
            schema_version: DEBUG_CAPTURE_SCHEMA_VERSION,
            captured_at: std::mem::take(&mut self.captured_at),
            conversation_id: self.conversation_id.take(),
            provider: std::mem::take(&mut self.provider),
            model: self.model.take(),
            duration_ms: Some(duration_ms),
            server,
            inbound_request: self.inbound_request.clone(),
            upstream_attempts,
            client_response: Some(client_response),
            error: self.stream_error.take(),
        };
        if metadata {
            compact_metadata_record(&mut record);
            self.controller.try_send_metadata(record);
        } else {
            self.controller.try_send(record);
        }
    }
}

impl<S> Stream for DebugCaptureStream<S>
where
    S: Stream<Item = Result<Bytes, ProviderError>> + Unpin,
{
    type Item = Result<Bytes, ProviderError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.finalized {
            return Poll::Ready(None);
        }
        let Some(inner) = this.inner.as_mut() else {
            this.finalize_and_emit();
            return Poll::Ready(None);
        };

        match Pin::new(inner).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(bytes))) => {
                this.response_total_bytes =
                    this.response_total_bytes.saturating_add(bytes.len() as u64);
                if this.response_omitted_reason.is_none() {
                    this.response_buf.extend_from_slice(&bytes);
                }
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(Some(Err(err))) => {
                this.stream_error = Some(redact_secret_patterns(&err.to_string()));
                this.finalize_and_emit();
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(None) => {
                this.finalize_and_emit();
                Poll::Ready(None)
            }
        }
    }
}

impl<S> Drop for DebugCaptureStream<S> {
    fn drop(&mut self) {
        self.finalize_and_emit();
    }
}

#[cfg(test)]
mod tests;
