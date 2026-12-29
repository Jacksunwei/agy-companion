use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use companion_core::fs_safe::{inspect_file_stamp, read_verified_bytes_for_stamp};
use companion_core::{
    AuthStore, CODEX_AUTH_FILENAME, CodexCredentials, Config, CoreError, CustomEndpointCredentials,
    CustomEndpointsCredentials, FileStamp, FsError, GEMINI_AUTH_FILENAME, GeminiCredentials,
    MAX_AUTH_FILE_BYTES, MAX_CONFIG_FILE_BYTES, OLLAMA_AUTH_FILENAME, OPENCODE_GO_AUTH_FILENAME,
    OPENROUTER_AUTH_FILENAME, OllamaCredentials, OpenRouterCredentials, RejectedReason,
    WakeDetector, custom_endpoint_auth_filename, inspect_auth_file_stamp,
    parse_custom_endpoint_auth_filename, read_verified_auth_bytes_for_stamp, validate_path,
};
use companion_providers::{
    CodexAuth, CodexQuotaPublisher, DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT,
    LocalOllamaCatalogCache, OpenRouterCatalogPriceObserver, UsageCostObserver,
};

use crate::{ActiveProvider, ProxyError, build_active_provider};

const RACY_CLEAN_WINDOW: Duration = Duration::from_secs(1);

struct WatchedFileState<T> {
    value: T,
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

struct WatchedFileBaseline<T> {
    value: T,
    stamp: FileStamp,
    raw_bytes: Option<Vec<u8>>,
    last_failed_stamp: Option<FileStamp>,
    last_failed_bytes: Option<Vec<u8>>,
}

enum FileEvalOutcome<T> {
    Unchanged {
        touch_checked_at: bool,
    },
    Missing {
        already_missing: bool,
        default_value: T,
    },
    SameBytesNewStamp {
        stamp: FileStamp,
    },
    Updated {
        value: T,
        stamp: FileStamp,
        raw_bytes: Vec<u8>,
    },
    Failed {
        failed_stamp: FileStamp,
        failed_bytes: Option<Vec<u8>>,
    },
}

impl<T> FileEvalOutcome<T> {
    fn changed_value(&self) -> bool {
        matches!(
            self,
            Self::Updated { .. }
                | Self::Missing {
                    already_missing: false,
                    ..
                }
        )
    }

    fn effective_value<'a>(&'a self, baseline: &'a T) -> &'a T {
        match self {
            Self::Updated { value, .. } => value,
            Self::Missing {
                already_missing: false,
                default_value,
            } => default_value,
            _ => baseline,
        }
    }

