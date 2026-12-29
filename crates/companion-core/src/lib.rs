#![forbid(unsafe_code)]

pub mod auth;
pub mod codex_quota;
pub mod config;
pub mod custom_endpoints;
#[cfg(feature = "dev-debug")]
pub mod dev_debug;
pub mod fs_safe;
pub mod integration;
pub mod models;
pub mod ollama_quota;
pub mod opencode_go;
pub mod openrouter_quota;
pub mod protocol;
pub mod redaction;
#[cfg(feature = "sqlite")]
pub mod sqlite_guard;
pub mod token;
pub mod update;
pub mod update_policy;
pub mod usage;
pub mod validation;
pub mod wake;

pub use auth::OpenCodeGoCredentials;
pub use auth::{
    AUTH_DIR_NAME, AUTH_SCHEMA_VERSION, AuthStore, CODEX_AUTH_FILENAME,
    CODEX_REFRESH_LOCK_FILENAME, CodexAuthMode, CodexCredentials, CodexRefreshLock, FileAuthStore,
    GEMINI_AUTH_FILENAME, GeminiCredentials, MAX_AUTH_FILE_BYTES, MAX_OPENROUTER_API_KEY_BYTES,
    MemoryAuthStore, OLLAMA_AUTH_FILENAME, OPENROUTER_AUTH_FILENAME,
    OPENROUTER_CREDENTIALS_SCHEMA_VERSION, OllamaCredentials, OpenRouterCredentials, SecretString,
    auth_dir_for_config_path, inspect_auth_file_stamp, openrouter_auth_path,
    read_verified_auth_bytes_for_stamp, validate_openrouter_api_key,
};
pub use auth::{
    CustomEndpointCredentials, CustomEndpointsCredentials, custom_endpoint_auth_path,
    parse_custom_endpoint_auth_filename, validate_custom_endpoint_api_key,
};
pub use codex_quota::{
    CodexRateLimitObservation, CodexRateLimitWindow, CodexRateLimitsSnapshot, CodexSignInBinding,
};
pub use config::{
    ApiKeyPatch, CLOUDCODE_DAILY_UPSTREAM_URL, CLOUDCODE_PROD_UPSTREAM_URL, CONFIG_PATH_ENV_VAR,
    CURRENT_SCHEMA_VERSION, CloudCodeConfig, CloudCodeConfigPatch, CloudCodeUpstream, CodexConfig,
    CodexConfigPatch, Config, ConfigPatch, CoreError, DEFAULT_CLOUDCODE_UPSTREAM_URL,
    DEFAULT_CODEX_BASE_URL, DEFAULT_GEMINI_BASE_URL, DEFAULT_LISTEN_HOST, DEFAULT_LISTEN_PORT,
    DEFAULT_LISTEN_PORT_NONZERO, DEFAULT_OLLAMA_BASE_URL, DEFAULT_OPENROUTER_BASE_URL,
    DEFAULT_TIMEOUT_SECS, GeminiConfig, GeminiConfigPatch, LoopbackHost, MAX_CONFIG_FILE_BYTES,
    MAX_OPENROUTER_ENABLED_MODELS, OllamaConfig, OllamaConfigPatch, OllamaLocalConfig,
    OllamaLocalConfigPatch, OpenRouterConfig, OpenRouterConfigPatch, ProvidersConfig,
    ProvidersConfigPatch, ProxyConfig, ProxyConfigPatch, default_config_path, default_data_dir,
    default_plugins_dir, default_usage_dir,
};
pub use config::{
    CustomEndpointConfig, CustomManualModelConfig, CustomModelMetadata, OpenCodeGoConfig,
    OpenCodeGoConfigPatch,
};
pub use custom_endpoints::{
    BUILTIN_CUSTOM_ENDPOINT_PRESETS, CUSTOM_ENDPOINT_AUTH_PREFIX,
    CUSTOM_ENDPOINTS_CREDENTIALS_SCHEMA_VERSION, ChatCompletionCapabilities,
    CustomEndpointPresetInfo, CustomMaxTokensField, CustomReasoningEchoField,
    CustomReasoningRequestFormat, DEFAULT_CUSTOM_ENDPOINT_TIMEOUT_SECS,
    DEFAULT_CUSTOM_SESSION_ID_HEADER, MAX_CUSTOM_ENDPOINT_ID_LEN, MAX_CUSTOM_ENDPOINT_NAME_LEN,
    MAX_CUSTOM_ENDPOINT_TIMEOUT_SECS, MAX_CUSTOM_ENDPOINTS, MAX_CUSTOM_MODEL_ID_LEN,
    MAX_CUSTOM_MODELS_PER_ENDPOINT, MAX_CUSTOM_SESSION_ID_HEADER_LEN,
    RESERVED_CUSTOM_ENDPOINT_NAMES, custom_endpoint_auth_filename, derive_custom_endpoint_id,
    find_custom_endpoint_preset, is_reserved_custom_endpoint_name, validate_custom_endpoint_id,
    validate_custom_endpoint_model_slug, validate_custom_model_id,
    validate_custom_session_id_header,
};
pub use fs_safe::{
    AtomicWriteOptions, BoundedReadResult, DirChainStatus, FileStamp, FsError, OpenRegularMode,
    ParentDirPolicy, PathLeafKind, RejectedReason, SymlinkPolicy, TargetFilePolicy, TempPathGuard,
    inspect_leaf_kind, validate_path, write_atomic, write_atomic_secure,
};
pub use integration::{
    AutoEnableOutcome, DEFAULT_RESTORE_PREFIX, HOOK_BEGIN_MARKER, HOOK_END_MARKER,
    INTEGRATION_LOCK_FILENAME, IntegrationLock, IntegrationOptions, IntegrationPaths,
    IntegrationState, IntegrationStatus, ShellKind, StripReport, disable_and_persist,
    disable_and_persist_with_hybrid_active, enable_and_persist,
    enable_and_persist_with_hybrid_active, ensure_first_run_launcher_enabled,
    ensure_first_run_launcher_enabled_with_hybrid_active, set_launcher_auto_start_locked,
    status_with_hybrid_active,
};
pub use models::{
    CODEX_COMPACTION_WINDOW_MAX, CODEX_COMPACTION_WINDOW_MEDIUM, COMPACTION_WINDOW_PERCENT,
    CURATED_CODEX_MODELS, CURATED_GEMINI_MODELS, CURATED_OLLAMA_MODELS, CURATED_OPENROUTER_MODELS,
    CanonicalModelRef, CuratedCodexModel, CuratedGeminiModel, CuratedOllamaModel,
    CuratedOpenRouterModel, DEEPSEEK_V4_1_FLASH_CANONICAL_ID, DEFAULT_CODEX_COMPACTION_WINDOW,
    DEFAULT_CODEX_MODEL, DEFAULT_ENABLED_CODEX_MODELS, DEFAULT_ENABLED_GEMINI_MODELS,
    DEFAULT_ENABLED_OLLAMA_MODELS, DEFAULT_GEMINI_CONTEXT_WINDOW, DEFAULT_GEMINI_MAX_OUTPUT_TOKENS,
    DEFAULT_GEMINI_MODEL, DEFAULT_OLLAMA_LOCAL_BASE_URL, DEFAULT_OLLAMA_MAX_OUTPUT_TOKENS,
    DEFAULT_OLLAMA_MODEL, FALLBACK_CODEX_CONTEXT_WINDOW, FALLBACK_CODEX_MAX_OUTPUT_TOKENS,
    FALLBACK_OLLAMA_CONTEXT_WINDOW, FALLBACK_OLLAMA_MAX_OUTPUT_TOKENS,
    FALLBACK_OPENROUTER_CONTEXT_WINDOW, FALLBACK_OPENROUTER_MAX_OUTPUT_TOKENS,
    LocalOllamaModelInfo, MAX_CODEX_COMPACTION_WINDOW, MAX_CODEX_MODEL_LEN, MAX_GEMINI_MODEL_LEN,
    MAX_INJECTED_OPENROUTER_OUTPUT_TOKENS, MAX_MODEL_ID_LEN, MAX_OLLAMA_LOCAL_ENABLED_MODELS,
    MAX_OLLAMA_LOCAL_MODEL_LEN, MAX_OLLAMA_LOCAL_NUM_CTX, MAX_OLLAMA_MODEL_LEN,
    MAX_OPENROUTER_MODEL_LEN, MAX_OPENROUTER_SLUG_LEN, MAX_ROUTING_SLUG_LEN,
    MIN_CODEX_COMPACTION_WINDOW, MIN_OLLAMA_LOCAL_NUM_CTX, ModelPreset, OLLAMA_BACKEND_LABEL,
    OLLAMA_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID, OLLAMA_LOCAL_BACKEND_LABEL, OPENROUTER_BACKEND_LABEL,
    OPENROUTER_DEEPSEEK_V4_1_FLASH_UPSTREAM_ID, OPENROUTER_PROXY_SLUG_PREFIX,
    OllamaThinkingSupport, OpenRouterReasoningEffort, ProviderId, RoutedModel, RoutingEffort,
    RoutingSlugError, StaticPlaceholderMapping, UpstreamModelCatalog, UpstreamModelEntry,
    canonicalize_model_id, compute_compaction_window, curated_codex_model_presets,
    curated_model_presets, curated_ollama_model_presets, curated_openrouter_model_presets,
    default_enabled_codex_models, default_enabled_gemini_models, default_enabled_ollama_models,
    default_enabled_openrouter_models, encode_routing_slug, find_curated_codex_model,
    find_curated_ollama_model, find_curated_openrouter_model, is_codex_model,
    is_discoverable_chat_model, is_ollama_model, is_openrouter_proxy_slug,
    is_supported_gemini_model, lookup_static_placeholder, model_capability_sort_key,
    normalize_codex_config_model_id, normalize_enabled_codex_models,
    normalize_enabled_gemini_models, normalize_enabled_ollama_local_models,
    normalize_enabled_ollama_models, normalize_enabled_openrouter_models,
    normalize_ollama_config_model_id, normalize_openrouter_config_model_id,
    normalize_placeholder_enum_key, ollama_local_display_name, ollama_local_picker_display_name,
    ollama_picker_display_name, openrouter_display_name, openrouter_family_hint,
    openrouter_to_proxy_slug, parse_gemini_version_pair, parse_legacy_slug,
    parse_openrouter_proxy_slug, parse_routing_slug, placeholder_numeric_alias,
    resolve_ollama_upstream_model, resolve_openrouter_upstream_model, resolve_upstream_model,
    sanitize_model_id, try_canonicalize_model_id, try_encode_routing_slug,
    validate_codex_compaction_window, validate_codex_model, validate_codex_model_syntax,
    validate_gemini_model, validate_ollama_local_model_id, validate_ollama_local_num_ctx,
    validate_ollama_model, validate_ollama_model_syntax, validate_openrouter_config_model_id,
    validate_openrouter_model_id,
};
#[cfg(feature = "sqlite")]
pub use ollama_quota::OllamaQuotaStore;
pub use ollama_quota::{
    OLLAMA_QUOTA_DB_FILENAME, OllamaBalanceSnapshot, OllamaIncludedUsdBalance,
    OllamaLegacyQuotaWindow, OllamaQuotaRecord,
};
pub use opencode_go::{
    CURATED_OPENCODE_GO_MODELS, CuratedOpenCodeGoModel, DEFAULT_ENABLED_OPENCODE_GO_MODELS,
    DEFAULT_OPENCODE_GO_BASE_URL, OPENCODE_GO_AUTH_FILENAME, OPENCODE_GO_BACKEND_LABEL,
    OPENCODE_GO_MODEL_PREFIX, OpenCodeGoApi, OpenCodeGoCatalog, OpenCodeGoEffort,
    OpenCodeGoModelInfo, OpenCodeGoReasoningField, default_enabled_opencode_go_models,
    find_opencode_go_model, install_opencode_go_catalog, is_opencode_go_model,
    normalize_enabled_opencode_go_models, opencode_go_catalog, opencode_go_default_effort,
    opencode_go_display_name, opencode_go_model_available, opencode_go_model_limits,
    opencode_go_model_presets, opencode_go_picker_efforts, opencode_go_picker_model_id,
    opencode_go_reasoning_efforts, opencode_go_upstream_model, resolve_opencode_go_effort,
    split_opencode_go_effort_suffix, validate_opencode_go_model,
};
#[cfg(feature = "sqlite")]
pub use openrouter_quota::OpenRouterQuotaStore;
pub use openrouter_quota::{
    OPENROUTER_QUOTA_DB_FILENAME, OPENROUTER_QUOTA_DB_SCHEMA_VERSION, OpenRouterCallCostRecord,
    OpenRouterCallCostTotals, OpenRouterKeyStatusRecord, OpenRouterModelPriceRecord,
};
pub use protocol::{
    CloudCodeStatsSnapshot, CloudCodeStatus, HealthResponse, HostPlatform, MAX_RECENT_CALLS,
    MAX_SESSION_MODELS, ModelSessionStats, PROTOCOL_VERSION, ProxyHealthSummary,
    RecentCallSnapshot, StatsSnapshot, SubagentModelStats, UsageStatsSnapshot,
};
pub use redaction::RedactedOpenCodeGoConfig;
pub use redaction::{
    RedactedCodexConfig, RedactedConfig, RedactedCustomEndpointConfig, RedactedGeminiConfig,
    RedactedOllamaConfig, RedactedOllamaLocalConfig, RedactedOpenRouterConfig,
    RedactedProvidersConfig, api_key_hint, mask_account_id, mask_api_key,
};
pub use token::generate_bearer_token;
pub use update::{
    CheckBackoffKind, INSTALL_CHANNEL_ENV_VAR, InstallChannel, LastUpgradeRecord, MAX_ETAG_BYTES,
    MAX_UPDATE_STATE_BYTES, PrereleaseIdent, SemVer, UPDATE_CHECK_LOCK_FILENAME,
    UPDATE_STATE_FILENAME, UPDATE_STATE_LOCK_FILENAME, UPDATE_STATE_SCHEMA_VERSION,
    UpdateCheckLock, UpdateState, UpdateStateLock, UpgradeOutcome,
    extract_install_channel_best_effort, infer_runtime_install_channel, load_update_state,
    sanitize_etag, save_update_state, update_check_lock_path, update_state_lock_path,
    update_state_path,
};
pub use update_policy::{
    CheckErrorKind, CheckTrigger, Clock, ClockObservation, DEFAULT_BACKWARD_NTP_JUMP_THRESHOLD,
    DEFAULT_CHECK_TTL, DEFAULT_CHECK_TTL_JITTER_PERCENT, DEFAULT_CLOCK_SKEW_TOLERANCE,
    DEFAULT_HEARTBEAT_INTERVAL, DEFAULT_MANUAL_COOLDOWN, DEFAULT_MANUAL_ERROR_COOLDOWN,
    DEFAULT_MIN_AUTO_ATTEMPT_GAP, DEFAULT_ONLINE_GRACE_CAP, DEFAULT_RATE_LIMIT_FALLBACK,
    DEFAULT_RATE_LIMIT_MAX, DEFAULT_RATE_LIMIT_MIN, DEFAULT_RETRY_JITTER_PERCENT,
    DEFAULT_S0IX_DUAL_JUMP_THRESHOLD, DEFAULT_TRANSIENT_OFFLINE_COOLDOWN,
    DEFAULT_TRANSIENT_RETRY_LADDER, DEFAULT_UNIX_WAKE_DRIFT_THRESHOLD,
    DEFAULT_UPSTREAM_BACKOFF_LADDER, DEFAULT_WAKE_EPISODE_COOLDOWN, DEFAULT_WAKE_GRACE_BASE,
    DEFAULT_WAKE_GRACE_MAX_JITTER, FailureOutcome, FakeClock, JitterMode, MAX_CHECK_ERROR_CHARS,
    SchedulerAction, SchedulerConfig, SystemClock, UpdateScheduler, conditional_etag_for_channel,
    conditional_etag_for_request, merge_update_state, parse_rate_limit_delay, sanitize_check_error,
};
pub use usage::{
    AGY_PROJECT_PREFIX, AGY_SUMMARIES_DB_FILENAME, ANTIGRAVITY_APP_DATA_DIR_ENV,
    GeminiUsageMetadata, LsSyncWatermark, MAX_AGY_PROJECT_ID_LEN, MAX_CONVERSATION_ID_LEN,
    MAX_MODEL_DISPLAY_NAME_LEN, MAX_PROJECT_PATH_LEN, MAX_RESPONSE_ID_LEN, MIN_CONVERSATION_ID_LEN,
    NoopUsageSink, ObservedModel, SessionUsage, SessionUsageRow, SessionUsageScope,
    SessionUsageTotals, TelemetrySource, USAGE_DB_FILENAME, USAGE_DB_SCHEMA_VERSION,
    UsageBreakdownRow, UsageBucket, UsageEvent, UsageProjectModelRow, UsageRange, UsageSink,
    UsageSummary, canonicalize_project_path, canonicalize_usage_model_for_provider,
    default_agy_projects_dir, default_agy_summaries_db, default_agy_summaries_dbs,
    default_agy_summaries_dbs_from, fallback_agy_worktree_project_name, format_agy_project_key,
    is_agy_project_key, is_agy_worktree_path, is_custom_provider_key, load_agy_project_names,
    normalize_utc_timestamp, sanitize_conversation_id, sanitize_model_display_name,
    sanitize_project_path, sanitize_response_id,
};
#[cfg(feature = "sqlite")]
pub use usage::{
    SqliteUsageSink, load_all_conversation_agy_projects_from_dbs, load_conversation_agy_projects,
    load_conversation_agy_projects_from_dbs, query_session_usage, query_session_usage_at,
    query_usage_summary, query_usage_summary_at,
    query_usage_summary_now_with_projects_and_resolved_cids,
    query_usage_summary_now_with_projects_and_summaries, query_usage_summary_now_with_projects_dir,
    query_usage_summary_with_projects_and_resolved_cids,
    query_usage_summary_with_projects_and_summaries, query_usage_summary_with_projects_dir,
};
pub use validation::{
    ApiKey, CsrfToken, LsEndpoint, LsHost, MAX_CSRF_TOKEN_BYTES, PROXY_PLACEHOLDER_API_KEY,
    decode_ascii_hex_nibble, deserialize_optional_api_key, is_placeholder_api_key,
    is_printable_ascii_with_space, is_safe_path_segment_byte, sanitize_base_url,
    validate_api_key_str, validate_cloudcode_upstream_url, validate_listen_host,
    validate_trimmed_ascii_field, validate_upstream_url, validate_url_path,
};
pub use wake::{DEFAULT_WAKE_S0IX_JUMP_THRESHOLD, DEFAULT_WAKE_UNIX_DRIFT_THRESHOLD, WakeDetector};