    fn into_failed_after_rebuild_error(self) -> Self {
        match self {
            Self::Updated {
                stamp, raw_bytes, ..
            } => Self::Failed {
                failed_stamp: stamp,
                failed_bytes: Some(raw_bytes),
            },
            Self::Missing {
                already_missing: false,
                ..
            } => Self::Unchanged {
                touch_checked_at: true,
            },
            other => other,
        }
    }
}

impl<T: Clone> WatchedFileState<T> {
    fn new(value: T, stamp: FileStamp, raw_bytes: Option<Vec<u8>>) -> Self {
        Self {
            value,
            stamp,
            raw_bytes,
            checked_at: Instant::now(),
            last_failed_stamp: None,
            last_failed_bytes: None,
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

    fn snapshot_baseline(&self) -> WatchedFileBaseline<T> {
        WatchedFileBaseline {
            value: self.value.clone(),
            stamp: self.stamp.clone(),
            raw_bytes: self.raw_bytes.clone(),
            last_failed_stamp: self.last_failed_stamp.clone(),
            last_failed_bytes: self.last_failed_bytes.clone(),
        }
    }

    fn apply_outcome(&mut self, outcome: FileEvalOutcome<T>) {
        match outcome {
            FileEvalOutcome::Unchanged { touch_checked_at } => {
                if touch_checked_at {
                    self.checked_at = Instant::now();
                }
            }
            FileEvalOutcome::Missing {
                already_missing,
                default_value,
            } => {
                if already_missing {
                    self.last_failed_stamp = None;
                    self.last_failed_bytes = None;
                    self.checked_at = Instant::now();
                } else {
                    self.value = default_value;
                    self.stamp = FileStamp::Missing;
                    self.raw_bytes = None;
                    self.last_failed_stamp = None;
                    self.last_failed_bytes = None;
                    self.checked_at = Instant::now();
                }
            }
            FileEvalOutcome::SameBytesNewStamp { stamp } => {
                self.stamp = stamp;
                self.last_failed_stamp = None;
                self.last_failed_bytes = None;
                self.checked_at = Instant::now();
            }
            FileEvalOutcome::Updated {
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
            FileEvalOutcome::Failed {
                failed_stamp,
                failed_bytes,
            } => {
                self.last_failed_stamp = Some(failed_stamp);
                self.last_failed_bytes = failed_bytes;
                self.checked_at = Instant::now();
            }
        }
    }
}

struct WatchedCustomEndpointsDir {
    value: Option<CustomEndpointsCredentials>,
    stamps: BTreeMap<String, FileStamp>,
    raw_bytes: BTreeMap<String, Vec<u8>>,
    checked_at: Instant,
}

impl WatchedCustomEndpointsDir {
    fn new(
        value: Option<CustomEndpointsCredentials>,
        stamps: BTreeMap<String, FileStamp>,
        raw_bytes: BTreeMap<String, Vec<u8>>,
    ) -> Self {
        Self {
            value,
            stamps,
            raw_bytes,
            checked_at: Instant::now(),
        }
    }

    fn needs_reload(&self, current_stamps: &BTreeMap<String, FileStamp>) -> bool {
        if current_stamps
            .values()
            .any(|s| matches!(s, FileStamp::Rejected(_)))
        {
            return true;
        }
        if *current_stamps != self.stamps {
            return true;
        }
        // Within the racy-clean window, re-verify bytes to catch same-second same-length edits.
        self.checked_at.elapsed() < RACY_CLEAN_WINDOW && !current_stamps.is_empty()
    }
}

fn inspect_custom_endpoints_dir_stamps(dir: &Path) -> BTreeMap<String, FileStamp> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(endpoint_id) = parse_custom_endpoint_auth_filename(&name) else {
            continue;
        };
        out.insert(endpoint_id.to_string(), inspect_auth_file_stamp(dir, &name));
    }
    out
}

type CustomEndpointStampsMap = BTreeMap<String, FileStamp>;
type CustomEndpointRawBytesMap = BTreeMap<String, Vec<u8>>;
type CustomEndpointsDirParsed = (
    CustomEndpointRawBytesMap,
    Option<CustomEndpointsCredentials>,
);

struct CustomEndpointsDirBaseline {
    stamps: CustomEndpointStampsMap,
    raw_bytes: CustomEndpointRawBytesMap,
}

struct CustomEndpointsDirOutcome {
    changed: bool,
    stamps: CustomEndpointStampsMap,
    raw_bytes: CustomEndpointRawBytesMap,
    creds: Option<CustomEndpointsCredentials>,
}

fn read_custom_endpoints_dir_raw_and_parse(
    dir: &Path,
    stamps: &CustomEndpointStampsMap,
) -> Result<CustomEndpointsDirParsed, CoreError> {
    let mut raw_map = BTreeMap::new();
    let mut keys = BTreeMap::new();
    for (endpoint_id, stamp) in stamps {
        let filename = custom_endpoint_auth_filename(endpoint_id)?;
        let full_path = dir.join(&filename);
        if let FileStamp::Rejected(reason) = stamp {
            return Err(match reason {
                RejectedReason::Symlink => FsError::SymlinkRejected { path: full_path }.into(),
                RejectedReason::NotRegularFile => {
                    FsError::NotRegularFile { path: full_path }.into()
                }
            });
        }
        let Some(bytes) = read_verified_auth_bytes_for_stamp(dir, &filename, stamp)? else {
            continue;
        };
        if let Some(creds) = CustomEndpointCredentials::from_json_bytes(&bytes, &full_path)? {
            keys.insert(endpoint_id.clone(), creds.api_key);
        }
        raw_map.insert(endpoint_id.clone(), bytes);
    }
    let aggregated = if keys.is_empty() {
        None
    } else {
        Some(CustomEndpointsCredentials::new(keys))
    };
    Ok((raw_map, aggregated))
}

struct HotReloadInner {
    active: ActiveProvider,
    config_state: WatchedFileState<Config>,
    auth_state: Option<WatchedFileState<Option<GeminiCredentials>>>,
    codex_auth_state: Option<WatchedFileState<Option<CodexCredentials>>>,
    ollama_auth_state: Option<WatchedFileState<Option<OllamaCredentials>>>,
    openrouter_auth_state: Option<WatchedFileState<Option<OpenRouterCredentials>>>,
    custom_endpoints_auth_state: Option<WatchedCustomEndpointsDir>,
}

pub(crate) struct HotReloadProvider {
    config_path: PathBuf,
    auth_store: Arc<dyn AuthStore>,
    codex_auth: Arc<dyn CodexAuth>,
    auth_dir: Option<PathBuf>,
    env_fallback: bool,
    codex_quota_publisher: Option<CodexQuotaPublisher>,
    openrouter_cost_observer: Option<Arc<dyn UsageCostObserver>>,
    openrouter_price_observer: Option<Arc<dyn OpenRouterCatalogPriceObserver>>,
    local_ollama_catalog: Arc<LocalOllamaCatalogCache>,
    wake_detector: Arc<WakeDetector>,
    inner: RwLock<HotReloadInner>,
    reload_lock: tokio::sync::Mutex<()>,
}

struct ReloadBaseline {
    active: ActiveProvider,
    config: WatchedFileBaseline<Config>,
    auth: Option<WatchedFileBaseline<Option<GeminiCredentials>>>,
    codex_auth: Option<WatchedFileBaseline<Option<CodexCredentials>>>,
    ollama_auth: Option<WatchedFileBaseline<Option<OllamaCredentials>>>,
    openrouter_auth: Option<WatchedFileBaseline<Option<OpenRouterCredentials>>>,
    custom_endpoints_auth: Option<CustomEndpointsDirBaseline>,
}

struct CombinedReloadOutcome {
    config_outcome: FileEvalOutcome<Config>,
    auth_outcome: Option<FileEvalOutcome<Option<GeminiCredentials>>>,
    codex_auth_outcome: Option<FileEvalOutcome<Option<CodexCredentials>>>,
    ollama_auth_outcome: Option<FileEvalOutcome<Option<OllamaCredentials>>>,
    openrouter_auth_outcome: Option<FileEvalOutcome<Option<OpenRouterCredentials>>>,
    custom_endpoints_auth_outcome: Option<CustomEndpointsDirOutcome>,
    new_active: Option<ActiveProvider>,
}

impl HotReloadProvider {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config_path: PathBuf,
        auth_store: Arc<dyn AuthStore>,
        codex_auth: Arc<dyn CodexAuth>,
        initial_config: Config,
        initial_gemini_creds: Option<GeminiCredentials>,
        initial_codex_creds: Option<CodexCredentials>,
        initial_ollama_creds: Option<OllamaCredentials>,
        initial_openrouter_creds: Option<OpenRouterCredentials>,
        initial_custom_endpoints_creds: Option<CustomEndpointsCredentials>,
        active: ActiveProvider,
        env_fallback: bool,
        codex_quota_publisher: Option<CodexQuotaPublisher>,
        openrouter_cost_observer: Option<Arc<dyn UsageCostObserver>>,
        openrouter_price_observer: Option<Arc<dyn OpenRouterCatalogPriceObserver>>,
        local_ollama_catalog: Arc<LocalOllamaCatalogCache>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProxyError> {
        validate_path(&config_path)?;
        let mut config_stamp = inspect_file_stamp(&config_path);
        if let FileStamp::Rejected(reason) = config_stamp {
            return Err(match reason {
                RejectedReason::Symlink => FsError::SymlinkRejected { path: config_path }.into(),
                RejectedReason::NotRegularFile => {
                    FsError::NotRegularFile { path: config_path }.into()
                }
            });
        }
        let mut config_raw_bytes =
            read_verified_bytes_for_stamp(&config_path, &config_stamp, MAX_CONFIG_FILE_BYTES)
                .ok()
                .flatten();
        // If `config.json` changed on disk between the caller's initial load and constructing
        // `HotReloadProvider` (e.g., sidecar `save_settings` racing with detached bootstrap
        // startup), avoid pinning the newer stamp/bytes to the stale `initial_config`.
        if let Some(ref bytes) = config_raw_bytes
            && Config::from_json_bytes(bytes, &config_path).ok().as_ref() != Some(&initial_config)
        {
            config_stamp = FileStamp::Missing;
            config_raw_bytes = None;
        }

        let auth_dir = auth_store.auth_dir().map(Path::to_path_buf);
        let (
            auth_state,
            codex_auth_state,
            ollama_auth_state,
            openrouter_auth_state,
            custom_endpoints_auth_state,
        ) = if let Some(ref dir) = auth_dir {
            validate_path(dir)?;
            let auth_stamp = inspect_auth_file_stamp(dir, GEMINI_AUTH_FILENAME);
            if let FileStamp::Rejected(reason) = auth_stamp {
                let auth_path = dir.join(GEMINI_AUTH_FILENAME);
                return Err(match reason {
                    RejectedReason::Symlink => FsError::SymlinkRejected { path: auth_path }.into(),
                    RejectedReason::NotRegularFile => {
                        FsError::NotRegularFile { path: auth_path }.into()
                    }
                });
            }
            let auth_raw_bytes =
                read_verified_auth_bytes_for_stamp(dir, GEMINI_AUTH_FILENAME, &auth_stamp)
                    .ok()
                    .flatten();

            let codex_stamp = inspect_auth_file_stamp(dir, CODEX_AUTH_FILENAME);
            if let FileStamp::Rejected(reason) = codex_stamp {
                let codex_path = dir.join(CODEX_AUTH_FILENAME);
                return Err(match reason {
                    RejectedReason::Symlink => FsError::SymlinkRejected { path: codex_path }.into(),
                    RejectedReason::NotRegularFile => {
                        FsError::NotRegularFile { path: codex_path }.into()
                    }
                });
            }
            let codex_raw_bytes =
                read_verified_auth_bytes_for_stamp(dir, CODEX_AUTH_FILENAME, &codex_stamp)
                    .ok()
                    .flatten();

            let ollama_stamp = inspect_auth_file_stamp(dir, OLLAMA_AUTH_FILENAME);
            if let FileStamp::Rejected(reason) = ollama_stamp {
                let ollama_path = dir.join(OLLAMA_AUTH_FILENAME);
                return Err(match reason {
                    RejectedReason::Symlink => {
                        FsError::SymlinkRejected { path: ollama_path }.into()
                    }
                    RejectedReason::NotRegularFile => {
                        FsError::NotRegularFile { path: ollama_path }.into()
                    }
                });
            }
            let ollama_raw_bytes =
                read_verified_auth_bytes_for_stamp(dir, OLLAMA_AUTH_FILENAME, &ollama_stamp)
                    .ok()
                    .flatten();

            let openrouter_stamp = inspect_auth_file_stamp(dir, OPENROUTER_AUTH_FILENAME);
            if let FileStamp::Rejected(reason) = openrouter_stamp {
                let openrouter_path = dir.join(OPENROUTER_AUTH_FILENAME);
                return Err(match reason {
                    RejectedReason::Symlink => FsError::SymlinkRejected {
                        path: openrouter_path,
                    }
                    .into(),
                    RejectedReason::NotRegularFile => FsError::NotRegularFile {
                        path: openrouter_path,
                    }
                    .into(),
                });
            }
            let openrouter_raw_bytes = read_verified_auth_bytes_for_stamp(
                dir,
                OPENROUTER_AUTH_FILENAME,
                &openrouter_stamp,
            )
            .ok()
            .flatten();

            let custom_endpoints_stamps = inspect_custom_endpoints_dir_stamps(dir);
            let (custom_endpoints_raw_bytes, _) =
                read_custom_endpoints_dir_raw_and_parse(dir, &custom_endpoints_stamps)?;

            let opencode_go_stamp = inspect_auth_file_stamp(dir, OPENCODE_GO_AUTH_FILENAME);
            if let FileStamp::Rejected(reason) = opencode_go_stamp {
                let opencode_go_path = dir.join(OPENCODE_GO_AUTH_FILENAME);
                return Err(match reason {
                    RejectedReason::Symlink => FsError::SymlinkRejected {
                        path: opencode_go_path,
                    }
                    .into(),
                    RejectedReason::NotRegularFile => FsError::NotRegularFile {
                        path: opencode_go_path,
                    }
                    .into(),
                });
            }

            (
                Some(WatchedFileState::new(
                    initial_gemini_creds,
                    auth_stamp,
                    auth_raw_bytes,
                )),
                Some(WatchedFileState::new(
                    initial_codex_creds,
                    codex_stamp,
                    codex_raw_bytes,
                )),
                Some(WatchedFileState::new(
                    initial_ollama_creds,
                    ollama_stamp,
                    ollama_raw_bytes,
                )),
                Some(WatchedFileState::new(
                    initial_openrouter_creds,
                    openrouter_stamp,
                    openrouter_raw_bytes,
                )),
                Some(WatchedCustomEndpointsDir::new(
                    initial_custom_endpoints_creds,
                    custom_endpoints_stamps,
                    custom_endpoints_raw_bytes,
                )),
            )
        } else {
            (None, None, None, None, None)
        };

        Ok(Self {
            config_path,
            auth_store,
            codex_auth,
            auth_dir,
            env_fallback,
            codex_quota_publisher,
            openrouter_cost_observer,
            openrouter_price_observer,
            local_ollama_catalog,
            wake_detector,
            inner: RwLock::new(HotReloadInner {
                active,
                config_state: WatchedFileState::new(initial_config, config_stamp, config_raw_bytes),
                auth_state,
                codex_auth_state,
                ollama_auth_state,
                openrouter_auth_state,
                custom_endpoints_auth_state,
            }),
            reload_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub(crate) async fn active_provider(&self) -> ActiveProvider {
        // Immediate off-thread stat of config.json + sibling auth/{gemini,codex,ollama,openrouter,custom-endpoints}.json
        // in one blocking call so config or credential changes are observed instantaneously without
        // holding locks.
        let stat_config_path = self.config_path.clone();
        let stat_auth_dir = self.auth_dir.clone();
        let (cfg_stamp, auth_stamp, codex_stamp, ollama_stamp, openrouter_stamp, custom_stamp) =
            match tokio::task::spawn_blocking(move || {
                let cfg = inspect_file_stamp(&stat_config_path);
                let auth = stat_auth_dir
                    .as_deref()
                    .map(|dir| inspect_auth_file_stamp(dir, GEMINI_AUTH_FILENAME));
                let codex = stat_auth_dir
                    .as_deref()
                    .map(|dir| inspect_auth_file_stamp(dir, CODEX_AUTH_FILENAME));
                let ollama = stat_auth_dir
                    .as_deref()
                    .map(|dir| inspect_auth_file_stamp(dir, OLLAMA_AUTH_FILENAME));
                let openrouter = stat_auth_dir
                    .as_deref()
                    .map(|dir| inspect_auth_file_stamp(dir, OPENROUTER_AUTH_FILENAME));
                let custom = stat_auth_dir
                    .as_deref()
                    .map(inspect_custom_endpoints_dir_stamps);
                (cfg, auth, codex, ollama, openrouter, custom)
            })
            .await
            {
                Ok(stamps) => stamps,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "hot-reload stat task failed; retaining previous configuration"
                    );
                    return self.current_active();
                }
            };

        let (cfg_dec, auth_dec, codex_dec, ollama_dec, openrouter_dec, custom_dec) = {
            let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
            let cfg_dec = guard.config_state.fast_check(&cfg_stamp);
            let auth_dec = match (&guard.auth_state, &auth_stamp) {
                (Some(st), Some(stamp)) => st.fast_check(stamp),
                _ => FileFastDecision::Cached,
            };
            let codex_dec = match (&guard.codex_auth_state, &codex_stamp) {
                (Some(st), Some(stamp)) => st.fast_check(stamp),
                _ => FileFastDecision::Cached,
            };
            let ollama_dec = match (&guard.ollama_auth_state, &ollama_stamp) {
                (Some(st), Some(stamp)) => st.fast_check(stamp),
                _ => FileFastDecision::Cached,
            };
            let openrouter_dec = match (&guard.openrouter_auth_state, &openrouter_stamp) {
                (Some(st), Some(stamp)) => st.fast_check(stamp),
                _ => FileFastDecision::Cached,
            };
            let custom_dec = match (&guard.custom_endpoints_auth_state, &custom_stamp) {
                (Some(st), Some(stamps)) => {
                    if st.needs_reload(stamps) {
                        FileFastDecision::NeedsReload
                    } else {
                        FileFastDecision::Cached
                    }
                }
                _ => FileFastDecision::Cached,
            };
            if cfg_dec == FileFastDecision::Cached
                && auth_dec == FileFastDecision::Cached
                && codex_dec == FileFastDecision::Cached
                && ollama_dec == FileFastDecision::Cached
                && openrouter_dec == FileFastDecision::Cached
                && custom_dec == FileFastDecision::Cached
            {
                return guard.active.clone();
            }
            (
                cfg_dec,
                auth_dec,
                codex_dec,
                ollama_dec,
                openrouter_dec,
                custom_dec,
            )
        };

        if cfg_dec != FileFastDecision::NeedsReload
            && auth_dec != FileFastDecision::NeedsReload
            && codex_dec != FileFastDecision::NeedsReload
            && ollama_dec != FileFastDecision::NeedsReload
            && openrouter_dec != FileFastDecision::NeedsReload
            && custom_dec != FileFastDecision::NeedsReload
        {
            let verify_cfg = matches!(cfg_dec, FileFastDecision::VerifySameStampBytes { .. })
                .then(|| (self.config_path.clone(), cfg_stamp.clone()));
            let verify_auth = matches!(auth_dec, FileFastDecision::VerifySameStampBytes { .. })
                .then(|| self.auth_dir.clone().zip(auth_stamp.clone()))
                .flatten();
            let verify_codex = matches!(codex_dec, FileFastDecision::VerifySameStampBytes { .. })
                .then(|| self.auth_dir.clone().zip(codex_stamp.clone()))
                .flatten();
            let verify_ollama = matches!(ollama_dec, FileFastDecision::VerifySameStampBytes { .. })
                .then(|| self.auth_dir.clone().zip(ollama_stamp.clone()))
                .flatten();
            let verify_openrouter = matches!(
                openrouter_dec,
                FileFastDecision::VerifySameStampBytes { .. }
            )
            .then(|| self.auth_dir.clone().zip(openrouter_stamp.clone()))
            .flatten();
            let verify_custom: Option<(PathBuf, BTreeMap<String, FileStamp>)> = None;

            let verify_res = tokio::task::spawn_blocking(move || {
                let cfg_bytes = verify_cfg.map(|(path, stamp)| {
                    read_verified_bytes_for_stamp(&path, &stamp, MAX_CONFIG_FILE_BYTES)
                });
                let auth_bytes = verify_auth.map(|(dir, stamp)| {
                    read_verified_auth_bytes_for_stamp(&dir, GEMINI_AUTH_FILENAME, &stamp)
                });
                let codex_bytes = verify_codex.map(|(dir, stamp)| {
                    read_verified_auth_bytes_for_stamp(&dir, CODEX_AUTH_FILENAME, &stamp)
                });
                let ollama_bytes = verify_ollama.map(|(dir, stamp)| {
                    read_verified_auth_bytes_for_stamp(&dir, OLLAMA_AUTH_FILENAME, &stamp)
                });
                let openrouter_bytes = verify_openrouter.map(|(dir, stamp)| {
                    read_verified_auth_bytes_for_stamp(&dir, OPENROUTER_AUTH_FILENAME, &stamp)
                });
                let custom_bytes: Option<Result<Option<Vec<u8>>, CoreError>> =
                    verify_custom.map(|_| Ok(None));
                (
                    cfg_bytes,
                    auth_bytes,
                    codex_bytes,
                    ollama_bytes,
                    openrouter_bytes,
                    custom_bytes,
                )
            })
            .await;

            match verify_res {
                Ok((
                    cfg_bytes_opt,
                    auth_bytes_opt,
                    codex_bytes_opt,
                    ollama_bytes_opt,
                    openrouter_bytes_opt,
                    custom_bytes_opt,
                )) => {
                    let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
                    let cfg_ok = match (cfg_dec, cfg_bytes_opt) {
                        (FileFastDecision::Cached, _) => true,
                        (
                            FileFastDecision::VerifySameStampBytes { match_failed_bytes },
                            Some(Ok(Some(bytes))),
                        ) => guard.config_state.matches_cached_bytes(
                            &cfg_stamp,
                            &bytes,
                            match_failed_bytes,
                        ),
                        _ => false,
                    };
                    let auth_ok = match (auth_dec, auth_bytes_opt, &guard.auth_state, &auth_stamp) {
                        (FileFastDecision::Cached, _, _, _) => true,
                        (
                            FileFastDecision::VerifySameStampBytes { match_failed_bytes },
                            Some(Ok(Some(bytes))),
                            Some(st),
                            Some(stamp),
                        ) => st.matches_cached_bytes(stamp, &bytes, match_failed_bytes),
                        _ => false,
                    };
                    let codex_ok = match (
                        codex_dec,
                        codex_bytes_opt,
                        &guard.codex_auth_state,
                        &codex_stamp,
                    ) {
                        (FileFastDecision::Cached, _, _, _) => true,
                        (
                            FileFastDecision::VerifySameStampBytes { match_failed_bytes },
                            Some(Ok(Some(bytes))),
                            Some(st),
                            Some(stamp),
                        ) => st.matches_cached_bytes(stamp, &bytes, match_failed_bytes),
                        _ => false,
                    };
                    let ollama_ok = match (
                        ollama_dec,
                        ollama_bytes_opt,
                        &guard.ollama_auth_state,
                        &ollama_stamp,
                    ) {
                        (FileFastDecision::Cached, _, _, _) => true,
                        (
                            FileFastDecision::VerifySameStampBytes { match_failed_bytes },
                            Some(Ok(Some(bytes))),
                            Some(st),
                            Some(stamp),
                        ) => st.matches_cached_bytes(stamp, &bytes, match_failed_bytes),
                        _ => false,
                    };
                    let openrouter_ok = match (
                        openrouter_dec,
                        openrouter_bytes_opt,
                        &guard.openrouter_auth_state,
                        &openrouter_stamp,
                    ) {
                        (FileFastDecision::Cached, _, _, _) => true,
                        (
                            FileFastDecision::VerifySameStampBytes { match_failed_bytes },
                            Some(Ok(Some(bytes))),
                            Some(st),
                            Some(stamp),
                        ) => st.matches_cached_bytes(stamp, &bytes, match_failed_bytes),
                        _ => false,
                    };
                    let custom_ok = matches!(custom_dec, FileFastDecision::Cached);
                    let _ = custom_bytes_opt;
                    if cfg_ok && auth_ok && codex_ok && ollama_ok && openrouter_ok && custom_ok {
                        return guard.active.clone();
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "hot-reload byte-verification task failed; retaining previous configuration"
                    );
                    return self.current_active();
                }
            }
        }

        let _reload_guard = self.reload_lock.lock().await;
        let baseline = self.snapshot_baseline();
        let prev_ollama_local_enabled = baseline.active.ollama_local_enabled;
        let prev_ollama_local_base_url = baseline.active.ollama_local_base_url.clone();
        let reload_config_path = self.config_path.clone();
        let reload_auth_dir = self.auth_dir.clone();
        let reload_auth_store = Arc::clone(&self.auth_store);
        let reload_codex_auth = Arc::clone(&self.codex_auth);
        let env_fallback = self.env_fallback;
        let codex_quota_publisher = self.codex_quota_publisher.clone();
        let openrouter_cost_observer = self.openrouter_cost_observer.clone();
        let openrouter_price_observer = self.openrouter_price_observer.clone();
        let local_ollama_catalog = Arc::clone(&self.local_ollama_catalog);
        let reload_wake_detector = Arc::clone(&self.wake_detector);
        let outcome = match tokio::task::spawn_blocking(move || {
            evaluate_reload(
                reload_config_path,
                reload_auth_dir,
                reload_auth_store,
                reload_codex_auth,
                env_fallback,
                codex_quota_publisher.as_ref(),
                openrouter_cost_observer.as_ref(),
                openrouter_price_observer.as_ref(),
                &local_ollama_catalog,
                &reload_wake_detector,
                baseline,
            )
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "hot-reload evaluation task failed; retaining previous configuration"
                );
                return self.current_active();
            }
        };

        let next = self.apply_outcome(outcome);
        if next.ollama_local_enabled
            && (!prev_ollama_local_enabled
                || prev_ollama_local_base_url != next.ollama_local_base_url)
            && let Some(client) = next.ollama_local_client.clone()
        {
            tokio::spawn(async move {
                let _ = client
                    .discover_local_models(DEFAULT_LOCAL_OLLAMA_DISCOVERY_TIMEOUT)
                    .await;
            });
        }
        next
    }

    fn current_active(&self) -> ActiveProvider {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.active.clone()
    }

    fn snapshot_baseline(&self) -> ReloadBaseline {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        ReloadBaseline {
            active: guard.active.clone(),
            config: guard.config_state.snapshot_baseline(),
            auth: guard
                .auth_state
                .as_ref()
                .map(WatchedFileState::snapshot_baseline),
            codex_auth: guard
                .codex_auth_state
                .as_ref()
                .map(WatchedFileState::snapshot_baseline),
            ollama_auth: guard
                .ollama_auth_state
                .as_ref()
                .map(WatchedFileState::snapshot_baseline),
            openrouter_auth: guard
                .openrouter_auth_state
                .as_ref()
                .map(WatchedFileState::snapshot_baseline),
            custom_endpoints_auth: guard.custom_endpoints_auth_state.as_ref().map(|st| {
                CustomEndpointsDirBaseline {
                    stamps: st.stamps.clone(),
                    raw_bytes: st.raw_bytes.clone(),
                }
            }),
        }
    }

    fn apply_outcome(&self, outcome: CombinedReloadOutcome) -> ActiveProvider {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.config_state.apply_outcome(outcome.config_outcome);
        if let (Some(auth_state), Some(auth_outcome)) =
            (&mut guard.auth_state, outcome.auth_outcome)
        {
            auth_state.apply_outcome(auth_outcome);
        }
        if let (Some(codex_state), Some(codex_outcome)) =
            (&mut guard.codex_auth_state, outcome.codex_auth_outcome)
        {
            codex_state.apply_outcome(codex_outcome);
        }
        if let (Some(ollama_state), Some(ollama_outcome)) =
            (&mut guard.ollama_auth_state, outcome.ollama_auth_outcome)
        {
            ollama_state.apply_outcome(ollama_outcome);
        }
        if let (Some(openrouter_state), Some(openrouter_outcome)) = (
            &mut guard.openrouter_auth_state,
            outcome.openrouter_auth_outcome,
        ) {
            openrouter_state.apply_outcome(openrouter_outcome);
        }
        if let (Some(custom_state), Some(outcome)) = (
            &mut guard.custom_endpoints_auth_state,
            outcome.custom_endpoints_auth_outcome,
        ) {
            custom_state.checked_at = Instant::now();
            if outcome.changed {
                custom_state.stamps = outcome.stamps;
                custom_state.raw_bytes = outcome.raw_bytes;
                custom_state.value = outcome.creds;
            }
        }
        if let Some(new_active) = outcome.new_active {
            guard.active = new_active;
        }
        guard.active.clone()
    }
}

fn failed_with_warn<T>(
    baseline: &WatchedFileBaseline<T>,
    failed_stamp: FileStamp,
    warn: impl FnOnce(),
) -> FileEvalOutcome<T> {
    if baseline.last_failed_stamp.as_ref() != Some(&failed_stamp) {
        warn();
    }
    FileEvalOutcome::Failed {
        failed_stamp,
        failed_bytes: None,
    }
}

fn failed_rejected<T>(
    baseline: &WatchedFileBaseline<T>,
    label: &str,
    reason: RejectedReason,
) -> FileEvalOutcome<T> {
    failed_with_warn(baseline, FileStamp::Rejected(reason), || {
        tracing::warn!(
            file = label,
            reason = ?reason,
            "ignoring rejected path during hot-reload; retaining previous state"
        );
    })
}

fn evaluate_file<T>(
    label: &str,
    max_bytes: u64,
    baseline: &WatchedFileBaseline<T>,
    current_stamp: FileStamp,
    read_bytes: impl FnOnce(&FileStamp) -> Result<Option<Vec<u8>>, FsError>,
    default_on_missing: impl FnOnce() -> T,
    parse_bytes: impl FnOnce(&[u8]) -> Result<T, CoreError>,
) -> FileEvalOutcome<T> {
    match current_stamp {
        FileStamp::Missing => {
            if baseline.stamp == FileStamp::Missing {
                FileEvalOutcome::Missing {
                    already_missing: true,
                    default_value: default_on_missing(),
                }
            } else {
                FileEvalOutcome::Missing {
                    already_missing: false,
                    default_value: default_on_missing(),
                }
            }
        }
        FileStamp::Rejected(reason) => failed_rejected(baseline, label, reason),
        FileStamp::Unreadable(kind) => failed_with_warn(baseline, current_stamp, || {
            tracing::warn!(
                file = label,
                error_kind = ?kind,
                "failed to stat file during hot-reload; retaining previous state"
            );
        }),
        FileStamp::Present { .. } => {
            let bytes = match read_bytes(&current_stamp) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    return FileEvalOutcome::Missing {
                        already_missing: baseline.stamp == FileStamp::Missing,
                        default_value: default_on_missing(),
                    };
                }
                Err(FsError::SizeLimitExceeded { .. }) => {
                    return failed_with_warn(baseline, current_stamp, || {
                        tracing::warn!(
                            file = label,
                            max_bytes,
                            "ignoring oversized file during hot-reload; retaining previous state"
                        );
                    });
                }
                Err(FsError::SymlinkRejected { .. }) => {
                    return failed_rejected(baseline, label, RejectedReason::Symlink);
                }
                Err(FsError::NotRegularFile { .. } | FsError::NotDirectory { .. }) => {
                    return failed_rejected(baseline, label, RejectedReason::NotRegularFile);
                }
                Err(FsError::ConcurrentModification { .. }) => {
                    tracing::warn!(
                        file = label,
                        "file changed concurrently during hot-reload read; retaining previous state"
                    );
                    return FileEvalOutcome::Unchanged {
                        touch_checked_at: true,
                    };
                }
                Err(err) => {
                    let kind = match &err {
                        FsError::Io { source, .. } => source.kind(),
                        _ => std::io::ErrorKind::InvalidInput,
                    };
                    return failed_with_warn(baseline, current_stamp, || {
                        tracing::warn!(
                            file = label,
                            error_kind = ?kind,
                            "failed to read file during hot-reload; retaining previous state"
                        );
                    });
                }
            };

            if baseline.raw_bytes.as_deref() == Some(bytes.as_slice()) {
                return FileEvalOutcome::SameBytesNewStamp {
                    stamp: current_stamp,
                };
            }

            if baseline.last_failed_stamp.as_ref() == Some(&current_stamp)
                && baseline.last_failed_bytes.as_deref() == Some(bytes.as_slice())
            {
                return FileEvalOutcome::Unchanged {
                    touch_checked_at: true,
                };
            }

            match parse_bytes(&bytes) {
                Ok(value) => FileEvalOutcome::Updated {
                    value,
                    stamp: current_stamp,
                    raw_bytes: bytes,
                },
                Err(
                    CoreError::ParseConfig { line, column, .. }
                    | CoreError::ParseAuth { line, column, .. },
                ) => {
                    tracing::warn!(
                        file = label,
                        line,
                        column,
                        "failed to parse JSON during hot-reload; retaining previous state"
                    );
                    FileEvalOutcome::Failed {
                        failed_stamp: current_stamp,
                        failed_bytes: Some(bytes),
                    }
                }
                Err(_) => {
                    tracing::warn!(
                        file = label,
                        "validation failed during hot-reload; retaining previous state"
                    );
                    FileEvalOutcome::Failed {
                        failed_stamp: current_stamp,
                        failed_bytes: Some(bytes),
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_reload(
    config_path: PathBuf,
    auth_dir: Option<PathBuf>,
    auth_store: Arc<dyn AuthStore>,
    codex_auth: Arc<dyn CodexAuth>,
    env_fallback: bool,
    codex_quota_publisher: Option<&CodexQuotaPublisher>,
    openrouter_cost_observer: Option<&Arc<dyn UsageCostObserver>>,
    openrouter_price_observer: Option<&Arc<dyn OpenRouterCatalogPriceObserver>>,
    local_ollama_catalog: &Arc<LocalOllamaCatalogCache>,
    wake_detector: &Arc<WakeDetector>,
    baseline: ReloadBaseline,
) -> CombinedReloadOutcome {
    let cfg_stamp = inspect_file_stamp(&config_path);
    let mut config_outcome = evaluate_file(
        "config.json",
        MAX_CONFIG_FILE_BYTES,
        &baseline.config,
        cfg_stamp,
        |stamp| read_verified_bytes_for_stamp(&config_path, stamp, MAX_CONFIG_FILE_BYTES),
        Config::default,
        |bytes| Config::from_json_bytes(bytes, &config_path),
    );

    let mut auth_outcome = match (auth_dir.as_deref(), baseline.auth.as_ref()) {
        (Some(dir), Some(auth_baseline)) => {
            let auth_path = dir.join(GEMINI_AUTH_FILENAME);
            let auth_stamp = inspect_auth_file_stamp(dir, GEMINI_AUTH_FILENAME);
            Some(evaluate_file(
                "auth/gemini.json",
                MAX_AUTH_FILE_BYTES,
                auth_baseline,
                auth_stamp,
                |stamp| read_verified_auth_bytes_for_stamp(dir, GEMINI_AUTH_FILENAME, stamp),
                || None,
                |bytes| GeminiCredentials::from_json_bytes(bytes, &auth_path),
            ))
        }
        _ => None,
    };

    let mut codex_auth_outcome = match (auth_dir.as_deref(), baseline.codex_auth.as_ref()) {
        (Some(dir), Some(codex_baseline)) => {
            let codex_path = dir.join(CODEX_AUTH_FILENAME);
            let codex_stamp = inspect_auth_file_stamp(dir, CODEX_AUTH_FILENAME);
            Some(evaluate_file(
                "auth/codex.json",
                MAX_AUTH_FILE_BYTES,
                codex_baseline,
                codex_stamp,
                |stamp| read_verified_auth_bytes_for_stamp(dir, CODEX_AUTH_FILENAME, stamp),
                || None,
                |bytes| CodexCredentials::from_json_bytes(bytes, &codex_path).map(Some),
            ))
        }
        _ => None,
    };

    let mut ollama_auth_outcome = match (auth_dir.as_deref(), baseline.ollama_auth.as_ref()) {
        (Some(dir), Some(ollama_baseline)) => {
            let ollama_path = dir.join(OLLAMA_AUTH_FILENAME);
            let ollama_stamp = inspect_auth_file_stamp(dir, OLLAMA_AUTH_FILENAME);
            Some(evaluate_file(
                "auth/ollama.json",
                MAX_AUTH_FILE_BYTES,
                ollama_baseline,
                ollama_stamp,
                |stamp| read_verified_auth_bytes_for_stamp(dir, OLLAMA_AUTH_FILENAME, stamp),
                || None,
                |bytes| OllamaCredentials::from_json_bytes(bytes, &ollama_path),
            ))
        }
        _ => None,
    };

    let mut openrouter_auth_outcome = match (auth_dir.as_deref(), baseline.openrouter_auth.as_ref())
    {
        (Some(dir), Some(openrouter_baseline)) => {
            let openrouter_path = dir.join(OPENROUTER_AUTH_FILENAME);
            let openrouter_stamp = inspect_auth_file_stamp(dir, OPENROUTER_AUTH_FILENAME);
            Some(evaluate_file(
                "auth/openrouter.json",
                MAX_AUTH_FILE_BYTES,
                openrouter_baseline,
                openrouter_stamp,
                |stamp| read_verified_auth_bytes_for_stamp(dir, OPENROUTER_AUTH_FILENAME, stamp),
                || None,
                |bytes| OpenRouterCredentials::from_json_bytes(bytes, &openrouter_path),
            ))
        }
        _ => None,
    };

    let mut custom_endpoints_auth_outcome = match (
        auth_dir.as_deref(),
        baseline.custom_endpoints_auth.as_ref(),
    ) {
        (Some(dir), Some(prev)) => {
            let stamps = inspect_custom_endpoints_dir_stamps(dir);
            match read_custom_endpoints_dir_raw_and_parse(dir, &stamps) {
                Ok((raw_bytes, creds)) => {
                    let changed = stamps != prev.stamps || raw_bytes != prev.raw_bytes;
                    Some(CustomEndpointsDirOutcome {
                        changed,
                        stamps,
                        raw_bytes,
                        creds,
                    })
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "custom endpoint auth file reload rejected; retaining previous credentials"
                    );
                    Some(CustomEndpointsDirOutcome {
                        changed: false,
                        stamps: prev.stamps.clone(),
                        raw_bytes: prev.raw_bytes.clone(),
                        creds: None,
                    })
                }
            }
        }
        _ => None,
    };

    let cfg_changed = config_outcome.changed_value();
    let auth_changed = auth_outcome
        .as_ref()
        .is_some_and(FileEvalOutcome::changed_value);
    let codex_changed = codex_auth_outcome
        .as_ref()
        .is_some_and(FileEvalOutcome::changed_value);
    let ollama_changed = ollama_auth_outcome
        .as_ref()
        .is_some_and(FileEvalOutcome::changed_value);
    let openrouter_changed = openrouter_auth_outcome
        .as_ref()
        .is_some_and(FileEvalOutcome::changed_value);
    let custom_endpoints_changed = custom_endpoints_auth_outcome
        .as_ref()
        .is_some_and(|o| o.changed);

    let new_active = if cfg_changed
        || auth_changed
        || codex_changed
        || ollama_changed
        || openrouter_changed
        || custom_endpoints_changed
    {
        let effective_config = config_outcome.effective_value(&baseline.config.value);
        let fallback_memory_creds;
        let effective_creds: &Option<GeminiCredentials> =
            match (auth_outcome.as_ref(), baseline.auth.as_ref()) {
                (Some(outcome), Some(auth_baseline)) => {
                    outcome.effective_value(&auth_baseline.value)
                }
                _ => {
                    fallback_memory_creds = auth_store.load_gemini().ok().flatten();
                    &fallback_memory_creds
                }
            };
        let fallback_memory_codex;
        let effective_codex_creds: &Option<CodexCredentials> =
            match (codex_auth_outcome.as_ref(), baseline.codex_auth.as_ref()) {
                (Some(outcome), Some(codex_baseline)) => {
                    outcome.effective_value(&codex_baseline.value)
                }
                _ => {
                    fallback_memory_codex = auth_store.load_codex().ok().flatten();
                    &fallback_memory_codex
                }
            };
        let fallback_memory_ollama;
        let effective_ollama_creds: &Option<OllamaCredentials> =
            match (ollama_auth_outcome.as_ref(), baseline.ollama_auth.as_ref()) {
                (Some(outcome), Some(ollama_baseline)) => {
                    outcome.effective_value(&ollama_baseline.value)
                }
                _ => {
                    fallback_memory_ollama = auth_store.load_ollama().ok().flatten();
                    &fallback_memory_ollama
                }
            };
        let fallback_memory_openrouter;
        let effective_openrouter_creds: &Option<OpenRouterCredentials> = match (
            openrouter_auth_outcome.as_ref(),
            baseline.openrouter_auth.as_ref(),
        ) {
            (Some(outcome), Some(openrouter_baseline)) => {
                outcome.effective_value(&openrouter_baseline.value)
            }
            _ => {
                fallback_memory_openrouter = auth_store.load_openrouter().ok().flatten();
                &fallback_memory_openrouter
            }
        };

        match build_active_provider(
            effective_config,
            effective_creds.as_ref().map(|c| &c.api_key),
            effective_codex_creds.is_some(),
            &codex_auth,
            effective_ollama_creds.as_ref(),
            ollama_changed || baseline.ollama_auth.is_none(),
            effective_openrouter_creds.as_ref(),
            openrouter_changed || baseline.openrouter_auth.is_none(),
            custom_endpoints_changed || baseline.custom_endpoints_auth.is_none(),
            env_fallback,
            codex_quota_publisher,
            openrouter_cost_observer,
            openrouter_price_observer,
            local_ollama_catalog,
            wake_detector,
            Some(&auth_store),
            Some(&baseline.active),
        ) {
            Ok(active) => Some(active),
            Err(_) => {
                tracing::warn!(
                    "provider reinitialization failed during hot-reload; retaining previous configuration"
                );
                if cfg_changed {
                    config_outcome = config_outcome.into_failed_after_rebuild_error();
                }
                if auth_changed {
                    auth_outcome =
                        auth_outcome.map(FileEvalOutcome::into_failed_after_rebuild_error);
                }
                if codex_changed {
                    codex_auth_outcome =
                        codex_auth_outcome.map(FileEvalOutcome::into_failed_after_rebuild_error);
                }
                if ollama_changed {
                    ollama_auth_outcome =
                        ollama_auth_outcome.map(FileEvalOutcome::into_failed_after_rebuild_error);
                }
                if openrouter_changed {
                    openrouter_auth_outcome = openrouter_auth_outcome
                        .map(FileEvalOutcome::into_failed_after_rebuild_error);
                }
                if custom_endpoints_changed
                    && let Some(outcome) = custom_endpoints_auth_outcome.as_mut()
                {
                    outcome.changed = false;
                }
                None
            }
        }
    } else {
        None
    };

    CombinedReloadOutcome {
        config_outcome,
        auth_outcome,
        codex_auth_outcome,
        ollama_auth_outcome,
        openrouter_auth_outcome,
        custom_endpoints_auth_outcome,
        new_active,
    }
}
